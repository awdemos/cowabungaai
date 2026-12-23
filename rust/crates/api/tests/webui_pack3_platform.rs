//! Integration tests for Pack 3 backend platform endpoints (B-Chat).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::DefaultBodyLimit;
use axum::http::{Request, StatusCode, header};
use axum::middleware;
use axum::response::Response;
use axum::routing::{delete, get, post};
use chrono::Datelike;
use chrono::Weekday;
use cowabunga_api::auth::{AuthUser, auth_middleware};
use cowabunga_api::backend::{Backend, OpenAiChunkStream};
use cowabunga_api::error::ApiError;
use cowabunga_api::pack3_runtime::{HttpModelTarget, Pack3Runtime, SidecarConfig};
use cowabunga_api::routes::{
    chat, models, pack3_admin, pack3_events, pack3_feedback, pack3_prefs, pack3_schedules,
    webui_chats, webui_shares,
};
use cowabunga_api::state::AppState;
use cowabunga_api::types::chat::ChatCompletionRequest;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_db::{MemoryStorage, Storage};
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model as RegistryModel;
use cowabunga_sdk::generated::chat::ChatCompletionResponse as GrpcChatResponse;
use futures::StreamExt;
use futures::stream::BoxStream;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const MODEL_CTX: usize = 131_072;

fn make_pack3(sidecar_base: &str) -> Arc<Pack3Runtime> {
    let (tx, _rx) = tokio::sync::broadcast::channel(256);
    Arc::new(Pack3Runtime {
        events: tx,
        errors: Mutex::new(VecDeque::new()),
        model_contexts: HashMap::from([("ctx-model".to_string(), 4096usize)]),
        vision_models: HashSet::from(["vision-model".to_string()]),
        http_model_targets: vec![HttpModelTarget {
            public_name: "text-model".to_string(),
            base_url: format!("{sidecar_base}/v1"),
            upstream_model: "up-text".to_string(),
        }],
        backend_slots: vec![("slot-a".to_string(), format!("{sidecar_base}/slot"))],
        sidecars: SidecarConfig {
            embeddings_base: format!("{sidecar_base}-e"),
            stt_base: format!("{sidecar_base}-s"),
            tts_base: format!("{sidecar_base}-t"),
            sandbox_base: format!("{sidecar_base}-x"),
            search_base: format!("{sidecar_base}-w"),
        },
        default_context_window: MODEL_CTX,
        internal_session_secret: String::new(),
        telemetry: Arc::new(cowabunga_api::otel::SpanHub::default()),
        router_state: Arc::new(cowabunga_api::routing::RouterState::default()),
        runs: Arc::new(cowabunga_api::run_manager::RunManager::default()),
    })
}

struct MockHttpBackend {
    fail: bool,
    fail_stream: bool,
}

#[async_trait]
impl Backend for MockHttpBackend {
    async fn complete(
        &self,
        _auth: &AuthUser,
        _request: ChatCompletionRequest,
    ) -> Result<GrpcChatResponse, ApiError> {
        Err(ApiError::InvalidRequest("grpc complete unused".to_string()))
    }

