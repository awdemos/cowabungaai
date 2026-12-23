//! Pack 6 JSON Schema guard and strict server-side enforcement tests.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use cowabunga_api::auth::AuthUser;
use cowabunga_api::backend::{Backend, OpenAiChunkStream};
use cowabunga_api::error::ApiError;
use cowabunga_api::router::{ChatGuardConfig, router_with_chat_config};
use cowabunga_api::schema_guard::{
    extract_assistant_text, schema_for_response_format, strict_schema_request_enabled,
    strip_json_fences, validate_schema_definition, validate_value_against_schema,
};
use cowabunga_api::state::AppState;
use cowabunga_api::types::chat::ChatCompletionRequest;
use cowabunga_db::MemoryStorage;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;
use cowabunga_sdk::generated::chat::ChatCompletionResponse as GrpcChatResponse;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tower::ServiceExt;

#[test]
fn schema_definition_validation_rules() {
    let good = json!({
        "type": "object",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Person",
        "description": "A person object",
        "default": {},
        "required": ["name"],
        "properties": {
            "name": {"type": "string", "minLength": 1, "maxLength": 100, "pattern": "^[A-Za-z ]+$"},
            "age": {"type": "integer", "minimum": 0, "maximum": 150},
            "tags": {"type": "array", "items": {"type": "string"}, "minItems": 0, "maxItems": 5},
            "role": {"enum": ["admin", "user"]}
        },
        "additionalProperties": false,
        "patternProperties": {"^x_": {"type": "string"}},
        "allOf": [{"type": "object"}],
        "$ref": "#/$defs/base",
        "$defs": {"base": {"type": "object"}}
    });
    assert!(validate_schema_definition(&good).is_ok());

    for bad in [
        json!(null),
        json!([]),
        json!({"type": "funky"}),
        json!({"type": []}),
        json!({"type": ["string", "nope"]}),
        json!({"required": []}),
        json!({"required": [123]}),
        json!({"properties": []}),
        json!({"properties": {"a": 42}}),
        json!({"items": "string"}),
        json!({"additionalProperties": "yes"}),
        json!({"minItems": -1}),
        json!({"maxLength": 1.5}),
        json!({"minimum": "zero"}),
        json!({"enum": []}),
        json!({"pattern": "("}),
        json!({"pattern": "a".repeat(300)}),
        json!({"$ref": "https://evil.example/schema.json"}),
        json!({"$ref": 5}),
        json!({"allOf": []}),
        json!({"anyOf": "x"}),
        json!({"oneOf": [1]}),
        json!({"not": 5}),
        json!({"patternProperties": {"(": {"type": "string"}}}),
    ] {
        assert!(
            validate_schema_definition(&bad).is_err(),
            "expected schema definition rejection for {bad}"
        );
    }

    let mut deep = json!({"type": "integer"});
    for _ in 0..40 {
        deep = json!({"type": "object", "properties": {"x": deep}});
    }
    let err = validate_schema_definition(&deep).unwrap_err();
    assert!(err.contains("schema nesting too deep"), "{err}");
}

