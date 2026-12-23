//! Wave 13 API chat/error/readiness regression tests.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::{MockReply, MockServer, sse_data_payloads};
use cowabunga_api::backend::{Backend, GrpcBackend, OpenAiCompatBackend};
use cowabunga_api::router::{ChatGuardConfig, router, router_with_chat_config};
use cowabunga_api::state::AppState;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_db::{MemoryStorage, Storage};
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn test_storage() -> Arc<dyn Storage> {
    let storage = MemoryStorage::new();
    for (key, id, user) in [
        ("test-key", "key-1", "user-1"),
        ("test-key-2", "key-2", "user-2"),
    ] {
        storage
            .add_api_key(
                key.to_string(),
                ApiKeyRecord {
                    id: id.to_string(),
                    user_id: user.to_string(),
                    name: "default".to_string(),
                },
            )
            .await;
    }
    Arc::new(storage)
}

fn registry_with(models: &[(&str, &str)]) -> Arc<ModelRegistry> {
    let mut registry = ModelRegistry::new();
    for (name, kind) in models {
        registry.add(Model {
            name: name.to_string(),
            backend: kind.to_string(),
        });
    }
    Arc::new(registry)
}

async fn openai_app(base_url: &str, model: &str) -> Router {
    openai_app_with_guard(
        base_url,
        model,
        ChatGuardConfig {
            rate_limit: 0,
            concurrency_limit: 0,
            ..ChatGuardConfig::default()
        },
    )
    .await
}

async fn openai_app_with_guard(base_url: &str, model: &str, cfg: ChatGuardConfig) -> Router {
    let storage = test_storage().await;
    let backend =
        OpenAiCompatBackend::new(base_url.to_string(), "upstream-model".to_string(), None);
    let state = AppState::new(storage, registry_with(&[(model, "openai-compat")]))
        .with_backend(Arc::new(backend));
    router_with_chat_config(Arc::new(state), cfg)
}