    async fn complete_stream(
        &self,
        _auth: &AuthUser,
        _request: ChatCompletionRequest,
    ) -> Result<BoxStream<'static, Result<GrpcChatResponse, ApiError>>, ApiError> {
        Err(ApiError::InvalidRequest("grpc stream unused".to_string()))
    }

    async fn complete_openai(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<Value, ApiError> {
        if self.fail {
            return Err(ApiError::Upstream {
                status: StatusCode::BAD_GATEWAY,
                message: "mock upstream failure".to_string(),
                code: None,
                error_type: "server_error",
            });
        }
        Ok(json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion",
            "created": 1,
            "model": request.model,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "mock answer"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}
        }))
    }

    async fn complete_stream_openai(
        &self,
        _auth: &AuthUser,
        _request: ChatCompletionRequest,
    ) -> Result<OpenAiChunkStream, ApiError> {
        if self.fail_stream {
            return Err(ApiError::stream_interrupted("mock stream open failure"));
        }
        Ok(futures::stream::iter(vec![
            Ok(Some(json!({"id": "c1", "object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {"content": "hello "}}]}))),
            Ok(Some(json!({"id": "c1", "object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {"content": "world"}}]}))),
            Ok(Some(json!({"id": "c1", "object": "chat.completion.chunk", "choices": [], "usage": {"prompt_tokens": 6, "completion_tokens": 4}}))),
            Ok(None),
        ])
        .boxed())
    }
}

struct TestEnv {
    app: Router,
    state: Arc<AppState>,
    storage: Arc<MemoryStorage>,
}

async fn make_env(pack3: Arc<Pack3Runtime>, backend: Option<Arc<dyn Backend>>) -> TestEnv {
    let storage = Arc::new(MemoryStorage::new());
    for (key, id, user) in [
        ("key-a", "key-id-a1", "user-A"),
        ("key-a2", "key-id-a2", "user-A"),
        ("key-b", "key-id-b1", "user-B"),
    ] {
        storage
            .add_api_key(
                key.to_string(),
                ApiKeyRecord {
                    id: id.to_string(),
                    user_id: user.to_string(),
                    name: format!("name-{id}"),
                    scopes: Vec::new(),
                    allowed_models: Vec::new(),
                    allowed_cidrs: Vec::new(),
                    workspace_id: None,
                },
            )
            .await;
    }

    let mut registry = ModelRegistry::new();
    for name in ["stub-model", "text-model", "vision-model", "ctx-model"] {
        let backend_kind = if name == "stub-model" {
            "stub"
        } else {
            "openai-compat"
        };
        registry.add(RegistryModel {
            name: name.to_string(),
            backend: backend_kind.to_string(),
        });
    }

    let mut state = AppState::new(storage.clone(), Arc::new(registry)).with_pack3(pack3);
    if let Some(b) = backend {
        state = state.with_backend(b);
    }
    let state = Arc::new(state);
    let app = build_app(state.clone());
    TestEnv {
        app,
        state,
        storage,
    }
}

fn build_app(state: Arc<AppState>) -> Router {
    let protected = Router::new()
        .route("/openai/v1/models", get(models::list_models))
        .route("/openai/v1/models/{model}", get(models::get_model))
        .route(
            "/openai/v1/chat/completions",
            post(chat::create_chat_completion),
        )
        .route("/api/v1/chats", get(webui_chats::list_chats))
        .route(
            "/api/v1/chats/sync",
            post(webui_chats::sync_chats).layer(DefaultBodyLimit::max(48 * 1024 * 1024)),
        )
        .route("/api/v1/chats/{id}", delete(webui_chats::delete_chat))
        .route(
            "/api/v1/shares",
            get(webui_shares::list_shares)
                .post(webui_shares::create_share)
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/api/v1/shares/{id}",
            delete(webui_shares::revoke_share)
                .put(webui_shares::update_share)
                .layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route("/api/v1/events", get(pack3_events::stream_events))
        .route(
            "/api/v1/preferences",
            get(pack3_prefs::get_preferences).put(pack3_prefs::put_preferences),
        )
        .route("/api/v1/backup", get(pack3_prefs::export_backup))
        .route(
            "/api/v1/restore",
            post(pack3_prefs::restore_backup).layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
        )
        .route("/api/v1/kv/{kind}", get(pack3_prefs::list_kv_items))
        .route(
            "/api/v1/kv/{kind}/{id}",
            get(pack3_prefs::get_kv_item)
                .put(pack3_prefs::put_kv_item)
                .delete(pack3_prefs::delete_kv_item),
        )
        .route(
            "/api/v1/feedback",
            get(pack3_feedback::get_feedback).put(pack3_feedback::put_feedback),
        )
        .route(
            "/api/v1/feedback/export",
            get(pack3_feedback::export_feedback),
        )
        .route("/api/v1/admin/overview", get(pack3_admin::overview))
        .route("/api/v1/admin/quotas", post(pack3_admin::set_quota))
        .route(
            "/api/v1/schedules",
            get(pack3_schedules::list_schedules).post(pack3_schedules::create_schedule),
        )
        .route(
            "/api/v1/schedules/{id}",
            axum::routing::put(pack3_schedules::update_schedule)
                .delete(pack3_schedules::delete_schedule),
        )
        .route(
            "/api/v1/schedules/{id}/run",
            post(pack3_schedules::run_schedule_now),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .with_state(state.clone());

    let public = Router::new()
        .route(
            "/api/v1/shares/public/{token}",
            get(webui_shares::get_public_share),
        )
        .route(
            "/api/v1/shares/public/{token}/comments",
            post(webui_shares::post_public_share_comment).layer(DefaultBodyLimit::max(16 * 1024)),
        );

    public.merge(protected).with_state(state)
}

async fn req(
    app: &Router,
    key: Option<&str>,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> Response {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(k) = key {
        b = b.header(header::AUTHORIZATION, format!("Bearer {k}"));
    }
    let req_body = match body {
        Some(v) => {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    app.clone()
        .oneshot(b.body(req_body).unwrap())
        .await
        .unwrap()
}

async fn json_body(resp: Response) -> Value {
    let bytes = to_bytes(resp.into_body(), 64 * 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn call_json(
    app: &Router,
    key: Option<&str>,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let resp = req(app, key, method, uri, body).await;
    let status = resp.status();
    (status, json_body(resp).await)
}

fn share_thread(content: &str) -> Value {
    json!({
        "title": "Live demo",
        "model": "text-model",
        "systemPrompt": "be brief",
        "messages": [
            {"role": "user", "content": "question one"},
            {"role": "assistant", "content": content, "model": "text-model"}
        ]
    })
}

#[tokio::test]
async fn models_expose_context_window_and_capabilities() {
    let env = make_env(make_pack3("http://127.0.0.1:59971"), None).await;
    let (st, body) = call_json(&env.app, Some("key-a"), "GET", "/openai/v1/models", None).await;
    assert_eq!(st, StatusCode::OK);
    let data = body["data"].as_array().unwrap();
    let ctx = data.iter().find(|m| m["id"] == "ctx-model").unwrap();
    assert_eq!(ctx["context_window"], json!(4096));
    assert_eq!(ctx["capabilities"], json!(["text", "tools"]));
    let vis = data.iter().find(|m| m["id"] == "vision-model").unwrap();
    assert_eq!(vis["context_window"], json!(MODEL_CTX));
    assert_eq!(vis["capabilities"], json!(["text", "image", "tools"]));

    let (st, one) = call_json(
        &env.app,
        Some("key-a"),
        "GET",
        "/openai/v1/models/vision-model",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(one["context_window"], json!(MODEL_CTX));
    assert_eq!(one["capabilities"][1], json!("image"));
}

#[tokio::test]
async fn response_format_and_chat_usage_and_quota_429() {
    let env = make_env(make_pack3("http://127.0.0.1:59972"), None).await;

    for (rf, expected) in [
        (Value::Null, StatusCode::OK),
        (json!({"type": "json_object"}), StatusCode::OK),
        (
            json!({"type": "json_schema", "json_schema": {"name": "good_name-1", "schema": {"type": "object"}}}),
            StatusCode::OK,
        ),
        (json!({"type": "yaml"}), StatusCode::BAD_REQUEST),
        (
            json!({"type": "json_schema", "json_schema": {"name": "bad name", "schema": {}}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"type": "json_schema", "json_schema": {"name": "ok", "schema": "bad"}}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (st, _) = call_json(
            &env.app,
            Some("key-a"),
            "POST",
            "/openai/v1/chat/completions",
            Some(json!({
                "model": "stub-model",
                "messages": [{"role": "user", "content": "hi"}],
                "response_format": rf,
            })),
        )
        .await;
        assert_eq!(st, expected);
    }

    let usage = env.storage.get_api_usage_today("user-A").await.unwrap();
    let row = usage.iter().find(|r| r.key_id == "key-id-a1").unwrap();
    assert_eq!(row.requests, 3);
    assert!(row.completion_tokens > 0);

    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/admin/quotas",
        Some(json!({"keyId": "key-id-a1", "dailyRequests": 3, "dailyTokens": 0})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    env.storage.ensure_user("user-A", None, true).await.unwrap();
    let (st, q) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/admin/quotas",
        Some(json!({"keyId": "key-id-a1", "dailyRequests": 3, "dailyTokens": 0})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(q, json!({"ok": true}));

    let (st, err) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({
            "model": "stub-model",
            "messages": [{"role": "user", "content": "third request over quota"}],
        })),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(err["error"]["code"], json!("quota_exceeded"));
    assert_eq!(err["error"]["type"], json!("rate_limit_error"));

    // Quota on user-A's key does not affect key-a2 or user-B.
    let (st, _) = call_json(
        &env.app,
        Some("key-a2"),
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({"model": "stub-model", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Unlimited quota resets.
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/admin/quotas",
        Some(json!({"keyId": "key-id-a1", "dailyRequests": 0, "dailyTokens": 0})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({"model": "stub-model", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn chat_backend_errors_push_ring_buffer_and_stream_records_usage() {
    let fail_env = make_env(
        make_pack3("http://127.0.0.1:59973"),
        Some(Arc::new(MockHttpBackend {
            fail: true,
            fail_stream: false,
        })),
    )
    .await;
    let (st, _) = call_json(
        &fail_env.app,
        Some("key-a"),
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({"model": "text-model", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    {
        let buf = fail_env.state.pack3.errors.lock().unwrap();
        assert_eq!(buf.len(), 1);
        assert_eq!(buf[0]["model"], json!("text-model"));
        assert_eq!(buf[0]["status"], json!(502));
    }

    let stream_env = make_env(
        make_pack3("http://127.0.0.1:59974"),
        Some(Arc::new(MockHttpBackend {
            fail: false,
            fail_stream: true,
        })),
    )
    .await;
    let (st, _) = call_json(
        &stream_env.app,
        Some("key-a"),
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({"model": "text-model", "stream": true, "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(stream_env.state.pack3.errors.lock().unwrap().len(), 1);

    let ok_stream_env = make_env(
        make_pack3("http://127.0.0.1:59975"),
        Some(Arc::new(MockHttpBackend {
            fail: false,
            fail_stream: false,
        })),
    )
    .await;
    let resp = req(
        &ok_stream_env.app,
        Some("key-a"),
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({
            "model": "text-model",
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [{"role": "user", "content": "hi"}]
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let raw = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let sse_text = String::from_utf8_lossy(&raw);
    assert!(sse_text.contains("data: [DONE]"), "SSE body: {sse_text}");
    assert!(sse_text.contains("hello "), "SSE body: {sse_text}");

    let mut recorded = false;
    for _ in 0..40 {
        let rows = ok_stream_env
            .storage
            .get_api_usage_today("user-A")
            .await
            .unwrap();
        if rows
            .iter()
            .any(|r| r.key_id == "key-id-a1" && r.prompt_tokens == 6 && r.completion_tokens == 4)
        {
            recorded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(recorded, "stream usage was not recorded by pump task");
}

#[tokio::test]
async fn prefs_roundtrip_wrapped_and_per_user_isolation() {
    let env = make_env(make_pack3("http://127.0.0.1:59976"), None).await;
    let (st, body) = call_json(&env.app, Some("key-a"), "GET", "/api/v1/preferences", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["preferences"], Value::Null);
    assert_eq!(body["updatedAt"], json!(0));

    let (st, body) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        "/api/v1/preferences",
        Some(json!({"theme": "light", "nested": {"x": 1}})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["preferences"]["theme"], json!("light"));
    assert!(body["updatedAt"].as_i64().unwrap() > 0);

    let (st, body) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        "/api/v1/preferences",
        Some(json!({"preferences": {"theme": "contrast"}})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["preferences"]["theme"], json!("contrast"));

    let (st, body) = call_json(&env.app, Some("key-a"), "GET", "/api/v1/preferences", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["preferences"], json!({"theme": "contrast"}));

    let (_, other) = call_json(&env.app, Some("key-b"), "GET", "/api/v1/preferences", None).await;
    assert_eq!(other["preferences"], Value::Null);

    for bad in [
        json!([1, 2]),
        json!("str"),
        json!({"big": "x".repeat(300_000)}),
    ] {
        let (st, _) = call_json(
            &env.app,
            Some("key-a"),
            "PUT",
            "/api/v1/preferences",
            Some(bad),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn kv_whitelist_id_validation_and_isolation_and_backup_restore() {
    let env = make_env(make_pack3("http://127.0.0.1:59977"), None).await;

    for bad_kind in ["schedule", "prefs", "feedback", "admin", "persona_extra"] {
        let (st, _) = call_json(
            &env.app,
            Some("key-a"),
            "GET",
            &format!("/api/v1/kv/{bad_kind}"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
    let long_id = "a".repeat(121);
    for bad_id in ["bad~id", "bad%20id", &long_id] {
        let (st, _) = call_json(
            &env.app,
            Some("key-a"),
            "PUT",
            &format!("/api/v1/kv/persona/{bad_id}"),
            Some(json!({"name": "x"})),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    let (st, body) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        "/api/v1/kv/persona/p1",
        Some(json!({"id": "mismatch", "name": "Reviewer", "__proto__": {"polluted": true}, "constructor": 5})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["item"]["id"], json!("p1"));
    assert_eq!(body["item"]["name"], json!("Reviewer"));
    assert!(body["item"].get("__proto__").is_none());
    assert!(body["item"].get("constructor").is_none());

    let (st, got) = call_json(
        &env.app,
        Some("key-a"),
        "GET",
        "/api/v1/kv/persona/p1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got["item"]["name"], json!("Reviewer"));

    let (st, _) = call_json(
        &env.app,
        Some("key-b"),
        "GET",
        "/api/v1/kv/persona/p1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // IDs with dots and underscores are valid per whitelist charset.
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        "/api/v1/kv/eval_run/eval.run_2-3",
        Some(json!({"passRate": 99.5})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (_, list) = call_json(&env.app, Some("key-a"), "GET", "/api/v1/kv/persona", None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);

    let (st, non_obj) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        "/api/v1/kv/persona/p2",
        Some(json!([1])),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(non_obj["error"].is_object());

    // Seed chat, prefs, feedback and verify backup + restore.
    call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/chats/sync",
        Some(json!({"threads": [{"id": "chat-1", "updatedAt": 12345, "title": "c1", "messages": [{"role": "user", "content": "hi"}]}]})),
    )
    .await;
    call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        "/api/v1/preferences",
        Some(json!({"fontSize": "large"})),
    )
    .await;

    let (st, backup) = call_json(&env.app, Some("key-a"), "GET", "/api/v1/backup", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(backup["version"], json!(3));
    assert_eq!(backup["app"], json!("cowabungaai"));
    assert_eq!(backup["preferences"]["fontSize"], json!("large"));
    assert_eq!(backup["kv"]["persona"][0]["id"], json!("p1"));
    assert_eq!(backup["chats"].as_array().unwrap().len(), 1);

    let restore_payload = json!({
        "preferences": {"restored": true},
        "kv": {
            "persona": [{"id": "restored-p", "name": "Restored"}, {"name": "AutoId"}, {"id": "bad id!", "constructor": 1}],
            "schedule": [{"id": "sched-r1", "name": "Sched"}],
            "not_a_kind": [{"id": "x"}]
        },
        "chats": [
            {"id": "restored-chat", "title": "Restored chat", "updatedAt": 9999},
            {"id": "bad id with spaces", "updatedAt": 1234},
            {"id": "zero-ts", "updatedAt": 0, "title": "default ts"}
        ]
    });
    let (st, restored) = call_json(
        &env.app,
        Some("key-b"),
        "POST",
        "/api/v1/restore",
        Some(restore_payload),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(restored["ok"], json!(true));
    assert_eq!(restored["restoredKv"], json!(4));
    assert_eq!(restored["restoredChats"], json!(2));

    let (_, b_prefs) = call_json(&env.app, Some("key-b"), "GET", "/api/v1/preferences", None).await;
    assert_eq!(b_prefs["preferences"]["restored"], json!(true));
    let (_, b_persona) =
        call_json(&env.app, Some("key-b"), "GET", "/api/v1/kv/persona", None).await;
    assert_eq!(b_persona["items"].as_array().unwrap().len(), 3);
    // Original user-A data unchanged.
    let (_, a_persona) =
        call_json(&env.app, Some("key-a"), "GET", "/api/v1/kv/persona", None).await;
    assert_eq!(a_persona["items"].as_array().unwrap().len(), 1);

    // Full backup object directly also accepted as restore body.
    let (st, full_restore) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/restore",
        Some(backup.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(full_restore["restoredKv"], json!(2));

    // >3000 total items returns 400.
    let many: Vec<Value> = (0..3001).map(|i| json!({"id": format!("k-{i}")})).collect();
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/restore",
        Some(json!({"kv": {"persona": many}})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn feedback_put_get_export_and_validation() {
    let env = make_env(make_pack3("http://127.0.0.1:59978"), None).await;
    let client_key = "chat-1:branch-1:0:deadbeef";
    let (st, body) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        "/api/v1/feedback",
        Some(json!({
            "id": client_key,
            "rating": "up",
            "tags": ["accurate", "helpful"],
            "note": "Nice answer",
            "model": "text-model",
            "prompt": "q",
            "response": "a",
            "threadId": "chat-1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["ok"], json!(true));
    assert_eq!(body["key"], json!(client_key));
    assert_eq!(body["item"]["rating"], json!("up"));

    // Null rating keeps note and upserts.
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        "/api/v1/feedback",
        Some(json!({"id": client_key, "rating": null, "note": "Edited note"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, got) = call_json(&env.app, Some("key-a"), "GET", "/api/v1/feedback", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got["items"][client_key]["note"], json!("Edited note"));
    assert_eq!(got["items"][client_key]["rating"], Value::Null);
    assert_eq!(got["list"].as_array().unwrap().len(), 1);

    let (_, other) = call_json(&env.app, Some("key-b"), "GET", "/api/v1/feedback", None).await;
    assert_eq!(other["items"].as_object().unwrap().len(), 0);

    let (st, exp) = call_json(
        &env.app,
        Some("key-a"),
        "GET",
        "/api/v1/feedback/export",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(exp["count"], json!(1));
    assert_eq!(exp["items"][0]["key"], json!(client_key));

    for bad in [
        json!({"rating": "up"}),
        json!({"id": "", "rating": "up"}),
        json!({"id": "x", "rating": "sideways"}),
        json!({"id": "x", "tags": ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k"]}),
        json!({"id": "x", "note": "n".repeat(1001)}),
    ] {
        let (st, _) = call_json(
            &env.app,
            Some("key-a"),
            "PUT",
            "/api/v1/feedback",
            Some(bad),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn admin_quota_ownership_and_overview_fast_with_unreachable_sidecars() {
    // Bind a mock OpenAI-compatible upstream for one reachable model target.
    let mock_app = Router::new().route(
        "/v1/models",
        get(|| async { axum::Json(json!({"data": [{"id": "upstream-1"}, {"id": "upstream-2"}]})) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let (tx, _rx) = tokio::sync::broadcast::channel(16);
    let dead = "http://127.0.0.1:59991";
    let pack3 = Arc::new(Pack3Runtime {
        events: tx,
        errors: Mutex::new(VecDeque::new()),
        model_contexts: HashMap::new(),
        vision_models: HashSet::new(),
        http_model_targets: vec![
            HttpModelTarget {
                public_name: "unreachable-model".to_string(),
                base_url: format!("{dead}/v1"),
                upstream_model: "dead".to_string(),
            },
            HttpModelTarget {
                public_name: "reachable-model".to_string(),
                base_url: format!("http://{addr}/v1"),
                upstream_model: "upstream-1".to_string(),
            },
        ],
        backend_slots: vec![("s1".to_string(), format!("{dead}/slot"))],
        sidecars: SidecarConfig {
            embeddings_base: format!("{dead}-1"),
            stt_base: format!("{dead}-2"),
            tts_base: format!("{dead}-3"),
            sandbox_base: format!("{dead}-4"),
            search_base: format!("{dead}-5"),
        },
        default_context_window: MODEL_CTX,
        internal_session_secret: String::new(),
        telemetry: Arc::new(cowabunga_api::otel::SpanHub::default()),
        router_state: Arc::new(cowabunga_api::routing::RouterState::default()),
        runs: Arc::new(cowabunga_api::run_manager::RunManager::default()),
    });
    let env = make_env(pack3, None).await;

    let (st, body403) = call_json(
        &env.app,
        Some("key-a"),
        "GET",
        "/api/v1/admin/overview",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body403["error"]["code"], json!("admin_required"));
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/admin/quotas",
        Some(json!({"keyId": "key-id-a1", "dailyRequests": 10})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    env.storage.ensure_user("user-A", None, true).await.unwrap();
    assert!(env.storage.is_admin_user("user-A").await.unwrap());
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "GET",
        "/api/v1/admin/overview",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Key ownership checks.
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/admin/quotas",
        Some(json!({"keyId": "key-id-b1", "dailyRequests": 10})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/admin/quotas",
        Some(json!({"keyId": "missing-key", "dailyRequests": 10})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/admin/quotas",
        Some(json!({"keyId": "key-id-a1", "dailyRequests": -1})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/admin/quotas",
        Some(json!({"keyId": "key-id-a1", "dailyRequests": 500, "dailyTokens": 10000})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Record some usage so usageToday has request counts.
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({"model": "stub-model", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let start = Instant::now();
    let (st, body) = call_json(
        &env.app,
        Some("key-a"),
        "GET",
        "/api/v1/admin/overview",
        None,
    )
    .await;
    let elapsed = start.elapsed();
    assert_eq!(st, StatusCode::OK);
    assert!(
        elapsed < Duration::from_secs(5),
        "overview took {elapsed:?}"
    );
    assert_eq!(body["ok"], json!(true));
    assert!(body["checkedAt"].as_i64().unwrap() > 0);

    let models_arr = body["models"].as_array().unwrap();
    let unreachable = models_arr
        .iter()
        .find(|m| m["id"] == "unreachable-model")
        .unwrap();
    assert_eq!(unreachable["ok"], json!(false));
    assert_eq!(unreachable["status"], json!(0));
    let reachable = models_arr
        .iter()
        .find(|m| m["id"] == "reachable-model")
        .unwrap();
    assert_eq!(reachable["ok"], json!(true));
    assert_eq!(
        reachable["upstreamIds"],
        json!(["upstream-1", "upstream-2"])
    );

    for key in ["embeddings", "stt", "tts", "sandbox", "search"] {
        assert_eq!(body["sidecars"][key]["ok"], json!(false), "{key}");
        assert!(body["sidecars"][key]["latencyMs"].is_number());
    }
    assert_eq!(body["slots"][0]["ok"], json!(false));
    assert!(body["lb"]["ok"].is_boolean());
    assert_eq!(body["usageToday"]["key-id-a1"]["requests"], json!(1));
    assert_eq!(body["quotas"][0]["keyId"], json!("key-id-a1"));
    assert_eq!(body["quotas"][0]["dailyRequests"], json!(500));
    assert_eq!(body["keys"].as_array().unwrap().len(), 2);
    assert!(body["recentErrors"].is_array());
    assert_eq!(body["config"]["contextWindowDefault"], json!(MODEL_CTX));
}

#[tokio::test]
async fn schedules_crud_validation_cron_and_execute_creates_thread_and_event() {
    let env = make_env(make_pack3("http://127.0.0.1:59992"), None).await;

    let mut rx = env.state.pack3.events.subscribe();

    // Cron variants valid and invalid.
    for (idx, cron) in ["0 9 * * 1-5", "*/15 * * * *", "0 12 * * 7"]
        .iter()
        .enumerate()
    {
        let (st, body) = call_json(
            &env.app,
            Some("key-a"),
            "POST",
            "/api/v1/schedules",
            Some(json!({
                "name": format!("Sched {idx}"),
                "prompt": "Summarize updates",
                "model": "stub-model",
                "cron": cron,
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "cron {cron} body {body}");
        assert_eq!(body["schedule"]["scheduleType"], json!("cron"));
        assert!(
            body["schedule"]["nextRunAt"].as_i64().unwrap() > chrono::Utc::now().timestamp_millis()
        );
    }
    for bad_cron in ["61 * * * *", "* * * *", "0 0 32 * *", "*/0 * * * *"] {
        let (st, _) = call_json(
            &env.app,
            Some("key-a"),
            "POST",
            "/api/v1/schedules",
            Some(json!({
                "name": "Bad",
                "prompt": "p",
                "model": "stub-model",
                "scheduleType": "cron",
                "cron": bad_cron,
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "bad cron {bad_cron}");
    }

    // Create interval schedule for execution.
    let (st, created) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/schedules",
        Some(json!({
            "name": "Interval runner",
            "prompt": "Run my scheduled prompt",
            "model": "stub-model",
            "scheduleType": "interval",
            "intervalMinutes": 30,
            "systemPrompt": "Be concise",
            "enabled": false,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sched_id = created["schedule"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["schedule"]["enabled"], json!(false));

    // Pure public helpers exported on module.
    assert!(pack3_schedules::parse_cron("0 9 * * 1-5").is_some());
    let seven_next = pack3_schedules::next_cron_after_ms("0 12 * * 7", 1_700_000_000_000).unwrap();
    let dt = chrono::DateTime::from_timestamp_millis(seven_next).unwrap();
    assert_eq!(dt.weekday(), Weekday::Sun);
    assert!(pack3_schedules::parse_cron("61 * * * *").is_none());

    // Validation errors.
    for bad in [
        json!({"name": "Bad model", "prompt": "p", "model": "not-a-model", "intervalMinutes": 10}),
        json!({"name": "Bad interval", "prompt": "p", "model": "stub-model", "intervalMinutes": 0}),
        json!({"name": "bad\u{7}name", "prompt": "p", "model": "stub-model", "intervalMinutes": 5}),
        json!({"name": "hook", "prompt": "p", "model": "stub-model", "intervalMinutes": 5, "webhookUrl": "http://127.0.0.1/hook"}),
    ] {
        let (st, _) = call_json(
            &env.app,
            Some("key-a"),
            "POST",
            "/api/v1/schedules",
            Some(bad),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    // Partial update and ownership isolation.
    let (st, upd) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        &format!("/api/v1/schedules/{sched_id}"),
        Some(json!({"name": "Renamed runner"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(upd["schedule"]["name"], json!("Renamed runner"));
    assert_eq!(upd["schedule"]["prompt"], json!("Run my scheduled prompt"));

    let (st, _) = call_json(
        &env.app,
        Some("key-b"),
        "PUT",
        &format!("/api/v1/schedules/{sched_id}"),
        Some(json!({"name": "Hacked"})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call_json(
        &env.app,
        Some("key-b"),
        "POST",
        &format!("/api/v1/schedules/{sched_id}/run"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Direct execute_schedule with force=true runs even though enabled=false.
    pack3_schedules::execute_schedule(env.state.clone(), "user-A", &sched_id, true).await;

    // Collect emitted events for schedule_completed and chats_changed.
    let mut saw_completed = false;
    let mut saw_chats_changed = false;
    while let Ok(ev) = rx.try_recv() {
        if ev["userId"] == "user-A" && ev["type"] == "schedule_completed" {
            assert_eq!(ev["data"]["scheduleId"], json!(sched_id));
            assert_eq!(ev["data"]["ok"], json!(true));
            assert!(
                ev["data"]["threadId"]
                    .as_str()
                    .unwrap()
                    .starts_with("sched-")
            );
            saw_completed = true;
        }
        if ev["type"] == "chats_changed" && ev["data"]["origin"] == "schedule" {
            saw_chats_changed = true;
        }
    }
    assert!(saw_completed, "missing schedule_completed event");
    assert!(saw_chats_changed, "missing chats_changed event");

    let threads = env
        .storage
        .sync_webui_chats("user-A", &[], Vec::new())
        .await
        .unwrap();
    let t = threads
        .iter()
        .map(|r| serde_json::from_str::<Value>(&r.payload_json).unwrap())
        .find(|v| v["id"].as_str().unwrap().starts_with("sched-"))
        .expect("scheduled thread persisted");
    assert!(t["branches"][0]["messages"].is_array());
    assert!(
        t["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("stub response")
    );
    assert_eq!(t["messages"][1]["scheduled"], json!(true));

    let row = env
        .storage
        .get_webui_kv("user-A", "schedule", &sched_id)
        .await
        .unwrap()
        .unwrap();
    let payload: Value = serde_json::from_str(&row.payload_json).unwrap();
    assert_eq!(payload["lastStatus"], json!("ok"));
    assert!(
        payload["lastThreadId"]
            .as_str()
            .unwrap()
            .starts_with("sched-")
    );

    // Disabled schedule skipped on non-forced tick call.
    let before_count = threads.len();
    pack3_schedules::execute_schedule(env.state.clone(), "user-A", &sched_id, false).await;
    let after = env
        .storage
        .sync_webui_chats("user-A", &[], Vec::new())
        .await
        .unwrap();
    assert_eq!(after.len(), before_count);

    // Manual run endpoint spawns background execution (use an enabled schedule).
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        &format!("/api/v1/schedules/{sched_id}"),
        Some(json!({"enabled": true})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, run_resp) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        &format!("/api/v1/schedules/{sched_id}/run"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(run_resp["ok"], json!(true));

    let mut grew = false;
    for _ in 0..60 {
        let cur = env
            .storage
            .sync_webui_chats("user-A", &[], Vec::new())
            .await
            .unwrap();
        if cur.len() > before_count {
            grew = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(grew, "manual run did not persist a new thread in time");

    // Delete schedule and cross-user delete non-effect.
    let (_, del) = call_json(
        &env.app,
        Some("key-a"),
        "DELETE",
        &format!("/api/v1/schedules/{sched_id}"),
        None,
    )
    .await;
    assert_eq!(del["deleted"], json!(true));
    let (st, _) = call_json(&env.app, Some("key-a"), "GET", "/api/v1/schedules", None).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn sse_events_filters_by_user_and_chats_emit_only_on_mutation() {
    let env = make_env(make_pack3("http://127.0.0.1:59993"), None).await;

    // Subscribe receiver to verify chats emits and non-emits.
    let mut rx = env.state.pack3.events.subscribe();
    call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/chats/sync",
        Some(json!({"threads": [{"id": "t-evt", "updatedAt": 111, "title": "t"}]})),
    )
    .await;
    let mut saw_sync = false;
    while let Ok(ev) = rx.try_recv() {
        if ev["type"] == "chats_changed" && ev["data"]["origin"] == "sync" {
            saw_sync = true;
        }
    }
    assert!(saw_sync);

    // Drain and verify GET list_chats does NOT emit.
    while rx.try_recv().is_ok() {}
    call_json(&env.app, Some("key-a"), "GET", "/api/v1/chats", None).await;
    assert!(rx.try_recv().is_err());

    call_json(
        &env.app,
        Some("key-a"),
        "DELETE",
        "/api/v1/chats/t-evt",
        None,
    )
    .await;
    let mut saw_delete = false;
    while let Ok(ev) = rx.try_recv() {
        if ev["type"] == "chats_changed" && ev["data"]["origin"] == "delete" {
            saw_delete = true;
        }
    }
    assert!(saw_delete);

    // SSE endpoint stream.
    let resp = req(&env.app, Some("key-a"), "GET", "/api/v1/events", None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let mut sse = SseDataReader::new(resp.into_body());
    let first = sse.next_json().await.unwrap();
    assert_eq!(first["type"], json!("hello"));
    let second = sse.next_json().await.unwrap();
    assert_eq!(second["type"], json!("connected"));

    env.state
        .pack3
        .emit("user-B", "secret_event", json!({"leak": true}));
    env.state
        .pack3
        .emit("user-A", "visible_event", json!({"value": 42}));

    let next = sse.next_json().await.unwrap();
    assert_eq!(next["type"], json!("visible_event"));
    assert_eq!(next["userId"], json!("user-A"));
    assert_eq!(next["data"]["value"], json!(42));
}

struct SseDataReader {
    body: axum::body::Body,
    pending: VecDeque<String>,
}

impl SseDataReader {
    fn new(body: axum::body::Body) -> Self {
        Self {
            body,
            pending: VecDeque::new(),
        }
    }

    async fn next_json(&mut self) -> Option<Value> {
        loop {
            if let Some(line) = self.pending.pop_front() {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    return Some(v);
                }
                continue;
            }
            let frame = tokio::time::timeout(Duration::from_secs(4), self.body.frame())
                .await
                .ok()??;
            let frame = frame.ok()?;
            if let Ok(data) = frame.into_data() {
                let text = String::from_utf8_lossy(&data).to_string();
                for raw_line in text.lines() {
                    if let Some(rest) = raw_line.strip_prefix("data:") {
                        let s = rest.trim_start();
                        if !s.is_empty() {
                            self.pending.push_back(s.to_string());
                        }
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn live_share_update_public_get_comments_and_isolation() {
    let env = make_env(make_pack3("http://127.0.0.1:59994"), None).await;

    let long_model = "m".repeat(200);
    let mut t = share_thread("initial answer");
    t["messages"][1]["model"] = json!(long_model);
    t["messages"][1]["sources"] = json!([
        {"title": "Doc 1", "url": "https://example.com/doc1", "content": "ignored extra"},
        {"title": "JS link", "url": "javascript:alert(1)"},
        {"title": "Relative", "url": "/not-absolute"}
    ]);

    let (st, created) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/shares",
        Some(json!({"thread": t, "live": true, "threadId": "thread-live-1"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(created["live"], json!(true));
    assert_eq!(created["threadId"], json!("thread-live-1"));
    let share_id = created["id"].as_str().unwrap().to_string();
    let token = created["token"].as_str().unwrap().to_string();
    assert!(token.len() >= 32 && token.chars().all(|c| c.is_ascii_alphanumeric()));

    // Invalid threadId rejected.
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "POST",
        "/api/v1/shares",
        Some(json!({"thread": share_thread("x"), "threadId": "bad thread id"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // list_shares includes live and thread_id.
    let (_, listed) = call_json(&env.app, Some("key-a"), "GET", "/api/v1/shares", None).await;
    let item = listed["shares"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == share_id)
        .unwrap();
    assert_eq!(item["live"], json!(true));
    assert_eq!(item["thread_id"], json!("thread-live-1"));

    // Public GET initial content + sources filtering + model truncation.
    let (st, pub1) = call_json(
        &env.app,
        None,
        "GET",
        &format!("/api/v1/shares/public/{token}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pub1["live"], json!(true));
    assert_eq!(pub1["shared"], json!(true));
    assert_eq!(pub1["comments"], json!([]));
    let msg = &pub1["messages"][1];
    assert_eq!(msg["model"].as_str().unwrap().chars().count(), 120);
    assert_eq!(msg["sources"].as_array().unwrap().len(), 1);
    assert_eq!(msg["sources"][0]["url"], json!("https://example.com/doc1"));

    // Cross-user PUT -> 404.
    let (st, _) = call_json(
        &env.app,
        Some("key-b"),
        "PUT",
        &format!("/api/v1/shares/{share_id}"),
        Some(json!({"thread": share_thread("hijacked")})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Owner PUT updates payload and title.
    let (st, updated) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        &format!("/api/v1/shares/{share_id}"),
        Some(json!({"thread": share_thread("updated second turn"), "title": "Updated title"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated, json!({"id": share_id, "updated": true}));

    let (_, pub2) = call_json(
        &env.app,
        None,
        "GET",
        &format!("/api/v1/shares/public/{token}"),
        None,
    )
    .await;
    assert_eq!(pub2["title"], json!("Updated title"));
    assert_eq!(pub2["live"], json!(true));
    assert_eq!(pub2["messages"][1]["content"], json!("updated second turn"));

    // Public comments validation + posting.
    for bad in [
        json!({"author": "A", "body": ""}),
        json!({"author": "A\u{7}", "body": "hi"}),
        json!({"author": "a".repeat(61), "body": "hi"}),
        json!({"author": "A", "body": "nul\u{0}byte"}),
        json!({"author": "A", "body": "x".repeat(2001)}),
    ] {
        let (st, _) = call_json(
            &env.app,
            None,
            "POST",
            &format!("/api/v1/shares/public/{token}/comments"),
            Some(bad),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    let (st, c1) = call_json(
        &env.app,
        None,
        "POST",
        &format!("/api/v1/shares/public/{token}/comments"),
        Some(json!({"author": "   ", "body": "  Guest comment  "})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(c1["ok"], json!(true));
    assert_eq!(c1["comment"]["author"], json!("Guest"));
    assert_eq!(c1["comment"]["body"], json!("Guest comment"));

    let (st, c2) = call_json(
        &env.app,
        None,
        "POST",
        &format!("/api/v1/shares/public/{token}/comments"),
        Some(json!({"author": "Alice", "body": "<script>alert(1)</script>"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(c2["comment"]["author"], json!("Alice"));

    let (_, pub3) = call_json(
        &env.app,
        None,
        "GET",
        &format!("/api/v1/shares/public/{token}"),
        None,
    )
    .await;
    let comments = pub3["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0]["author"], json!("Guest"));
    assert_eq!(comments[1]["body"], json!("<script>alert(1)</script>"));
    assert!(comments[0]["created_at"].as_i64().unwrap() > 0);

    // Public comment to nonexistent token -> 404.
    let (st, _) = call_json(
        &env.app,
        None,
        "POST",
        "/api/v1/shares/public/nonexistenttoken12345/comments",
        Some(json!({"body": "hi"})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Revoke share then PUT and public GET both 404.
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "DELETE",
        &format!("/api/v1/shares/{share_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_json(
        &env.app,
        Some("key-a"),
        "PUT",
        &format!("/api/v1/shares/{share_id}"),
        Some(json!({"thread": share_thread("after revoke")})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call_json(
        &env.app,
        None,
        "GET",
        &format!("/api/v1/shares/public/{token}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn prewired_router_mounts_all_platform_routes() {
    let env = make_env(make_pack3("http://127.0.0.1:59995"), None).await;
    let real_app = cowabunga_api::router::router(env.state.clone());
    assert_eq!(
        call_json(
            &real_app,
            Some("key-a"),
            "GET",
            "/api/v1/admin/overview",
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call_json(
            &real_app,
            Some("key-a"),
            "POST",
            "/api/v1/admin/quotas",
            Some(json!({"keyId": "key-id-a1"})),
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    env.storage.ensure_user("user-A", None, true).await.unwrap();

    for (method, uri, body, expected) in [
        ("GET", "/api/v1/preferences", None, StatusCode::OK),
        (
            "PUT",
            "/api/v1/preferences",
            Some(json!({"a": 1})),
            StatusCode::OK,
        ),
        ("GET", "/api/v1/kv/persona", None, StatusCode::OK),
        (
            "PUT",
            "/api/v1/kv/persona/p9",
            Some(json!({"name": "x"})),
            StatusCode::OK,
        ),
        ("GET", "/api/v1/feedback", None, StatusCode::OK),
        (
            "PUT",
            "/api/v1/feedback",
            Some(json!({"id": "k1", "rating": "up"})),
            StatusCode::OK,
        ),
        ("GET", "/api/v1/feedback/export", None, StatusCode::OK),
        ("GET", "/api/v1/backup", None, StatusCode::OK),
        ("POST", "/api/v1/restore", Some(json!({})), StatusCode::OK),
        ("GET", "/api/v1/admin/overview", None, StatusCode::OK),
        (
            "POST",
            "/api/v1/admin/quotas",
            Some(json!({"keyId": "key-id-a1"})),
            StatusCode::OK,
        ),
        ("GET", "/api/v1/schedules", None, StatusCode::OK),
        (
            "POST",
            "/api/v1/schedules",
            Some(json!({"name": "s", "prompt": "p", "model": "stub-model", "intervalMinutes": 15})),
            StatusCode::CREATED,
        ),
        (
            "POST",
            "/api/v1/chat/completions",
            None,
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (st, _) = call_json(&real_app, Some("key-a"), method, uri, body).await;
        assert_eq!(st, expected, "{method} {uri}");
    }

    let (st, share) = call_json(
        &real_app,
        Some("key-a"),
        "POST",
        "/api/v1/shares",
        Some(json!({"thread": share_thread("hi"), "live": true})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let token = share["token"].as_str().unwrap();
    let (st, comment) = call_json(
        &real_app,
        None,
        "POST",
        &format!("/api/v1/shares/public/{token}/comments"),
        Some(json!({"body": "via real router"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(comment["ok"], json!(true));
    let (st, pub_get) = call_json(
        &real_app,
        None,
        "GET",
        &format!("/api/v1/shares/public/{token}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pub_get["comments"].as_array().unwrap().len(), 1);

    let sse_resp = req(&real_app, Some("key-a"), "GET", "/api/v1/events", None).await;
    assert_eq!(sse_resp.status(), StatusCode::OK);
    drop(sse_resp);

    // Unauthenticated requests to protected pack3 routes get 401 from real middleware.
    let (st, _) = call_json(&real_app, None, "GET", "/api/v1/preferences", None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}
