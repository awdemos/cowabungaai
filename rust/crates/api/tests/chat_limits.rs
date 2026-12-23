//! Integration tests for per-key chat concurrency/rate limits, `max_tokens`
//! ceiling, and configurable non-streaming upstream timeout (`abuse-5`).

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::Notify;
use tower::ServiceExt;

use common::{MockReply, MockServer, write_simple_response};
use cowabunga_api::backend::OpenAiCompatBackend;
use cowabunga_api::router::ChatGuardConfig;
use cowabunga_api::router::router_with_chat_config;
use cowabunga_api::state::AppState;
use cowabunga_db::MemoryStorage;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;

fn completion_json(text: &str) -> Value {
    json!({
        "id": "chatcmpl-guard",
        "object": "chat.completion",
        "created": 1700000000,
        "model": "upstream-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop"
        }]
    })
}

async fn app_with_guard(base_url: String, cfg: ChatGuardConfig) -> Router {
    let storage = MemoryStorage::new();
    for (key, id, user) in [
        ("guard-key-a", "gk-a", "user-A"),
        ("guard-key-b", "gk-b", "user-B"),
    ] {
        storage
            .add_api_key(
                key.to_string(),
                ApiKeyRecord {
                    id: id.to_string(),
                    user_id: user.to_string(),
                    name: "guard-test".to_string(),
                    scopes: Vec::new(),
                    allowed_models: Vec::new(),
                    allowed_cidrs: Vec::new(),
                    workspace_id: None,
                },
            )
            .await;
    }
    let mut registry = ModelRegistry::new();
    registry.add(Model {
        name: "test-model".to_string(),
        backend: "openai-compat".to_string(),
    });
    let backend = OpenAiCompatBackend::new(base_url, "upstream-model".to_string(), None);
    let state =
        AppState::new(Arc::new(storage), Arc::new(registry)).with_backend(Arc::new(backend));
    router_with_chat_config(Arc::new(state), cfg)
}