#[test]
fn value_validation_semantics_and_paths() {
    assert!(validate_value_against_schema(&json!(1), &json!(true)).is_ok());
    assert!(
        validate_value_against_schema(&json!(1), &json!(false))
            .unwrap_err()
            .contains("boolean schema false")
    );

    let schema = json!({
        "type": "object",
        "required": ["name", "items"],
        "properties": {
            "name": {"type": "string", "minLength": 2, "maxLength": 5},
            "items": {"type": "array", "minItems": 1, "maxItems": 3, "uniqueItems": true, "items": {"type": "integer"}},
            "age": {"type": "number", "minimum": 0, "exclusiveMinimum": -1, "maximum": 120, "exclusiveMaximum": 121}
        },
        "additionalProperties": false
    });
    assert!(
        validate_value_against_schema(&json!({"name": "Ada", "items": [1, 2], "age": 36}), &schema)
            .is_ok()
    );

    let err =
        validate_value_against_schema(&json!({"name": 7, "items": [1]}), &schema).unwrap_err();
    assert_eq!(err, "$.name: expected string");
    assert!(
        validate_value_against_schema(&json!({"name": "Ada"}), &schema)
            .unwrap_err()
            .contains("required")
    );
    assert!(
        validate_value_against_schema(&json!({"name": "Ada", "items": [1], "extra": 1}), &schema)
            .unwrap_err()
            .contains("additional property")
    );
    assert!(
        validate_value_against_schema(&json!({"name": "Ada", "items": [1, 1]}), &schema).is_err()
    );
    assert!(validate_value_against_schema(&json!({"name": "Ada", "items": []}), &schema).is_err());
    assert!(
        validate_value_against_schema(&json!({"name": "Ada", "items": [1], "age": 121}), &schema)
            .is_err()
    );
    assert!(
        validate_value_against_schema(&json!({"name": "éééééé", "items": [1]}), &schema).is_err(),
        "char count maxLength enforced"
    );
    assert!(
        validate_value_against_schema(&json!({"name": "éé", "items": [1]}), &schema).is_ok(),
        "char count minLength enforced"
    );

    assert!(validate_value_against_schema(&json!(5), &json!({"type": "integer"})).is_ok());
    assert!(validate_value_against_schema(&json!(5.0), &json!({"type": "integer"})).is_ok());
    assert!(validate_value_against_schema(&json!(5.5), &json!({"type": "integer"})).is_err());
    assert!(
        validate_value_against_schema(&Value::Null, &json!({"type": ["string", "null"]})).is_ok()
    );
    assert!(
        validate_value_against_schema(&json!(1), &json!({"type": ["string", "null"]})).is_err()
    );

    let ap_schema = json!({
        "type": "object",
        "patternProperties": {"^num_": {"type": "number"}},
        "additionalProperties": {"type": "string"}
    });
    assert!(validate_value_against_schema(&json!({"num_a": 1, "other": "ok"}), &ap_schema).is_ok());
    assert!(validate_value_against_schema(&json!({"num_a": "no"}), &ap_schema).is_err());
    assert!(validate_value_against_schema(&json!({"other": 5}), &ap_schema).is_err());

    let tuple = json!({"type": "array", "items": [{"type": "string"}, {"type": "integer"}]});
    assert!(validate_value_against_schema(&json!(["a", 2]), &tuple).is_ok());
    assert!(validate_value_against_schema(&json!(["a", "b"]), &tuple).is_err());

    let comb = json!({
        "allOf": [{"type": "integer"}, {"minimum": 3}],
        "not": {"enum": [13]}
    });
    assert!(validate_value_against_schema(&json!(5), &comb).is_ok());
    assert!(validate_value_against_schema(&json!(13), &comb).is_err());
    assert!(validate_value_against_schema(&json!(2), &comb).is_err());

    let any = json!({"anyOf": [{"type": "string"}, {"type": "integer", "minimum": 10}]});
    assert!(validate_value_against_schema(&json!("hi"), &any).is_ok());
    assert!(validate_value_against_schema(&json!(12), &any).is_ok());
    assert!(validate_value_against_schema(&json!(3), &any).is_err());

    let one = json!({"oneOf": [{"type": "number"}, {"type": "integer"}]});
    assert!(
        validate_value_against_schema(&json!(2), &one).is_err(),
        "matches both -> not exactly one"
    );
    assert!(validate_value_against_schema(&json!(2.5), &one).is_ok());

    let ref_schema = json!({
        "$ref": "#/$defs/item",
        "$defs": {"item": {"type": "object", "required": ["id"], "properties": {"id": {"type": "integer"}}}}
    });
    assert!(validate_value_against_schema(&json!({"id": 3}), &ref_schema).is_ok());
    let ref_err = validate_value_against_schema(&json!({"id": "x"}), &ref_schema).unwrap_err();
    assert!(ref_err.contains("expected integer"), "{ref_err}");
    assert!(
        validate_value_against_schema(&json!({"id": 1}), &json!({"$ref": "#/missing"})).is_err()
    );

    let self_ref = json!({"$ref": "#"});
    let cyc_err = validate_value_against_schema(&json!(1), &self_ref).unwrap_err();
    assert!(cyc_err.contains("depth exceeded"), "{cyc_err}");

    assert!(validate_value_against_schema(&json!({"a": 1}), &json!({"const": {"a": 1}})).is_ok());
    assert!(validate_value_against_schema(&json!({"a": 2}), &json!({"const": {"a": 1}})).is_err());
}

