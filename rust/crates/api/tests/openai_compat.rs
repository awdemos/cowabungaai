//! Integration tests for OpenAI-compatible proxy behavior, streaming, errors,
//! validation, readiness, and disconnect cleanup.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::*;
use cowabunga_api::backend::OpenAiCompatBackend;
use cowabunga_api::router::router;
use cowabunga_api::state::AppState;
use cowabunga_db::error::StorageError;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_db::{MemoryStorage, Storage};
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tower::ServiceExt;

async fn test_storage() -> Arc<dyn Storage> {
    let storage = MemoryStorage::new();
    storage
        .add_api_key(
            "test-key".to_string(),
            ApiKeyRecord {
                id: "key-1".to_string(),
                user_id: "user-1".to_string(),
                name: "default".to_string(),
                scopes: Vec::new(),
                allowed_models: Vec::new(),
                allowed_cidrs: Vec::new(),
                workspace_id: None,
            },
        )
        .await;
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

fn make_app(
    storage: Arc<dyn Storage>,
    registry: Arc<ModelRegistry>,
    state_fn: impl FnOnce(AppState) -> AppState,
) -> Router {
    router(Arc::new(state_fn(AppState::new(storage, registry))))
}

async fn app_with_backend(backend: OpenAiCompatBackend) -> Router {
    app_with_backend_models(backend, &[("qwen", "openai-compat")]).await
}

async fn app_with_backend_models(backend: OpenAiCompatBackend, models: &[(&str, &str)]) -> Router {
    let storage = test_storage().await;
    make_app(storage, registry_with(models), |s| {
        s.with_backend(Arc::new(backend))
    })
}

async fn post_chat(app: &Router, body: Value) -> Response {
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

async fn body_bytes(response: Response) -> Vec<u8> {
    to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec()
}

async fn body_value(response: Response) -> Value {
    let bytes = body_bytes(response).await;
    serde_json::from_slice(&bytes).expect("response body must be valid JSON")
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

fn chat_chunk(id: &str, delta: Value, finish_reason: Value) -> String {
    format!(
        "data: {}\n\n",
        json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": 1700000000,
            "model": "upstream-model",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}]
        })
    )
}