async fn post_chat(app: &Router, body: Value) -> (StatusCode, Value) {
    let resp = post_chat_raw(app, body).await;
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn post_chat_raw(app: &Router, body: Value) -> Response {
    app.clone()
        .oneshot(
            Request::post("/openai/v1/chat/completions")
                .header(header::AUTHORIZATION, "Bearer test-key")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn post_chat_sse(app: &Router, body: Value) -> String {
    let mut b = body;
    b["stream"] = Value::Bool(true);
    let resp = post_chat_raw(app, b).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn chat_body(model: &str, extra: Value) -> Value {
    let mut v = json!({
        "model": model,
        "messages": [{"role": "user", "content": "hello"}],
    });
    if let (Some(dst), Some(src)) = (v.as_object_mut(), extra.as_object()) {
        for (k, val) in src {
            dst.insert(k.clone(), val.clone());
        }
    }
    v
}

fn valid_unary_reply(content: &str, finish_reason: &str) -> Value {
    json!({
        "id": "chatcmpl-wave13",
        "object": "chat.completion",
        "created": 1700000000,
        "model": "upstream",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": finish_reason
        }],
        "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
    })
}

fn sse_ok_stream() -> String {
    let c1 = format!(
        "data: {}\n\n",
        json!({
            "id": "s-ok",
            "object": "chat.completion.chunk",
            "created": 1700000000,
            "model": "upstream",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ok"}, "finish_reason": null}]
        })
    );
    let c2 = format!(
        "data: {}\n\n",
        json!({
            "id": "s-ok",
            "object": "chat.completion.chunk",
            "created": 1700000000,
            "model": "upstream",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
        })
    );
    format!("{c1}{c2}data: [DONE]\n\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_functions_and_function_call_map_to_tools_behaviorally() {
    let server = MockServer::start(|req| {
        let b = req.json();
        // Behavioral tool router: only offers tool_call completion when canonical
        // `tools` definitions reached upstream and legacy keys were not sent raw.
        let has_weather_tool = b["tools"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|t| t["function"]["name"] == "get_weather"));
        if b.get("functions").is_some() || b.get("function_call").is_some() {
            return MockReply::ok_json(valid_unary_reply("raw legacy leaked", "stop"));
        }
        if has_weather_tool {
            MockReply::ok_json(json!({
                "id": "chatcmpl-tool",
                "object": "chat.completion",
                "created": 1700000001,
                "model": "upstream",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{
                            "id": "call_weather_1",
                            "type": "function",
                            "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 8, "total_tokens": 18}
            }))
        } else {
            MockReply::ok_json(valid_unary_reply("no tools offered", "stop"))
        }
    })
    .await;
    let app = openai_app(server.base_url().as_str(), "qwen").await;

    // Case 1: functions only + named function_call -> mapped tools + tool_choice.
    let (st, body) = post_chat(
        &app,
        chat_body(
            "qwen",
            json!({
                "functions": [{"name": "get_weather", "description": "weather lookup", "parameters": {"type": "object"}}],
                "function_call": {"name": "get_weather"}
            }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body: {body}");
    assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(
        body["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        "get_weather"
    );
    let rec1 = server.recorded()[0].json();
    assert_eq!(rec1["tools"].as_array().unwrap().len(), 1);
    assert_eq!(rec1["tools"][0]["type"], "function");
    assert_eq!(rec1["tools"][0]["function"]["name"], "get_weather");
    assert_eq!(
        rec1["tools"][0]["function"]["parameters"],
        json!({"type": "object"})
    );
    assert_eq!(
        rec1["tool_choice"],
        json!({"type": "function", "function": {"name": "get_weather"}})
    );
    assert!(rec1.get("functions").is_none());
    assert!(rec1.get("function_call").is_none());

    // Case 2: merge conflict prefers existing tools entry, dedupes names, maps "none".
    let (st, _) = post_chat(
        &app,
        chat_body(
            "qwen",
            json!({
                "tools": [{"type": "function", "function": {"name": "get_weather", "description": "modern"}}],
                "functions": [
                    {"name": "get_weather", "description": "legacy duplicate"},
                    {"name": "get_time", "description": "clock"}
                ],
                "function_call": "none"
            }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rec2 = server.recorded()[1].json();
    let tools2 = rec2["tools"].as_array().unwrap();
    assert_eq!(tools2.len(), 2);
    assert_eq!(tools2[0]["function"]["description"], "modern");
    assert_eq!(tools2[1]["function"]["name"], "get_time");
    assert_eq!(tools2[1]["type"], "function");
    assert_eq!(rec2["tool_choice"], "none");
    assert!(rec2.get("functions").is_none());
    assert!(rec2.get("function_call").is_none());

    // Case 3: function_call "auto" maps to string tool_choice "auto".
    let (st, _) = post_chat(&app, chat_body("qwen", json!({"function_call": "auto"}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(server.recorded()[2].json()["tool_choice"], "auto");

    // Case 4: no functions and no tools -> tools key omitted upstream.
    let (st, _) = post_chat(&app, chat_body("qwen", json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    let rec4 = server.recorded()[3].json();
    assert!(rec4.get("tools").is_none());
    assert!(rec4.get("tool_choice").is_none());

    // Malformed functions / function_call -> 400 before upstream, naming field.
    let before = server.count();
    let bad_cases = [
        (
            json!({"functions": [{"description": "missing name"}]}),
            "functions",
        ),
        (json!({"functions": [{"name": ""}]}), "function.name"),
        (json!({"function_call": "bogus_mode"}), "function_call"),
        (json!({"function_call": {"foo": "bar"}}), "function_call"),
        (json!({"function_call": 7}), "function_call"),
    ];
    for (extra, field) in bad_cases {
        let (st, err) = post_chat(&app, chat_body("qwen", extra)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(err["error"]["type"], "invalid_request_error");
        let msg = err["error"]["message"].as_str().unwrap_or("");
        assert!(msg.contains(field), "expected '{field}' in message '{msg}'");
    }
    assert_eq!(server.count(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n_user_parallel_tool_calls_rules_and_forwarding() {
    let server = MockServer::start(|req| {
        if req.json()["stream"] == true {
            MockReply::sse_text(&sse_ok_stream())
        } else {
            MockReply::ok_json(valid_unary_reply("ok", "stop"))
        }
    })
    .await;
    let app = openai_app(server.base_url().as_str(), "qwen").await;

    for n_val in [Value::Null, json!(1)] {
        for stream in [false, true] {
            let (st, _) = post_chat(
                &app,
                chat_body("qwen", json!({"n": n_val, "stream": stream})),
            )
            .await;
            assert_eq!(st, StatusCode::OK);
        }
    }
    let (st, _) = post_chat(&app, chat_body("qwen", json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    for rec in server.recorded() {
        assert!(rec.json().get("n").is_none(), "n must never reach upstream");
    }

    let before = server.count();
    for bad_n in [
        json!(2),
        json!(0),
        json!(-1),
        json!("2"),
        json!(1.5),
        json!(true),
    ] {
        let (st, err) = post_chat(&app, chat_body("qwen", json!({"n": bad_n}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "n={bad_n} should be 400");
        assert_eq!(err["error"]["type"], "invalid_request_error");
        assert!(err["error"]["message"].as_str().unwrap().contains('n'));
    }
    assert_eq!(server.count(), before);

    for (stream, ptc) in [(false, true), (true, false)] {
        let (st, body) = post_chat(
            &app,
            chat_body(
                "qwen",
                json!({"user": "end-user-abc", "parallel_tool_calls": ptc, "stream": stream}),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "body: {body}");
    }
    let recs = server.recorded();
    let last_two = &recs[recs.len() - 2..];
    assert_eq!(last_two[0].json()["user"], "end-user-abc");
    assert_eq!(last_two[0].json()["parallel_tool_calls"], true);
    assert_eq!(last_two[1].json()["user"], "end-user-abc");
    assert_eq!(last_two[1].json()["parallel_tool_calls"], false);

    let before = server.count();
    for extra in [
        json!({"user": ""}),
        json!({"user": 42}),
        json!({"user": "x".repeat(300)}),
        json!({"parallel_tool_calls": "true"}),
        json!({"parallel_tool_calls": 1}),
    ] {
        let (st, err) = post_chat(&app, chat_body("qwen", extra.clone())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(err["error"]["type"], "invalid_request_error");
        let msg = err["error"]["message"].as_str().unwrap();
        let expected_field = if extra.get("user").is_some() {
            "user"
        } else {
            "parallel_tool_calls"
        };
        assert!(
            msg.contains(expected_field),
            "message '{msg}' should name field"
        );
    }
    assert_eq!(server.count(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn developer_role_forwarded_over_http_and_function_rejected() {
    let server = MockServer::start(|_| MockReply::ok_json(valid_unary_reply("OK", "stop"))).await;
    let app = openai_app(server.base_url().as_str(), "qwen").await;

    let (st, body) = post_chat(
        &app,
        json!({
            "model": "qwen",
            "messages": [
                {"role": "developer", "content": "Be concise"},
                {"role": "user", "content": "Say OK"}
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body: {body}");
    let rec = server.recorded();
    assert_eq!(rec[0].json()["messages"][0]["role"], "developer");
    assert_eq!(rec[0].json()["messages"][0]["content"], "Be concise");

    let (st, err) = post_chat(
        &app,
        json!({
            "model": "qwen",
            "messages": [{"role": "function", "content": "legacy out"}]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["type"], "invalid_request_error");
    assert_eq!(server.count(), 1, "function role must not reach upstream");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upstream_4xx_status_type_code_passthrough_and_model_not_found_code() {
    let server = MockServer::start(|req| {
        let content = req.json()["messages"][0]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        match content.as_str() {
            "err-400" => MockReply::Json {
                status: 400,
                body: json!({"error": {"message": "upstream bad param", "type": "invalid_request_error", "code": "context_length_exceeded"}}),
            },
            "err-401" => MockReply::Json {
                status: 401,
                body: json!({"error": {"message": "upstream auth failed", "type": "authentication_error", "code": "invalid_api_key"}}),
            },
            "err-404" => MockReply::Json {
                status: 404,
                body: json!({"error": {"message": "upstream model missing", "type": "not_found_error", "code": "upstream_model_missing"}}),
            },
            "err-404-invalid" => MockReply::Json {
                status: 404,
                body: json!({"error": {"message": "upstream 404 invalid type", "type": "invalid_request_error", "code": "no_such_model"}}),
            },
            "err-429" => MockReply::Json {
                status: 429,
                body: json!({"error": {"message": "upstream rate limited", "type": "rate_limit_error", "code": "rate_limit_exceeded"}}),
            },
            _ => MockReply::ok_json(valid_unary_reply("OK", "stop")),
        }
    })
    .await;
    let app = openai_app(server.base_url().as_str(), "qwen").await;

    let expected = [
        (
            "err-400",
            400,
            "invalid_request_error",
            "context_length_exceeded",
            "upstream bad param",
        ),
        (
            "err-401",
            401,
            "authentication_error",
            "invalid_api_key",
            "upstream auth failed",
        ),
        (
            "err-404",
            404,
            "not_found_error",
            "upstream_model_missing",
            "upstream model missing",
        ),
        (
            "err-404-invalid",
            404,
            "invalid_request_error",
            "no_such_model",
            "upstream 404 invalid type",
        ),
        (
            "err-429",
            429,
            "rate_limit_error",
            "rate_limit_exceeded",
            "upstream rate limited",
        ),
    ];
    for (prompt, status, kind, code, msg) in expected {
        let (st, body) = post_chat(
            &app,
            json!({"model": "qwen", "messages": [{"role": "user", "content": prompt}]}),
        )
        .await;
        assert_eq!(st.as_u16(), status, "prompt {prompt}");
        assert_eq!(body["error"]["type"], kind, "prompt {prompt}: {body}");
        assert_eq!(body["error"]["code"], code, "prompt {prompt}: {body}");
        assert_eq!(body["error"]["message"], msg, "prompt {prompt}: {body}");
    }

    // Unknown model chat and model retrieval both return model_not_found code.
    let (st, body) = post_chat(&app, chat_body("missing-model", json!({}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(body["error"]["code"], "model_not_found");
    assert!(!body["error"]["message"].as_str().unwrap().is_empty());

    let get_resp = app
        .oneshot(
            Request::get("/openai/v1/models/missing-model")
                .header(header::AUTHORIZATION, "Bearer test-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::NOT_FOUND);
    let gb = to_bytes(get_resp.into_body(), 1024 * 1024).await.unwrap();
    let gv: Value = serde_json::from_slice(&gb).unwrap();
    assert_eq!(gv["error"]["type"], "invalid_request_error");
    assert_eq!(gv["error"]["code"], "model_not_found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_429s_use_rate_limit_error_type() {
    let slow_server = MockServer::start(|_| {
        MockReply::raw(|mut stream| async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let bytes = serde_json::to_vec(&valid_unary_reply("slow ok", "stop")).unwrap();
            let _ =
                common::write_simple_response(&mut stream, 200, "application/json", &bytes).await;
        })
    })
    .await;

    // Rate limit local 429.
    let rate_app = openai_app_with_guard(
        slow_server.base_url().as_str(),
        "qwen",
        ChatGuardConfig {
            rate_limit: 1,
            rate_window: Duration::from_secs(60),
            concurrency_limit: 10,
            non_stream_timeout: Duration::from_secs(5),
            ..ChatGuardConfig::default()
        },
    )
    .await;
    let (st1, _) = post_chat(&rate_app, chat_body("qwen", json!({}))).await;
    assert_eq!(st1, StatusCode::OK);
    let (st2, body2) = post_chat(&rate_app, chat_body("qwen", json!({}))).await;
    assert_eq!(st2, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body2["error"]["type"], "rate_limit_error");
    assert_eq!(body2["error"]["code"], "rate_limit_exceeded");
    assert!(!body2["error"]["message"].as_str().unwrap().is_empty());

    // Concurrency limit local 429.
    let conc_app = openai_app_with_guard(
        slow_server.base_url().as_str(),
        "qwen",
        ChatGuardConfig {
            rate_limit: 100,
            concurrency_limit: 1,
            non_stream_timeout: Duration::from_secs(5),
            ..ChatGuardConfig::default()
        },
    )
    .await;
    let first = tokio::spawn({
        let app = conc_app.clone();
        async move { post_chat(&app, chat_body("qwen", json!({}))).await }
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    let (st3, body3) = post_chat(&conc_app, chat_body("qwen", json!({}))).await;
    assert_eq!(st3, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body3["error"]["type"], "rate_limit_error");
    assert_eq!(body3["error"]["code"], "concurrency_limit_exceeded");
    assert!(!body3["error"]["message"].as_str().unwrap().is_empty());
    let (st_first, _) = first.await.unwrap();
    assert_eq!(st_first, StatusCode::OK);

    // Thread quota local 429 via ThreadStore limits.
    let store = cowabunga_api::routes::threads::ThreadStore::with_limits(
        cowabunga_api::routes::threads::ThreadLimits {
            max_threads_per_owner: 1,
            ..Default::default()
        },
    );
    let storage = test_storage().await;
    let state =
        AppState::new(storage, registry_with(&[("stub-model", "stub")])).with_threads(store);
    let thread_app = router(Arc::new(state));
    let post_thread = |app: &Router| {
        app.clone().oneshot(
            Request::post("/openai/v1/threads")
                .header(header::AUTHORIZATION, "Bearer test-key")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
    };
    let t1 = post_thread(&thread_app).await.unwrap();
    assert_eq!(t1.status(), StatusCode::OK);
    let t2 = post_thread(&thread_app).await.unwrap();
    assert_eq!(t2.status(), StatusCode::TOO_MANY_REQUESTS);
    let tb = to_bytes(t2.into_body(), 1024 * 1024).await.unwrap();
    let tv: Value = serde_json::from_slice(&tb).unwrap();
    assert_eq!(tv["error"]["type"], "rate_limit_error");
    assert!(tv["error"]["code"].as_str().is_some_and(|c| !c.is_empty()));
    assert!(
        tv["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn openai_js_sdk_4_58_error_and_developer_checks() {
    let sdk_dir = find_openai_js_sdk_dir()
        .expect("openai 4.58.2 JS SDK cached in ~/.npm/_npx is required for this test");
    let upstream = MockServer::start(|req| {
        let content = req.json()["messages"][0]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if content == "trigger-upstream-429" {
            MockReply::Json {
                status: 429,
                body: json!({"error": {"message": "upstream busy", "type": "rate_limit_error", "code": "rate_limit_exceeded"}}),
            }
        } else {
            MockReply::ok_json(valid_unary_reply("OK from upstream", "stop"))
        }
    })
    .await;

    let storage = test_storage().await;
    let backend = OpenAiCompatBackend::new(upstream.base_url(), "upstream-model".to_string(), None);
    let state = AppState::new(storage, registry_with(&[("qwen", "openai-compat")]))
        .with_backend(Arc::new(backend));
    let app = router_with_chat_config(
        Arc::new(state),
        ChatGuardConfig {
            rate_limit: 2,
            rate_window: Duration::from_secs(60),
            concurrency_limit: 10,
            ..ChatGuardConfig::default()
        },
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let script = r#"
const OpenAI = require(process.env.OPENAI_SDK_DIR);
(async () => {
    const baseURL = 'http://' + process.env.API_ADDR + '/openai/v1';
    const client = new OpenAI({ baseURL, apiKey: 'test-key', maxRetries: 0 });

    // 1. Upstream 429 preserves rate_limit_error on SDK fields and raw body error.
    let rErr = null;
    try {
        await client.chat.completions.create({
            model: 'qwen',
            messages: [{ role: 'user', content: 'trigger-upstream-429' }],
        });
    } catch (e) { rErr = e; }
    if (!rErr || rErr.type !== 'rate_limit_error' || !rErr.error || rErr.error.type !== 'rate_limit_error') {
        console.error('429 assertion failed:', rErr && rErr.type, JSON.stringify(rErr && rErr.error));
        process.exit(11);
    }

    // 2. Local guard 429: call 1 used one unit of budget; call 2 succeeds and fills budget.
    await client.chat.completions.create({ model: 'qwen', messages: [{ role: 'user', content: 'ok' }] });
    let localErr = null;
    try {
        await client.chat.completions.create({ model: 'qwen', messages: [{ role: 'user', content: 'ok' }] });
    } catch (e) { localErr = e; }
    if (!localErr || localErr.type !== 'rate_limit_error' || localErr.error?.type !== 'rate_limit_error') {
        console.error('local 429 assertion failed:', localErr && localErr.type, JSON.stringify(localErr && localErr.error));
        process.exit(12);
    }

    // 3. Unknown model 404 exposes code model_not_found (fresh client with higher budget check uses rate key? use new api key? use distinct path models.get or direct fetch).
    let mErr = null;
    try {
        await client.models.retrieve('definitely-missing-model');
    } catch (e) { mErr = e; }
    if (!mErr || mErr.status !== 404 || mErr.code !== 'model_not_found' || mErr.error?.code !== 'model_not_found') {
        console.error('model retrieve 404 failed:', mErr && mErr.status, mErr && mErr.code);
        process.exit(13);
    }

    // 4. developer message chat.completions.create succeeds (fresh API key budget).
    const client2 = new OpenAI({ baseURL, apiKey: 'test-key-2', maxRetries: 0 });
    const ok = await client2.chat.completions.create({
        model: 'qwen',
        messages: [{ role: 'developer', content: 'Be concise' }, { role: 'user', content: 'Say OK' }],
    });
    if (!ok || !ok.choices || !ok.choices.length) {
        console.error('developer chat failed', JSON.stringify(ok));
        process.exit(14);
    }

    let chatErr = null;
    try {
        await client2.chat.completions.create({
            model: 'unknown-chat-model',
            messages: [{ role: 'user', content: 'hi' }],
        });
    } catch (e) { chatErr = e; }
    if (!chatErr || chatErr.status !== 404 || chatErr.code !== 'model_not_found' || chatErr.type !== 'invalid_request_error') {
        console.error('chat 404 SDK failed', chatErr && chatErr.status, chatErr && chatErr.code);
        process.exit(15);
    }

    console.log('SDK_ASSERTIONS_PASSED');
})().catch(err => { console.error('SDK script exception:', err); process.exit(99); });
"#;

    let output = tokio::process::Command::new("node")
        .arg("-e")
        .arg(script)
        .env("OPENAI_SDK_DIR", &sdk_dir)
        .env("API_ADDR", addr.to_string())
        .output()
        .await
        .expect("node binary available");
    server_handle.abort();

    assert!(
        output.status.success(),
        "node OpenAI SDK script failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("SDK_ASSERTIONS_PASSED"));
}

fn find_openai_js_sdk_dir() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let npx_dir = PathBuf::from(home).join(".npm/_npx");
    for entry in std::fs::read_dir(npx_dir).ok()?.flatten() {
        let pkg = entry.path().join("node_modules/openai/package.json");
        if let Ok(text) = std::fs::read_to_string(pkg) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if v["version"].as_str() == Some("4.58.2") {
                    return Some(entry.path().join("node_modules/openai"));
                }
            }
        }
    }
    None
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_upstream_200_unary_and_stream_shapes_rejected() {
    let server = MockServer::start(|req| {
        let b = req.json();
        if b["stream"] == true {
            let content = b["messages"][0]["content"].as_str().unwrap_or("");
            return match content {
                "stream-foo" => MockReply::sse_text("data: {\"foo\":\"bar\"}\n\n"),
                "stream-null-choices" => MockReply::sse_text("data: {\"choices\":null}\n\n"),
                "stream-empty-no-usage" => MockReply::sse_text("data: {\"choices\":[]}\n\n"),
                "stream-missing-choices" => MockReply::sse_text("data: {\"id\":\"abc\"}\n\n"),
                _ => MockReply::sse_text(&sse_ok_stream()),
            };
        }
        let content = b["messages"][0]["content"].as_str().unwrap_or("");
        match content {
            "u-obj" => MockReply::Json { status: 200, body: json!({"unexpected": true}) },
            "u-empty" => MockReply::Json { status: 200, body: json!({}) },
            "u-arr" => MockReply::Json { status: 200, body: json!([1, 2]) },
            "u-id-only" => MockReply::Json { status: 200, body: json!({"id": "x"}) },
            "u-empty-choices" => MockReply::Json { status: 200, body: json!({"choices": []}) },
            "u-no-message" => MockReply::Json {
                status: 200,
                body: json!({"choices": [{"index": 0, "finish_reason": "stop"}]}),
            },
            "u-no-finish" => MockReply::Json {
                status: 200,
                body: json!({"choices": [{"index": 0, "message": {"role": "assistant", "content": "x"}}]}),
            },
            "u-two-choices" => MockReply::Json {
                status: 200,
                body: json!({
                    "id": "two",
                    "object": "chat.completion",
                    "created": 1700000005,
                    "model": "up",
                    "choices": [
                        {"index": 0, "message": {"role": "assistant", "content": "first"}, "finish_reason": "stop"},
                        {"index": 1, "message": {"role": "assistant", "content": "second"}, "finish_reason": null}
                    ]
                }),
            },
            _ => MockReply::ok_json(valid_unary_reply("valid", "stop")),
        }
    })
    .await;
    let app = openai_app(server.base_url().as_str(), "qwen").await;

    for prompt in [
        "u-obj",
        "u-empty",
        "u-arr",
        "u-id-only",
        "u-empty-choices",
        "u-no-message",
        "u-no-finish",
    ] {
        let (st, body) = post_chat(
            &app,
            json!({"model": "qwen", "messages": [{"role": "user", "content": prompt}]}),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_GATEWAY, "prompt {prompt} body {body}");
        assert_eq!(body["error"]["type"], "server_error");
        assert_eq!(
            body["error"]["message"],
            "Upstream model backend returned an invalid response"
        );
        assert_eq!(body["error"]["code"], "invalid_upstream_response");
    }

    // Control: valid two-choice unary passes unchanged (both choices, finish reasons).
    let (st, two) = post_chat(
        &app,
        json!({"model": "qwen", "messages": [{"role": "user", "content": "u-two-choices"}]}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(two["id"], "two");
    assert_eq!(two["choices"].as_array().unwrap().len(), 2);
    assert_eq!(two["choices"][1]["message"]["content"], "second");
    assert!(two["choices"][1]["finish_reason"].is_null());

    // Invalid stream shapes -> 1 error frame, 0 fake completion chunks, 0 [DONE].
    for prompt in [
        "stream-foo",
        "stream-null-choices",
        "stream-empty-no-usage",
        "stream-missing-choices",
    ] {
        let text = post_chat_sse(
            &app,
            json!({"model": "qwen", "messages": [{"role": "user", "content": prompt}]}),
        )
        .await;
        assert!(!text.contains("[DONE]"), "prompt {prompt}: {text}");
        let payloads = sse_data_payloads(&text);
        assert_eq!(
            payloads.len(),
            1,
            "expected 1 SSE frame for {prompt}, got {text}"
        );
        let v: Value = serde_json::from_str(&payloads[0]).unwrap();
        assert_eq!(v["error"]["type"], "server_error");
        assert_eq!(v["error"]["code"], "stream_interrupted");
        assert!(v["choices"].is_null());
    }

    // Control: terminal finish + usage-only empty-choices chunk passes and one [DONE].
    let usage_chunk = format!(
        "data: {}\n\n",
        json!({
            "id": "s-ok",
            "object": "chat.completion.chunk",
            "created": 1700000000,
            "model": "up",
            "choices": [],
            "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}
        })
    );
    let base_stream = sse_ok_stream().replace("data: [DONE]\n\n", "");
    let usage_sse = format!("{base_stream}{usage_chunk}data: [DONE]\n\n");
    let u_server = MockServer::start(move |_| MockReply::sse_text(&usage_sse)).await;
    let u_app = openai_app(u_server.base_url().as_str(), "qwen").await;
    let text = post_chat_sse(
        &u_app,
        chat_body("qwen", json!({"stream_options": {"include_usage": true}})),
    )
    .await;
    assert_eq!(text.matches("[DONE]").count(), 1);
    assert!(!text.contains("stream_interrupted"));
    let chunks: Vec<Value> = sse_data_payloads(&text)
        .into_iter()
        .filter(|p| p != "[DONE]")
        .map(|p| serde_json::from_str(&p).unwrap())
        .collect();
    let usage_chunks: Vec<&Value> = chunks.iter().filter(|c| !c["usage"].is_null()).collect();
    assert_eq!(usage_chunks.len(), 1);
    assert_eq!(usage_chunks[0]["choices"], json!([]));
    assert_eq!(usage_chunks[0]["usage"]["total_tokens"], 18);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grpc_backend_health_tracks_repeater_lifecycle_and_developer_role() {
    use cowabunga_sdk::generated::chat::chat_completion_service_server::ChatCompletionServiceServer;
    use tokio_stream::wrappers::TcpListenerStream;

    // Empty GrpcBackend is unhealthy per c-ops-new-1 contract.
    let empty_grpc = GrpcBackend::new();
    assert!(!empty_grpc.health_check().await);

    // Never-listening loopback endpoint registered lazily is unhealthy quickly.
    let dead_url = common::closed_port_url();
    let mut dead_only = GrpcBackend::new();
    dead_only.register_lazy(
        "dead-grpc",
        dead_url
            .trim_end_matches("/v1")
            .parse::<tonic::transport::Endpoint>()
            .unwrap(),
    );
    let t0 = Instant::now();
    assert!(!dead_only.health_check().await);
    assert!(t0.elapsed() < Duration::from_secs(4));

    // Start a local repeater gRPC server with controllable shutdown.
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = std_listener.local_addr().unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let tok_listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
    let incoming = TcpListenerStream::new(tok_listener);
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let server_task = tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(ChatCompletionServiceServer::new(
                cowabunga_repeater::Repeater,
            ))
            .serve_with_incoming_shutdown(incoming, async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let endpoint = format!("http://{addr}")
        .parse::<tonic::transport::Endpoint>()
        .unwrap();
    let mut grpc = GrpcBackend::new();
    grpc.register("grpc-model", endpoint).await.unwrap();

    // Mixing a dead second channel on one GrpcBackend makes aggregate health false.
    let mut multi = grpc.clone();
    multi.register_lazy(
        "dead-grpc",
        common::closed_port_url()
            .trim_end_matches("/v1")
            .parse::<tonic::transport::Endpoint>()
            .unwrap(),
    );
    assert!(
        !multi.health_check().await,
        "ANY failing channel must mark GrpcBackend unhealthy"
    );

    let storage = test_storage().await;
    let state = AppState::new(storage, registry_with(&[("grpc-model", "grpc")]))
        .with_model_backend("grpc-model", Arc::new(grpc));
    let app = router(Arc::new(state));

    // (1) Healthy server -> /ready 200 ready:true, chat 200, developer role treated as system.
    let r1 = app
        .clone()
        .oneshot(Request::get("/ready").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let r1b = to_bytes(r1.into_body(), 1024 * 1024).await.unwrap();
    let r1v: Value = serde_json::from_slice(&r1b).unwrap();
    assert_eq!(r1v["ready"], true);
    assert_eq!(r1v["checks"]["models"], true);

    let (st, body) = post_chat(
        &app,
        json!({
            "model": "grpc-model",
            "messages": [
                {"role": "developer", "content": "DEVELOPER_SYSTEM_DIRECTIVE"},
                {"role": "user", "content": "hello from user"}
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body: {body}");
    let echoed = body["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("");
    assert!(echoed.contains("hello from user"), "echo: {echoed}");
    assert!(
        !echoed.contains("DEVELOPER_SYSTEM_DIRECTIVE"),
        "developer role must map to proto System (excluded by repeater from non-system prompt), got: {echoed}"
    );

    // (2) Shut down ONLY the local gRPC server -> /ready flips to 503 models:false.
    let _ = shutdown_tx.send(());
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("gRPC server shuts down cleanly")
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_down_ready = false;
    loop {
        let r = app
            .clone()
            .oneshot(Request::get("/ready").body(Body::empty()).unwrap())
            .await
            .unwrap();
        if r.status() == StatusCode::SERVICE_UNAVAILABLE {
            let bytes = to_bytes(r.into_body(), 1024 * 1024).await.unwrap();
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(v["ready"], false);
            assert_eq!(v["checks"]["models"], false);
            saw_down_ready = true;
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        saw_down_ready,
        "/ready must return 503 models:false after gRPC backend dies"
    );

    let hz = app
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(hz.status(), StatusCode::OK);
}