#[test]
fn pure_helper_functions_contract() {
    let mut extra = serde_json::Map::new();
    assert!(!strict_schema_request_enabled(&extra, None));
    extra.insert("schemaStrict".to_string(), json!(true));
    assert!(strict_schema_request_enabled(&extra, None));
    extra.insert("schemaStrict".to_string(), json!(false));
    let rf = json!({"type": "json_schema", "json_schema": {"strict": true, "schema": {"type": "array"}}});
    assert!(strict_schema_request_enabled(&extra, Some(&rf)));
    let rf_false = json!({"type": "json_schema", "json_schema": {"strict": false, "schema": {"type": "array"}}});
    assert!(!strict_schema_request_enabled(&extra, Some(&rf_false)));
    assert_eq!(schema_for_response_format(&rf), json!({"type": "array"}));
    assert_eq!(
        schema_for_response_format(&json!({"type": "json_object"})),
        json!({"type": "object"})
    );

    assert_eq!(
        extract_assistant_text(&json!({"choices": [{"message": {"content": "abc"}}]})),
        "abc"
    );
    assert_eq!(
        extract_assistant_text(
            &json!({"choices": [{"message": {"content": [{"text": "a"}, {"type": "text", "text": "b"}]}}]})
        ),
        "ab"
    );
    assert_eq!(
        extract_assistant_text(&json!({"choices": [{"text": "legacy"}]})),
        "legacy"
    );
    assert_eq!(extract_assistant_text(&json!({})), "");

    assert_eq!(strip_json_fences("  {\"a\":1}  "), "{\"a\":1}");
    assert_eq!(strip_json_fences("```json\n{\"a\": 1}\n```"), "{\"a\": 1}");
    assert_eq!(strip_json_fences("```JSON\n[1, 2]\n```"), "[1, 2]");
    assert_eq!(strip_json_fences("```\ntrue\n```"), "true");
    assert_eq!(strip_json_fences("  ```json {\"x\":2} ```  "), "{\"x\":2}");
}

struct SeqBackend {
    replies: Mutex<VecDeque<Result<Value, ApiError>>>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    last_messages: Arc<Mutex<Vec<usize>>>,
}

#[async_trait]
impl Backend for SeqBackend {
    async fn complete(
        &self,
        _auth: &AuthUser,
        _request: ChatCompletionRequest,
    ) -> Result<GrpcChatResponse, ApiError> {
        Err(ApiError::InvalidRequest("grpc unused".to_string()))
    }

    async fn complete_stream(
        &self,
        _auth: &AuthUser,
        _request: ChatCompletionRequest,
    ) -> Result<BoxStream<'static, Result<GrpcChatResponse, ApiError>>, ApiError> {
        Err(ApiError::InvalidRequest("grpc unused".to_string()))
    }

    async fn complete_openai(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<Value, ApiError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.last_messages
            .lock()
            .unwrap()
            .push(request.messages.len());
        self.replies.lock().unwrap().pop_front().unwrap_or_else(|| {
            Ok(json!({"choices": [{"message": {"role": "assistant", "content": "{}"}}]}))
        })
    }

    async fn complete_stream_openai(
        &self,
        _auth: &AuthUser,
        _request: ChatCompletionRequest,
    ) -> Result<OpenAiChunkStream, ApiError> {
        Err(ApiError::stream_interrupted("stream unused".to_string()))
    }
}

fn reply_with_content(content: &str) -> Value {
    json!({
        "id": "chatcmpl-seq",
        "object": "chat.completion",
        "created": 1,
        "model": "strict-model",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })
}

async fn make_app(
    replies: Vec<Result<Value, ApiError>>,
) -> (
    Router,
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<Mutex<Vec<usize>>>,
) {
    let storage = Arc::new(MemoryStorage::new());
    storage
        .add_api_key(
            "schema-key".to_string(),
            ApiKeyRecord {
                id: "schema-key-id".to_string(),
                user_id: "user-schema".to_string(),
                name: "schema".to_string(),
                scopes: Vec::new(),
                allowed_models: Vec::new(),
                allowed_cidrs: Vec::new(),
                workspace_id: None,
            },
        )
        .await;
    let mut registry = ModelRegistry::new();
    registry.add(Model {
        name: "strict-model".to_string(),
        backend: "openai-compat".to_string(),
    });
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let last_messages = Arc::new(Mutex::new(Vec::new()));
    let mock = Arc::new(SeqBackend {
        replies: Mutex::new(replies.into()),
        calls: Arc::clone(&calls),
        last_messages: Arc::clone(&last_messages),
    });
    let state = AppState::new(storage, Arc::new(registry)).with_model_backend("strict-model", mock);
    let app = router_with_chat_config(
        Arc::new(state),
        ChatGuardConfig {
            rate_limit: 0,
            non_stream_timeout: Duration::from_secs(20),
            ..ChatGuardConfig::default()
        },
    );
    (app, calls, last_messages)
}

async fn post_chat(app: &Router, body: Value) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::post("/openai/v1/chat/completions")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer schema-key")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn strict_payload(rf: Value, extra_strict: bool) -> Value {
    json!({
        "model": "strict-model",
        "messages": [{"role": "user", "content": "Return an object with integer x"}],
        "stream": false,
        "schemaStrict": extra_strict,
        "response_format": rf
    })
}