#[tokio::test]
async fn non_ascii_error_boundary_and_oversized_bodies() {
    for boundary in [495usize, 498, 499, 500, 501, 502, 503] {
        let body_text = format!("{}{}tail", "a".repeat(boundary), "é");
        let server = MockServer::start(move |_| MockReply::Bytes {
            status: 500,
            content_type: "application/json".to_string(),
            body: body_text.clone().into_bytes(),
        })
        .await;
        let exact_app = app_with_backend(OpenAiCompatBackend::new(
            server.v1_url.clone(),
            "qwen".to_string(),
            None,
        ))
        .await;
        for flag in [false, true] {
            let resp = post_chat(&exact_app, chat_body("qwen", json!({"stream": flag}))).await;
            assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
            let v = body_value(resp).await;
            assert_eq!(v["error"]["type"], "server_error");
            assert!(v["error"]["message"].is_string());
        }
    }

    let emoji_server = MockServer::start(|_| {
        let mut b = vec![b'a'; 498];
        b.extend_from_slice("🚀".as_bytes());
        b.extend_from_slice(b"tail");
        MockReply::Bytes {
            status: 500,
            content_type: "application/json".to_string(),
            body: b,
        }
    })
    .await;
    let emoji_app = app_with_backend(OpenAiCompatBackend::new(
        emoji_server.v1_url.clone(),
        "qwen".to_string(),
        None,
    ))
    .await;
    for flag in [false, true] {
        let resp = post_chat(&emoji_app, chat_body("qwen", json!({"stream": flag}))).await;
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        let _ = body_value(resp).await;
    }

    let big_server = MockServer::start(|_| MockReply::Bytes {
        status: 500,
        content_type: "text/plain".to_string(),
        body: vec![b'x'; 2 * 1024 * 1024],
    })
    .await;
    let big_app = app_with_backend(OpenAiCompatBackend::new(
        big_server.v1_url.clone(),
        "qwen".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&big_app, chat_body("qwen", json!({}))).await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let v = body_value(resp).await;
    assert!(v["error"]["message"].as_str().unwrap().len() < 2000);

    let html_server = MockServer::start(|_| MockReply::Bytes {
        status: 502,
        content_type: "text/html".to_string(),
        body: b"<html><body>nginx proxy http://10.0.0.5 internal</body></html>".to_vec(),
    })
    .await;
    let html_app = app_with_backend(OpenAiCompatBackend::new(
        html_server.v1_url.clone(),
        "qwen".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&html_app, chat_body("qwen", json!({}))).await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let raw = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(!raw.contains("<html>"));
    assert!(!raw.contains("10.0.0.5"));
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed["error"]["type"], "server_error");

    let health_app = app_with_backend(OpenAiCompatBackend::new(
        closed_port_url(),
        "qwen".to_string(),
        None,
    ))
    .await;
    let hz = health_app
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(hz.status(), StatusCode::OK);
}

#[tokio::test]
async fn stream_utf8_split_multiline_data_and_framing() {
    let server = MockServer::start(|_| MockReply::raw(|mut stream| async move {
        write_sse_head(&mut stream).await.unwrap();
        let line1 = "{\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,";
        let line2 = "\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"é🚀\"},\"finish_reason\":null}]}";
        let part1 = format!("data: {line1}\n");
        let part2 = format!("data: {line2}\n\n");
        let all = format!("{part1}{part2}");
        let raw = all.as_bytes();
        // Split inside multi-byte characters deliberately.
        let split_at = raw.windows(4).position(|w| w == "🚀".as_bytes()).unwrap() + 1;
        stream.write_all(&raw[..split_at]).await.unwrap();
        stream.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        stream.write_all(&raw[split_at..]).await.unwrap();
        let c2 = chat_chunk("c1", json!({"content": "!"}), json!(null));
        stream.write_all(c2.as_bytes()).await.unwrap();
        stream.write_all(b"data: [DONE]\n\n").await.unwrap();
        stream.flush().await.unwrap();
        stream.shutdown().await.unwrap();
    })).await;
    let app = app_with_backend(OpenAiCompatBackend::new(
        server.v1_url.clone(),
        "qwen".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&app, chat_body("qwen", json!({"stream": true}))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let text = String::from_utf8(body_bytes(resp).await).unwrap();
    let payloads = sse_data_payloads(&text);
    assert_eq!(payloads.last().map(String::as_str), Some("[DONE]"));
    assert_eq!(payloads.iter().filter(|p| *p == "[DONE]").count(), 1);
    let jsons: Vec<Value> = payloads
        .iter()
        .filter(|p| *p != "[DONE]")
        .map(|p| serde_json::from_str(p).unwrap())
        .collect();
    let content: String = jsons
        .iter()
        .filter_map(|c| c["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(content, "é🚀!");
    assert_eq!(jsons[0]["id"], "c1");
}

#[tokio::test]
async fn stream_clean_eof_without_done_and_malformed_json() {
    let partial = chat_chunk(
        "cmpl-1",
        json!({"role": "assistant", "content": "partial"}),
        json!(null),
    );
    let server = MockServer::start(move |_| {
        let partial = partial.clone();
        MockReply::sse_text(&partial)
    })
    .await;
    let app = app_with_backend(OpenAiCompatBackend::new(
        server.v1_url.clone(),
        "qwen".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&app, chat_body("qwen", json!({"stream": true}))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let text = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(text.contains("partial"));
    assert!(
        !text.contains("[DONE]"),
        "must not emit DONE on premature EOF: {text}"
    );
    let errors: Vec<Value> = sse_data_payloads(&text)
        .iter()
        .filter(|p| p.as_str() != "[DONE]")
        .map(|p| serde_json::from_str(p).unwrap())
        .filter(|v: &Value| !v["error"].is_null())
        .collect();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["error"]["type"], "server_error");
    assert_eq!(errors[0]["error"]["code"], "stream_interrupted");

    // Malformed JSON data line must produce an error, never DONE.
    let bad_server = MockServer::start(|_| MockReply::sse_text("data: {not valid json}\n\n")).await;
    let bad_app = app_with_backend(OpenAiCompatBackend::new(
        bad_server.v1_url.clone(),
        "qwen".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&bad_app, chat_body("qwen", json!({"stream": true}))).await;
    let text = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(text.contains("\"code\":\"stream_interrupted\""));
    assert!(!text.contains("[DONE]"));

    // Transport error (Content-Length larger than bytes actually sent) -> error, no DONE.
    let trunc_server = MockServer::start(|_| MockReply::raw(|mut stream| async move {
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 10000\r\nConnection: close\r\n\r\n").await.unwrap();
        stream.write_all(b"data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n").await.unwrap();
        stream.flush().await.unwrap();
        stream.shutdown().await.unwrap();
    })).await;
    let trunc_app = app_with_backend(OpenAiCompatBackend::new(
        trunc_server.v1_url.clone(),
        "qwen".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&trunc_app, chat_body("qwen", json!({"stream": true}))).await;
    let text = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(text.contains("\"code\":\"stream_interrupted\""));
    assert!(!text.contains("[DONE]"));

    // Terminal finish_reason followed by clean EOF (without [DONE]) completes cleanly.
    let eof_after_finish =
        MockServer::start(|_| MockReply::sse_text(&chat_chunk("cf", json!({}), json!("stop"))))
            .await;
    let ef_app = app_with_backend(OpenAiCompatBackend::new(
        eof_after_finish.v1_url.clone(),
        "qwen".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&ef_app, chat_body("qwen", json!({"stream": true}))).await;
    let text = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(text.contains("[DONE]"));
    assert!(!text.contains("stream_interrupted"));

    // Mid-stream upstream error JSON object -> error frame and no DONE.
    let mid_err = MockServer::start(|_| {
        MockReply::sse_text(
            &(chat_chunk("m", json!({"content": "x"}), json!(null))
                + "data: {\"error\":{\"message\":\"boom\",\"type\":\"server_error\"}}\n\n"),
        )
    })
    .await;
    let me_app = app_with_backend(OpenAiCompatBackend::new(
        mid_err.v1_url.clone(),
        "qwen".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&me_app, chat_body("qwen", json!({"stream": true}))).await;
    let text = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(text.contains("stream_interrupted"));
    assert!(!text.contains("[DONE]"));
}

#[tokio::test]
async fn unary_preserves_finish_reason_reasoning_tools_logprobs() {
    let server = MockServer::start(|req| {
        let body = req.json();
        if body["stream"] == true {
            return MockReply::sse_text("");
        }
        MockReply::ok_json(json!({
            "id": "chatcmpl-unary1",
            "object": "chat.completion",
            "created": 1700000001,
            "model": "upstream-weights-name",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "",
                    "reasoning_content": "Let me think about 17+25.",
                    "tool_calls": [{
                        "id": "call_abc",
                        "type": "function",
                        "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}
                    }]
                },
                "finish_reason": "tool_calls",
                "logprobs": {"content": [{"token": "Hello", "logprob": -0.1}]}
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 5, "total_tokens": 35}
        }))
    })
    .await;
    let app = app_with_backend(OpenAiCompatBackend::new(
        server.v1_url.clone(),
        "upstream-weights-name".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(
        &app,
        chat_body("qwen", json!({"max_tokens": 16, "logprobs": true})),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_value(resp).await;
    assert_eq!(v["model"], "qwen");
    assert_eq!(v["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(
        v["choices"][0]["message"]["reasoning_content"],
        "Let me think about 17+25."
    );
    assert_eq!(
        v["choices"][0]["message"]["tool_calls"][0]["id"],
        "call_abc"
    );
    assert_eq!(
        v["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        "get_weather"
    );
    assert_eq!(
        v["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
        "{\"city\":\"Paris\"}"
    );
    assert_eq!(v["choices"][0]["logprobs"]["content"][0]["token"], "Hello");
    assert_eq!(v["usage"]["prompt_tokens"], 30);
    assert_eq!(v["usage"]["completion_tokens"], 5);
    assert_eq!(v["usage"]["total_tokens"], 35);

    let len_server = MockServer::start(|_| MockReply::ok_json(json!({
        "id": "chatcmpl-len",
        "created": 1700000002,
        "model": "upstream",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "abc"}, "finish_reason": "length"}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })))
    .await;
    let len_app = app_with_backend(OpenAiCompatBackend::new(
        len_server.v1_url.clone(),
        "upstream".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&len_app, chat_body("qwen", json!({"max_tokens": 5}))).await;
    let v = body_value(resp).await;
    assert_eq!(v["choices"][0]["finish_reason"], "length");
    assert_eq!(v["usage"]["completion_tokens"], 5);
}

#[tokio::test]
async fn stream_preserves_finish_reason_reasoning_usage_and_tool_calls() {
    let upstream_body = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let capture = upstream_body.clone();
    let usage_sse = format!(
        "data: {}\n\n",
        json!({
            "id": "s-1",
            "object": "chat.completion.chunk",
            "created": 1700000000,
            "model": "upstream",
            "choices": [],
            "usage": {"prompt_tokens": 30, "completion_tokens": 5, "total_tokens": 35}
        })
    );
    let sse_body = format!(
        "{}{}{}{}data: [DONE]\n\n",
        chat_chunk(
            "s-1",
            json!({"role": "assistant", "reasoning_content": "thinking..."}),
            json!(null)
        ),
        chat_chunk("s-1", json!({"content": "Answer"}), json!(null)),
        chat_chunk("s-1", json!({}), json!("length")),
        usage_sse
    );
    let server = MockServer::start(move |req| {
        capture.lock().unwrap().push(req.json());
        MockReply::sse_text(&sse_body)
    })
    .await;
    let app = app_with_backend(OpenAiCompatBackend::new(
        server.v1_url.clone(),
        "upstream".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(
        &app,
        chat_body(
            "qwen",
            json!({"stream": true, "stream_options": {"include_usage": true}, "max_tokens": 16}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let text = String::from_utf8(body_bytes(resp).await).unwrap();
    let payloads = sse_data_payloads(&text);
    assert_eq!(payloads.last().map(String::as_str), Some("[DONE]"));
    assert_eq!(payloads.iter().filter(|p| *p == "[DONE]").count(), 1);

    let chunks: Vec<Value> = payloads
        .iter()
        .filter(|p| *p != "[DONE]")
        .map(|p| serde_json::from_str(p).unwrap())
        .collect();

    // Non-terminal chunks: finish_reason null. Exactly one terminal "length" chunk.
    let terminal: Vec<&Value> = chunks
        .iter()
        .filter(|c| {
            c["choices"]
                .as_array()
                .is_some_and(|a| a.iter().any(|ch| !ch["finish_reason"].is_null()))
        })
        .collect();
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0]["choices"][0]["finish_reason"], "length");
    let non_terminal_with_choices: Vec<&Value> = chunks
        .iter()
        .filter(|c| {
            c["choices"]
                .as_array()
                .is_some_and(|a| !a.is_empty() && a.iter().all(|ch| ch["finish_reason"].is_null()))
        })
        .collect();
    assert_eq!(non_terminal_with_choices.len(), 2);
    assert!(
        non_terminal_with_choices
            .iter()
            .all(|c| c["choices"][0]["finish_reason"].is_null())
    );
    for c in &chunks {
        assert_eq!(c["model"], "qwen");
        assert_eq!(c["id"], "s-1");
    }

    // Reasoning content preserved.
    assert!(chunks.iter().any(|c| {
        c["choices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|ch| ch["delta"]["reasoning_content"] == "thinking...")
    }));

    // Usage-only chunk has empty choices and exact usage, no fake assistant choice.
    let usage_chunks: Vec<&Value> = chunks.iter().filter(|c| !c["usage"].is_null()).collect();
    assert_eq!(usage_chunks.len(), 1);
    assert_eq!(usage_chunks[0]["choices"], json!([]));
    assert_eq!(usage_chunks[0]["usage"]["prompt_tokens"], 30);
    assert_eq!(usage_chunks[0]["usage"]["completion_tokens"], 5);
    assert_eq!(usage_chunks[0]["usage"]["total_tokens"], 35);

    // First chunk has role assistant; non-initial deltas do not add role.
    let deltas_with_role: Vec<&Value> = chunks
        .iter()
        .filter(|c| {
            c["choices"]
                .as_array()
                .is_some_and(|a| a.iter().any(|ch| ch["delta"].get("role").is_some()))
        })
        .collect();
    assert_eq!(deltas_with_role.len(), 1);

    // stream_options forwarded upstream.
    {
        let recorded = upstream_body.lock().unwrap();
        assert_eq!(recorded[0]["stream_options"]["include_usage"], true);
        assert_eq!(recorded[0]["max_tokens"], 16);
    }

    // Stream tool_calls indexed deltas and finish_reason "tool_calls".
    let tool_sse = format!(
        "{}{}data: [DONE]\n\n",
        "data: {\"id\":\"t1\",\"created\":1,\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"t1\",\"created\":1,\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"city\\\":\\\"Paris\\\"}\"}}]},\"finish_reason\":null}]}\n\ndata: {\"id\":\"t1\",\"created\":1,\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n"
    );
    let t_server = MockServer::start(move |_| MockReply::sse_text(&tool_sse)).await;
    let t_app = app_with_backend(OpenAiCompatBackend::new(
        t_server.v1_url.clone(),
        "upstream".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&t_app, chat_body("qwen", json!({"stream": true, "tools": [{"type":"function","function":{"name":"get_weather"}}]}))).await;
    let text = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(text.contains("\"finish_reason\":\"tool_calls\""));
    assert!(text.contains("call_1"));
    assert!(text.contains("get_weather"));
    assert!(text.contains("Paris"));
    assert!(text.contains("[DONE]"));
}

#[tokio::test]
async fn request_fields_forwarding_and_roundtrip() {
    let server = MockServer::start(|req| {
        let body = req.json();
        MockReply::ok_json(json!({
            "id": "r1",
            "created": 1700000000,
            "model": body["model"].clone(),
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }))
    })
    .await;
    let app = app_with_backend(OpenAiCompatBackend::new(
        server.v1_url.clone(),
        "upstream-qwen".to_string(),
        None,
    ))
    .await;

    // stop array accepted and forwarded, null max_tokens accepted and omitted.
    let resp = post_chat(
        &app,
        chat_body(
            "qwen",
            json!({
                "stop": ["3", "4"],
                "max_tokens": null,
                "temperature": null,
                "top_p": null,
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // stop string forwarded.
    let resp = post_chat(&app, chat_body("qwen", json!({"stop": "END"}))).await;
    assert_eq!(resp.status(), StatusCode::OK);

    // malformed stop integer -> HTTP 400 JSON invalid_request_error, never 422.
    let resp = post_chat(&app, chat_body("qwen", json!({"stop": 123}))).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(
        resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    let v = body_value(resp).await;
    assert_eq!(v["error"]["type"], "invalid_request_error");

    // tools + tool round-trip fields + extras forwarded; n not forwarded.
    let tools = json!([{"type": "function", "function": {"name": "get_weather", "parameters": {"type": "object"}}}]);
    let resp = post_chat(&app, json!({
        "model": "qwen",
        "messages": [
            {"role": "user", "content": "weather in Paris?"},
            {"role": "assistant", "content": "", "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "sunny"}
        ],
        "tools": tools,
        "tool_choice": "auto",
        "response_format": {"type": "json_object"},
        "seed": 7,
        "top_k": 20,
        "frequency_penalty": 0.1,
        "presence_penalty": 0.2,
        "n": 1,
    })).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].json()["stop"], json!(["3", "4"]));
    assert!(reqs[0].json().get("max_tokens").is_none());
    assert!(reqs[0].json().get("temperature").is_none());
    assert!(reqs[0].json().get("top_p").is_none());
    assert_eq!(reqs[1].json()["stop"], "END");

    let fourth = reqs[2].json();
    assert_eq!(fourth["tools"], tools);
    assert_eq!(fourth["tool_choice"], "auto");
    assert_eq!(fourth["response_format"]["type"], "json_object");
    assert_eq!(fourth["seed"], 7);
    assert_eq!(fourth["top_k"], 20);
    assert_eq!(fourth["frequency_penalty"], 0.1);
    assert_eq!(fourth["presence_penalty"], 0.2);
    assert!(fourth.get("n").is_none());
    assert_eq!(fourth["model"], "upstream-qwen");
    assert_eq!(fourth["messages"][1]["tool_calls"][0]["id"], "call_1");
    assert_eq!(fourth["messages"][2]["tool_call_id"], "call_1");
}

#[tokio::test]
async fn parameter_validation_rejects_before_upstream() {
    let server = MockServer::start(|_| MockReply::ok_json(json!({
        "id": "ok",
        "created": 1,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    })))
    .await;
    let app = app_with_backend(OpenAiCompatBackend::new(
        server.v1_url.clone(),
        "upstream".to_string(),
        None,
    ))
    .await;

    let invalid_cases = [
        json!({"max_tokens": -5}),
        json!({"max_tokens": -1}),
        json!({"max_tokens": 0}),
        json!({"max_tokens": 32769}),
        json!({"max_completion_tokens": 0}),
        json!({"temperature": -0.1}),
        json!({"temperature": 99}),
        json!({"temperature": 2.5}),
        json!({"top_p": 0}),
        json!({"top_p": -0.5}),
        json!({"top_p": 1.5}),
        json!({"messages": [{"role": "bogus", "content": "x"}]}),
        json!({"messages": [{"role": format!("{}{}", "a".repeat(201), "é"), "content": "x"}]}),
        json!({"reasoning_effort": ""}),
        json!({"reasoning_effort": 123}),
        json!({"stop": [1, 2]}),
    ];
    for extra in invalid_cases {
        let resp = post_chat(&app, chat_body("qwen", extra.clone())).await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "case {extra} must be 400"
        );
        assert!(
            resp.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("application/json")
        );
        let v = body_value(resp).await;
        assert_eq!(v["error"]["type"], "invalid_request_error", "case {extra}");
        assert!(v["error"]["message"].is_string());
    }
    assert_eq!(
        server.count(),
        0,
        "invalid parameters must not reach upstream"
    );

    let valid_cases = [
        json!({"max_tokens": 1}),
        json!({"max_tokens": 32768}),
        json!({"temperature": 0.0}),
        json!({"temperature": 2.0}),
        json!({"top_p": 0.05}),
        json!({"top_p": 1.0}),
        json!({"messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "hello"},
            {"role": "tool", "tool_call_id": "t1", "content": "out"}
        ]}),
    ];
    for extra in &valid_cases {
        let resp = post_chat(&app, chat_body("qwen", extra.clone())).await;
        assert_eq!(resp.status(), StatusCode::OK, "case {extra} should pass");
        let _ = body_value(resp).await;
    }
    assert_eq!(server.count(), valid_cases.len());
}

#[tokio::test]
async fn upstream_error_status_mapping_and_reasoning_effort_passthrough() {
    let server = MockServer::start(|req| {
        let b = req.json();
        if let Some(effort) = b["reasoning_effort"].as_str() {
            if effort == "medium" {
                return MockReply::Json {
                    status: 400,
                    body: json!({
                        "error": {
                            "message": "reasoning_effort \"medium\" is not supported by the chat template, supported levels: low, high, xhigh",
                            "type": "invalid_request_error",
                            "code": 400
                        }
                    }),
                };
            }
            return MockReply::ok_json(json!({
                "id": "ok",
                "created": 1,
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }));
        }
        if b["messages"][0]["content"] == "trigger-500" {
            return MockReply::Json {
                status: 500,
                body: json!({"error": {"message": "Error: Jinja Exception: Unexpected message role internal template details"}}),
            };
        }
        MockReply::Json {
            status: 400,
            body: json!({
                "error": {
                    "code": "context_length_exceeded",
                    "message": "This model's maximum context length is 262144 tokens",
                    "type": "invalid_request_error"
                }
            }),
        }
    })
    .await;
    let app = app_with_backend(OpenAiCompatBackend::new(
        server.v1_url.clone(),
        "upstream".to_string(),
        None,
    ))
    .await;

    // Upstream 400 context_length_exceeded -> API 400 with code and message intact.
    let resp = post_chat(
        &app,
        chat_body(
            "qwen",
            json!({"messages": [{"role":"user","content":"x"}], "marker": 1}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_value(resp).await;
    assert_eq!(v["error"]["type"], "invalid_request_error");
    assert_eq!(v["error"]["code"], "context_length_exceeded");
    assert_eq!(
        v["error"]["message"],
        "This model's maximum context length is 262144 tokens"
    );

    // Upstream 500 -> 502 and no raw template error leakage.
    let resp = post_chat(
        &app,
        chat_body(
            "qwen",
            json!({"messages": [{"role": "user", "content": "trigger-500"}]}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let v = body_value(resp).await;
    assert_eq!(v["error"]["type"], "server_error");
    assert!(!v["error"]["message"].as_str().unwrap().contains("Jinja"));

    // Connection refused -> 502 JSON envelope.
    let down_app = app_with_backend(OpenAiCompatBackend::new(
        closed_port_url(),
        "upstream".to_string(),
        None,
    ))
    .await;
    let resp = post_chat(&down_app, chat_body("qwen", json!({}))).await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let v = body_value(resp).await;
    assert!(v["error"]["message"].is_string());

    // reasoning_effort values forwarded verbatim; medium triggers upstream 400 -> API 400.
    for effort in [
        "none",
        "minimal",
        "low",
        "medium",
        "high",
        "xhigh",
        "off",
        "model-specific-effort",
    ] {
        let resp = post_chat(&app, chat_body("qwen", json!({"reasoning_effort": effort}))).await;
        if effort == "medium" {
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
            let v = body_value(resp).await;
            assert!(v["error"]["message"].as_str().unwrap().contains("medium"));
        } else {
            assert_eq!(resp.status(), StatusCode::OK, "effort {effort}");
            let _ = body_value(resp).await;
        }
    }
    let reqs: Vec<Value> = server
        .recorded()
        .iter()
        .filter(|r| r.json().get("reasoning_effort").is_some())
        .map(|r| r.json()["reasoning_effort"].clone())
        .collect();
    assert_eq!(reqs.len(), 8);
    assert_eq!(reqs[3], "medium");
    assert_eq!(reqs[6], "off");
}

#[tokio::test]
async fn models_stable_created_retrieve_and_auth() {
    let storage = test_storage().await;
    let app = make_app(
        storage,
        registry_with(&[
            ("stub-model", "stub"),
            ("ThinkingCap-Test", "openai-compat"),
        ]),
        |s| s,
    );

    let get = |path: String| {
        let app = app.clone();
        async move {
            app.clone()
                .oneshot(
                    Request::get(path)
                        .header(header::AUTHORIZATION, "Bearer test-key")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
        }
    };

    let l1 = body_value(get("/openai/v1/models".to_string()).await).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let l2 = body_value(get("/openai/v1/models".to_string()).await).await;
    assert_eq!(l1["data"].as_array().unwrap().len(), 2);
    for m1 in l1["data"].as_array().unwrap() {
        let m2 = l2["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == m1["id"])
            .unwrap();
        assert_eq!(m1["created"], m2["created"]);
        assert!(m1["created"].as_i64().unwrap() > 0);
    }

    let r = get("/openai/v1/models/ThinkingCap-Test".to_string()).await;
    assert_eq!(r.status(), StatusCode::OK);
    let mv = body_value(r).await;
    assert_eq!(mv["id"], "ThinkingCap-Test");
    assert_eq!(mv["object"], "model");
    assert_eq!(mv["created"], l1["data"].as_array().unwrap()[1]["created"]);

    let r404 = get("/openai/v1/models/nope".to_string()).await;
    assert_eq!(r404.status(), StatusCode::NOT_FOUND);
    let v404 = body_value(r404).await;
    assert!(v404["error"]["message"].is_string());

    let unauth = app
        .clone()
        .oneshot(
            Request::get("/openai/v1/models/ThinkingCap-Test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let uv = body_value(unauth).await;
    assert_eq!(uv["error"]["type"], "authentication_error");

    let unrouted = get("/openai/v1/nonexistent".to_string()).await;
    assert_eq!(unrouted.status(), StatusCode::NOT_FOUND);
    let ur = body_value(unrouted).await;
    assert!(ur["error"]["message"].is_string());
}

#[tokio::test]
async fn malformed_json_and_unknown_model_openai_envelope() {
    let app = app_with_backend(OpenAiCompatBackend::new(
        closed_port_url(),
        "qwen".to_string(),
        None,
    ))
    .await;
    for bad in ["{not json", "[1,2,3]"] {
        let resp = app
            .clone()
            .oneshot(
                Request::post("/openai/v1/chat/completions")
                    .header(header::AUTHORIZATION, "Bearer test-key")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(bad.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert!(
            resp.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("application/json")
        );
        let v = body_value(resp).await;
        assert_eq!(v["error"]["type"], "invalid_request_error");
    }

    let wrong_type = post_chat(&app, json!({"model": "qwen", "messages": "not-a-list"})).await;
    assert_eq!(wrong_type.status(), StatusCode::BAD_REQUEST);
    let wt = body_value(wrong_type).await;
    assert_eq!(wt["error"]["type"], "invalid_request_error");

    let unknown = post_chat(&app, chat_body("does-not-exist", json!({}))).await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    let unk = body_value(unknown).await;
    assert!(unk["error"]["message"].is_string());
    assert_eq!(unk["error"]["type"], "invalid_request_error");
}

struct FailingDbStorage;

#[async_trait::async_trait]
impl Storage for FailingDbStorage {
    async fn health_check(&self) -> Result<(), StorageError> {
        Err(StorageError::Database("simulated db failure".to_string()))
    }
    async fn get_api_key(&self, _key: &str) -> Result<ApiKeyRecord, StorageError> {
        Err(StorageError::NotFound)
    }
    async fn record_api_key_usage(&self, _key_id: &str) -> Result<(), StorageError> {
        Ok(())
    }
}

#[tokio::test]
async fn ready_probes_model_backend_and_database() {
    // Healthy mock upstream serving GET /v1/models and/or GET /health.
    let healthy = MockServer::start(|req| {
        if req.path == "/v1/models" || req.path == "/models" || req.path.ends_with("/health") {
            MockReply::ok_json(json!({"object": "list", "data": []}))
        } else {
            MockReply::Json {
                status: 404,
                body: json!({}),
            }
        }
    })
    .await;
    let storage = test_storage().await;
    let models = registry_with(&[("stub-model", "stub"), ("qwen", "openai-compat")]);
    let healthy_app = make_app(storage.clone(), models.clone(), |s| {
        s.with_backend(Arc::new(OpenAiCompatBackend::new(
            healthy.v1_url.clone(),
            "qwen".to_string(),
            None,
        )))
    });

    let r = healthy_app
        .clone()
        .oneshot(Request::get("/ready").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let rv = body_value(r).await;
    assert_eq!(rv["ready"], true);
    assert_eq!(rv["checks"]["models"], true);
    assert_eq!(rv["checks"]["database"], true);

    let hz = healthy_app
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(hz.status(), StatusCode::OK);
    let hzv = body_value(hz).await;
    assert_eq!(hzv["models_loaded"], 1);

    // Downstream backend unreachable -> /ready 503 with models:false, liveness still 200.
    let down_backend = OpenAiCompatBackend::new(closed_port_url(), "qwen".to_string(), None);
    let down_app = make_app(test_storage().await, models.clone(), |s| {
        s.with_backend(Arc::new(down_backend))
    });
    let r = down_app
        .clone()
        .oneshot(Request::get("/ready").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    let rv = body_value(r).await;
    assert_eq!(rv["ready"], false);
    assert_eq!(rv["checks"]["models"], false);
    assert_eq!(rv["checks"]["database"], true);

    for path in ["/live", "/healthz"] {
        let l = down_app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(l.status(), StatusCode::OK);
    }

    // Database failure -> /ready 503 with database:false.
    let db_down = make_app(
        Arc::new(FailingDbStorage),
        registry_with(&[("stub-model", "stub")]),
        |s| s,
    );
    let r = db_down
        .oneshot(Request::get("/ready").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    let rv = body_value(r).await;
    assert_eq!(rv["ready"], false);
    assert_eq!(rv["checks"]["database"], false);
}

#[tokio::test]
async fn disconnect_during_upstream_silence_closes_upstream_socket() {
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
    let closed_tx = Arc::new(std::sync::Mutex::new(Some(closed_tx)));
    let tx_for_handler = closed_tx.clone();

    let upstream = MockServer::start(move |_req| {
        let closed_tx = tx_for_handler.clone();
        MockReply::raw(move |mut stream| async move {
            write_sse_head(&mut stream).await.unwrap();
            let c1 = chat_chunk(
                "c1",
                json!({"role": "assistant", "content": "C1"}),
                json!(null),
            );
            stream.write_all(c1.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();

            // Stay silent until the API closes its upstream connection.
            let mut buf = [0u8; 256];
            loop {
                match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
                    Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                    Ok(Ok(_)) => continue,
                }
            }
            if let Some(tx) = closed_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = stream.shutdown().await;
        })
    })
    .await;

    let app = app_with_backend(OpenAiCompatBackend::new(
        upstream.v1_url.clone(),
        "qwen".to_string(),
        None,
    ))
    .await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let mut client = TcpStream::connect(api_addr).await.unwrap();
    let body = chat_body("qwen", json!({"stream": true})).to_string();
    let req = format!(
        "POST /openai/v1/chat/completions HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer test-key\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        api_addr,
        body.len(),
        body
    );
    client.write_all(req.as_bytes()).await.unwrap();
    client.flush().await.unwrap();

    // Read downstream SSE until C1 arrives.
    let mut received = Vec::new();
    let mut buf = [0u8; 1024];
    let saw_c1 = tokio::time::timeout(Duration::from_secs(3), async {
        while received.len() < 64 * 1024 {
            let n = client.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            received.extend_from_slice(&buf[..n]);
            if String::from_utf8_lossy(&received).contains("C1") {
                break;
            }
        }
        String::from_utf8_lossy(&received).contains("C1")
    })
    .await
    .unwrap_or(false);
    assert!(saw_c1, "expected first SSE chunk C1 from API");

    // Close downstream client socket while upstream stays completely silent.
    drop(client);

    let observed_eof = tokio::time::timeout(Duration::from_secs(1), closed_rx).await;
    assert!(
        observed_eof.is_ok(),
        "upstream must observe EOF within 1s after client disconnect"
    );
    server_task.abort();
}

#[tokio::test]
async fn stream_header_and_idle_timeouts() {
    // Header stall -> HTTP 504 within bound.
    let stall_server = MockServer::start(|_| {
        MockReply::raw(|stream| async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(stream);
        })
    })
    .await;
    let backend = OpenAiCompatBackend::new(stall_server.v1_url.clone(), "qwen".to_string(), None)
        .with_stream_timeouts(Duration::from_millis(300), Duration::from_secs(5));
    let app = app_with_backend(backend).await;
    let start = Instant::now();
    let resp = post_chat(&app, chat_body("qwen", json!({"stream": true}))).await;
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    let v = body_value(resp).await;
    assert_eq!(v["error"]["type"], "server_error");
    assert!(start.elapsed() < Duration::from_secs(2));

    // Idle stall after first chunk -> SSE error frame within idle bound and no DONE.
    let idle_server = MockServer::start(|_| {
        MockReply::raw(|mut stream| async move {
            write_sse_head(&mut stream).await.unwrap();
            let c1 = chat_chunk("i1", json!({"content": "first"}), json!(null));
            stream.write_all(c1.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
            let _ = stream.shutdown().await;
        })
    })
    .await;
    let backend2 = OpenAiCompatBackend::new(idle_server.v1_url.clone(), "qwen".to_string(), None)
        .with_stream_timeouts(Duration::from_secs(5), Duration::from_millis(350));
    let app2 = app_with_backend(backend2).await;
    let start = Instant::now();
    let resp = post_chat(&app2, chat_body("qwen", json!({"stream": true}))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let text = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(text.contains("first"));
    assert!(text.contains("stream_interrupted"));
    assert!(!text.contains("[DONE]"));

    // Healthy slow stream emitting faster than idle timeout is never cut off by a total limit.
    let slow_ok_server = MockServer::start(|_| {
        MockReply::raw(|mut stream| async move {
            write_sse_head(&mut stream).await.unwrap();
            for i in 0..4 {
                let c = chat_chunk(
                    "slow",
                    json!({"content": format!("p{i} ")}),
                    if i == 3 { json!("stop") } else { json!(null) },
                );
                stream.write_all(c.as_bytes()).await.unwrap();
                stream.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            stream.write_all(b"data: [DONE]\n\n").await.unwrap();
            stream.flush().await.unwrap();
            stream.shutdown().await.unwrap();
        })
    })
    .await;
    let backend3 =
        OpenAiCompatBackend::new(slow_ok_server.v1_url.clone(), "qwen".to_string(), None)
            .with_stream_timeouts(Duration::from_secs(2), Duration::from_millis(500));
    let app3 = app_with_backend(backend3).await;
    let resp = post_chat(&app3, chat_body("qwen", json!({"stream": true}))).await;
    let text = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(text.contains("p0 ") && text.contains("p3 "));
    assert!(text.contains("[DONE]"));
    assert!(!text.contains("stream_interrupted"));
}

#[tokio::test]
async fn per_model_backend_mapping_uses_configured_upstream_model() {
    let upstream1 = MockServer::start(|req| {
        MockReply::ok_json(json!({
            "id": "m1", "created": 1, "model": req.json()["model"].clone(),
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "from-1"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }))
    })
    .await;
    let upstream2 = MockServer::start(|req| {
        MockReply::ok_json(json!({
            "id": "m2", "created": 1, "model": req.json()["model"].clone(),
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "from-2"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }))
    })
    .await;

    let storage = test_storage().await;
    let app = make_app(
        storage,
        registry_with(&[
            ("first-model", "openai-compat"),
            ("second-model", "openai-compat"),
        ]),
        |s| {
            s.with_backend(Arc::new(OpenAiCompatBackend::new(
                upstream1.v1_url.clone(),
                "weights-alpha".to_string(),
                None,
            )))
            .with_model_backend(
                "first-model",
                Arc::new(OpenAiCompatBackend::new(
                    upstream1.v1_url.clone(),
                    "weights-alpha".to_string(),
                    None,
                )),
            )
            .with_model_backend(
                "second-model",
                Arc::new(OpenAiCompatBackend::new(
                    upstream2.v1_url.clone(),
                    "weights-beta".to_string(),
                    None,
                )),
            )
        },
    );

    let r1 = body_value(post_chat(&app, chat_body("first-model", json!({}))).await).await;
    let r2 = body_value(post_chat(&app, chat_body("second-model", json!({}))).await).await;
    assert_eq!(r1["model"], "first-model");
    assert_eq!(r2["model"], "second-model");
    assert_eq!(r1["choices"][0]["message"]["content"], "from-1");
    assert_eq!(r2["choices"][0]["message"]["content"], "from-2");
    assert_eq!(upstream1.recorded()[0].json()["model"], "weights-alpha");
    assert_eq!(upstream2.recorded()[0].json()["model"], "weights-beta");
}