async fn post_chat(app: &Router, key: Option<&str>, extra: Value) -> (StatusCode, Value) {
    let mut body = json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": false
    });
    if let Some(obj) = extra.as_object() {
        for (k, v) in obj {
            body[k] = v.clone();
        }
    }
    let mut builder = Request::post("/openai/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(k) = key {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {k}"));
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn max_tokens_ceiling_enforced_before_upstream_with_openai_envelope() {
    let server = MockServer::start(|_| MockReply::ok_json(completion_json("ok"))).await;
    let cfg = ChatGuardConfig {
        max_tokens_ceiling: 128,
        ..ChatGuardConfig::default()
    };
    let app = app_with_guard(server.base_url(), cfg).await;

    let (st, body) = post_chat(&app, Some("guard-key-a"), json!({"max_tokens": 4096})).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert!(body["error"]["message"].is_string());
    assert!(body["error"].is_object());

    let (st, _) = post_chat(
        &app,
        Some("guard-key-a"),
        json!({"max_completion_tokens": 500}),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

    // Out-of-schema max_tokens above 32768 still rejected before upstream via 400.
    let (st, _) = post_chat(&app, Some("guard-key-a"), json!({"max_tokens": 99999})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Auth runs before guard: unauthenticated callers still get 401.
    let (st, _) = post_chat(&app, None, json!({"max_tokens": 4096})).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    assert_eq!(
        server.count(),
        0,
        "rejected max_tokens must not reach upstream"
    );

    let (st, ok_body) = post_chat(&app, Some("guard-key-a"), json!({"max_tokens": 64})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ok_body["choices"][0]["message"]["content"], "ok");
    assert_eq!(server.recorded()[0].json()["max_tokens"], json!(64));
}

#[tokio::test]
async fn per_key_rate_limit_returns_429_and_is_independent_across_keys() {
    let server = MockServer::start(|_| MockReply::ok_json(completion_json("fast"))).await;
    let cfg = ChatGuardConfig {
        rate_limit: 3,
        rate_window: Duration::from_secs(60),
        concurrency_limit: 20,
        ..ChatGuardConfig::default()
    };
    let app = app_with_guard(server.base_url(), cfg).await;

    for _ in 0..3 {
        let (st, _) = post_chat(&app, Some("guard-key-a"), json!({})).await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, err) = post_chat(&app, Some("guard-key-a"), json!({})).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert!(err["error"]["message"].is_string());
    assert_eq!(err["error"]["code"], json!("rate_limit_exceeded"));

    // Key B has an independent rate budget.
    let (st, _) = post_chat(&app, Some("guard-key-b"), json!({})).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn per_key_non_stream_concurrency_limit_returns_429_under_inflight_load() {
    let notify = Arc::new(Notify::new());
    let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let server = MockServer::start({
        let notify = notify.clone();
        let started = started.clone();
        move |_| {
            let notify = notify.clone();
            let started = started.clone();
            MockReply::raw(move |mut stream| {
                let notify = notify.clone();
                let started = started.clone();
                async move {
                    if started.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
                        notify.notify_waiters();
                    }
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    let body = serde_json::to_vec(&completion_json("slow ok")).unwrap();
                    let _ =
                        write_simple_response(&mut stream, 200, "application/json", &body).await;
                }
            })
        }
    })
    .await;

    let cfg = ChatGuardConfig {
        concurrency_limit: 2,
        rate_limit: 100,
        non_stream_timeout: Duration::from_secs(5),
        ..ChatGuardConfig::default()
    };
    let app = app_with_guard(server.base_url(), cfg).await;

    let app1 = app.clone();
    let t1 = tokio::spawn(async move { post_chat(&app1, Some("guard-key-a"), json!({})).await });
    let app2 = app.clone();
    let t2 = tokio::spawn(async move { post_chat(&app2, Some("guard-key-a"), json!({})).await });

    tokio::time::timeout(Duration::from_secs(3), notify.notified())
        .await
        .expect("two slow upstream requests should be in flight");

    // Third concurrent request for the same key is rejected with 429 immediately.
    let t0 = Instant::now();
    let (st, err) = post_chat(&app, Some("guard-key-a"), json!({})).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(err["error"]["code"], json!("concurrency_limit_exceeded"));
    assert!(t0.elapsed() < Duration::from_millis(200));

    // Different key is not blocked by key A's concurrency budget.
    let app_b = app.clone();
    let tb = tokio::spawn(async move { post_chat(&app_b, Some("guard-key-b"), json!({})).await });
    assert_eq!(tb.await.unwrap().0, StatusCode::OK);

    assert_eq!(t1.await.unwrap().0, StatusCode::OK);
    assert_eq!(t2.await.unwrap().0, StatusCode::OK);
    assert_eq!(
        server.count(),
        3,
        "429 concurrency reject must not hit upstream"
    );
}

#[tokio::test]
async fn non_stream_timeout_aborts_upstream_http_call_and_closes_socket() {
    let saw_eof = Arc::new(AtomicBool::new(false));
    let server = MockServer::start({
        let saw_eof = saw_eof.clone();
        move |_| {
            let saw_eof = saw_eof.clone();
            MockReply::raw(move |mut stream| {
                let saw_eof = saw_eof.clone();
                async move {
                    let mut buf = [0u8; 256];
                    let read_result =
                        tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buf)).await;
                    if let Ok(Ok(0)) = read_result {
                        saw_eof.store(true, Ordering::SeqCst);
                    }
                }
            })
        }
    })
    .await;

    let cfg = ChatGuardConfig {
        non_stream_timeout: Duration::from_millis(250),
        rate_limit: 100,
        concurrency_limit: 8,
        ..ChatGuardConfig::default()
    };
    let app = app_with_guard(server.base_url(), cfg).await;

    let t0 = Instant::now();
    let (st, body) = post_chat(&app, Some("guard-key-a"), json!({"max_tokens": 200})).await;
    let elapsed = t0.elapsed();
    assert_eq!(st, StatusCode::GATEWAY_TIMEOUT, "body: {body}");
    assert!(body["error"]["message"].is_string());
    assert_eq!(body["error"]["code"], json!("upstream_timeout"));
    assert!(
        elapsed >= Duration::from_millis(200) && elapsed < Duration::from_secs(2),
        "unexpected timeout latency: {elapsed:?}"
    );

    // Wait briefly for the client-side socket close to be observed by server.
    for _ in 0..20 {
        if saw_eof.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_eof.load(Ordering::SeqCst),
        "upstream socket should close when non-stream timeout aborts complete()"
    );
}