#[tokio::test]
async fn json_schema_definition_checked_before_upstream() {
    let (app, calls, _) = make_app(vec![Ok(reply_with_content("{\"x\":1}"))]).await;
    let rf = json!({
        "type": "json_schema",
        "json_schema": {"name": "s1", "schema": {"type": "not-a-real-type"}}
    });
    let (st, body) = post_chat(&app, strict_payload(rf, false)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("type")
    );

    let rf_bad_pattern = json!({
        "type": "json_schema",
        "json_schema": {"name": "s1", "schema": {"type": "object", "patternProperties": {"[": {}}}}
    });
    let (st2, _) = post_chat(&app, strict_payload(rf_bad_pattern, true)).await;
    assert_eq!(st2, StatusCode::BAD_REQUEST);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn non_strict_response_format_never_repairs_or_422s() {
    let (app, calls, _) = make_app(vec![
        Ok(reply_with_content("definitely not json")),
        Ok(reply_with_content("definitely not json")),
    ])
    .await;
    let rf = json!({
        "type": "json_schema",
        "json_schema": {"name": "s1", "strict": false, "schema": {"type": "object", "required": ["x"]}}
    });
    let (st, body) = post_chat(&app, strict_payload(rf, false)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        body["choices"][0]["message"]["content"],
        json!("definitely not json")
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    let rf_obj = json!({"type": "json_object"});
    let (st2, body2) = post_chat(&app, strict_payload(rf_obj, false)).await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(
        body2["choices"][0]["message"]["content"],
        json!("definitely not json")
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn schema_strict_repairs_once_and_succeeds_with_canonical_json() {
    let schema = json!({
        "type": "object",
        "required": ["x"],
        "properties": {"x": {"type": "integer"}},
        "additionalProperties": false
    });
    let rf = json!({
        "type": "json_schema",
        "json_schema": {"name": "sx", "strict": true, "schema": schema}
    });
    let (app, calls, msgs) = make_app(vec![
        Ok(reply_with_content("Sorry, here is text")),
        Ok(reply_with_content("```json\n{ \"x\": 42 }\n```")),
    ])
    .await;
    let (st, body) = post_chat(&app, strict_payload(rf, false)).await;
    assert_eq!(st, StatusCode::OK, "body: {body}");
    assert_eq!(body["schema_validated"], json!(true));
    assert_eq!(
        body["choices"][0]["message"]["content"],
        json!("{\"x\":42}")
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    let lens = msgs.lock().unwrap().clone();
    assert_eq!(
        lens,
        vec![1, 3],
        "repair adds assistant + user messages once"
    );
}

#[tokio::test]
async fn schema_strict_fails_with_422_after_one_repair() {
    let (app_plain, calls_plain, _) = make_app(vec![
        Ok(reply_with_content("[1, 2]")),
        Ok(reply_with_content("[\"not object\"]")),
    ])
    .await;
    let (st_plain, body_plain) = post_chat(&app_plain, strict_payload(Value::Null, true)).await;
    assert_eq!(
        st_plain,
        StatusCode::UNPROCESSABLE_ENTITY,
        "body: {body_plain}"
    );
    assert_eq!(
        body_plain["error"]["code"],
        json!("schema_validation_failed")
    );
    assert_eq!(calls_plain.load(std::sync::atomic::Ordering::SeqCst), 2);

    let rf = json!({
        "type": "json_schema",
        "json_schema": {"name": "sx", "strict": true, "schema": {
            "type": "object", "required": ["x"], "properties": {"x": {"type": "integer"}}
        }}
    });
    let (app2, calls2, _) = make_app(vec![
        Ok(reply_with_content("{\"x\": \"wrong\"}")),
        Ok(reply_with_content("not json at all")),
    ])
    .await;
    let (st2, body2) = post_chat(&app2, strict_payload(rf, false)).await;
    assert_eq!(st2, StatusCode::UNPROCESSABLE_ENTITY, "body: {body2}");
    assert_eq!(body2["error"]["code"], json!("schema_validation_failed"));
    assert_eq!(calls2.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn schema_strict_first_valid_uses_single_upstream_call() {
    let rf = json!({
        "type": "json_schema",
        "json_schema": {"name": "sx", "strict": true, "schema": {"type": "object", "required": ["ok"], "properties": {"ok": {"type": "boolean"}}}}
    });
    let (app, calls, _) = make_app(vec![Ok(reply_with_content("{\"ok\": true}"))]).await;
    let (st, body) = post_chat(&app, strict_payload(rf, false)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        body["choices"][0]["message"]["content"],
        json!("{\"ok\": true}")
    );
}
