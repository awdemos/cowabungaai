//! Integration tests for per-model backend routing (`ops-2` Scope B) through
//! `create_chat_completion` via `router(state)` using `model_backends` map.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

use common::{MockReply, MockServer};
use cowabunga_api::backend::{GrpcBackend, OpenAiCompatBackend};
use cowabunga_api::router::router;
use cowabunga_api::state::AppState;
use cowabunga_db::MemoryStorage;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;

async fn base_state(registry_models: Vec<(&str, &str)>) -> AppState {
    let storage = MemoryStorage::new();
    storage
        .add_api_key(
            "test-key".to_string(),
            ApiKeyRecord {
                id: "key-1".to_string(),
                user_id: "user-1".to_string(),
                name: "test".to_string(),
                scopes: Vec::new(),
                allowed_models: Vec::new(),
                allowed_cidrs: Vec::new(),
                workspace_id: None,
            },
        )
        .await;
    let mut registry = ModelRegistry::new();
    for (name, kind) in registry_models {
        registry.add(Model {
            name: name.to_string(),
            backend: kind.to_string(),
        });
    }
    AppState::new(Arc::new(storage), Arc::new(registry))
}

async fn post_chat(app: &axum::Router, body: Value) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::post("/openai/v1/chat/completions")
                .header(header::AUTHORIZATION, "Bearer test-key")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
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
async fn grpc_model_routes_via_model_backends_map_and_unregistered_is_404() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    tokio::spawn(async move {
        cowabunga_repeater::serve(addr).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(150)).await;

    let mut grpc = GrpcBackend::new();
    grpc.register(
        "llama-cpp-python",
        format!("http://{addr}")
            .parse::<tonic::transport::Endpoint>()
            .unwrap(),
    )
    .await
    .unwrap();

    // Keep state.backend as the default StubBackend to prove model_backends wins.
    let state = base_state(vec![("llama-cpp-python", "grpc"), ("stub-model", "stub")]).await;
    let state = Arc::new(state.with_model_backend("llama-cpp-python", Arc::new(grpc)));
    let app = router(state);

    let (st, body) = post_chat(
        &app,
        json!({
            "model": "llama-cpp-python",
            "messages": [{"role": "user", "content": "ping from grpc test"}],
            "stream": false,
            "max_tokens": 32
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body: {body}");
    assert!(
        body["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .contains("ping from grpc test")
    );

    let (st, err) = post_chat(
        &app,
        json!({
            "model": "vllm-unregistered",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": false
        }),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(err["error"]["message"].is_string());

    // Stub model still routes to stub backend independently.
    let (st, stub_body) = post_chat(
        &app,
        json!({
            "model": "stub-model",
            "messages": [{"role": "user", "content": "hi stub"}],
            "stream": false
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body: {stub_body}");
}

#[tokio::test]
async fn openai_compat_model_alias_routes_via_model_backends_map() {
    let server = MockServer::start(|_| {
        MockReply::ok_json(json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "created": 1700000000,
            "model": "upstream-specific",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hello from http"},
                "finish_reason": "stop"
            }]
        }))
    })
    .await;

    let backend = OpenAiCompatBackend::new(server.base_url(), "upstream-default".to_string(), None)
        .with_model_mapping("public-model", "upstream-specific");
    let state = base_state(vec![("public-model", "openai-compat")]).await;
    let app = router(Arc::new(
        state.with_model_backend("public-model", Arc::new(backend)),
    ));

    let (st, body) = post_chat(
        &app,
        json!({
            "model": "public-model",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": false
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body: {body}");
    assert_eq!(body["choices"][0]["message"]["content"], "hello from http");

    let recorded = server.requests.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].path, "/v1/chat/completions");
    assert_eq!(recorded[0].json()["model"], "upstream-specific");
}
