//! Pack 6 resumable, background, and idempotent run integration tests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use cowabunga_api::auth::AuthUser;
use cowabunga_api::backend::{Backend, OpenAiChunkStream};
use cowabunga_api::error::ApiError;
use cowabunga_api::pack3_runtime::{Pack3Runtime, SidecarConfig};
use cowabunga_api::router::{ChatGuardConfig, router_with_chat_config};
use cowabunga_api::state::AppState;
use cowabunga_api::types::chat::ChatCompletionRequest;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_db::{MemoryStorage, Storage};
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;
use cowabunga_sdk::generated::chat::ChatCompletionResponse as GrpcChatResponse;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tower::ServiceExt;

struct RunMockBackend {
    chunks: usize,
    delay_ms: u64,
    calls: AtomicUsize,
}

#[async_trait]
impl Backend for RunMockBackend {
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
        Err(ApiError::InvalidRequest("grpc stream unused".to_string()))
    }

    async fn complete_openai(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<Value, ApiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let content = expected_text(self.chunks);
        Ok(json!({
            "id": "chatcmpl-unary-mock",
            "object": "chat.completion",
            "created": 1,
            "model": request.model,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 12, "completion_tokens": self.chunks * 2, "total_tokens": 12 + self.chunks * 2}
        }))
    }

    async fn complete_stream_openai(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<OpenAiChunkStream, ApiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let n = self.chunks;
        let delay = Duration::from_millis(self.delay_ms);
        let model = request.model.clone();
        Ok(futures::stream::unfold((0usize, 0u8), move |(idx, phase)| {
            let model = model.clone();
            async move {
                match phase {
                    0 if idx < n => {
                        if !delay.is_zero() {
                            tokio::time::sleep(delay).await;
                        }
                        let chunk = json!({
                            "id": "chatcmpl-stream-mock",
                            "object": "chat.completion.chunk",
                            "created": 1,
                            "model": model,
                            "choices": [{"index": 0, "delta": {"content": format!("tok{idx} ")}, "finish_reason": null}]
                        });
                        Some((Ok(Some(chunk)), (idx + 1, 0)))
                    }
                    0 => {
                        let usage_chunk = json!({
                            "id": "chatcmpl-stream-mock",
                            "object": "chat.completion.chunk",
                            "created": 1,
                            "model": model,
                            "choices": [],
                            "usage": {"prompt_tokens": 12, "completion_tokens": n * 2, "total_tokens": 12 + n * 2}
                        });
                        Some((Ok(Some(usage_chunk)), (idx, 1)))
                    }
                    1 => Some((Ok(None), (idx, 2))),
                    _ => None,
                }
            }
        })
        .boxed())
    }
}

struct TestEnv {
    app: Router,
    storage: Arc<MemoryStorage>,
    mock: Arc<RunMockBackend>,
    pack3: Arc<Pack3Runtime>,
    registry: Arc<ModelRegistry>,
}

fn make_pack3() -> Arc<Pack3Runtime> {
    let (tx, _rx) = tokio::sync::broadcast::channel(256);
    Arc::new(Pack3Runtime {
        events: tx,
        errors: Mutex::new(std::collections::VecDeque::new()),
        model_contexts: Default::default(),
        vision_models: Default::default(),
        http_model_targets: Vec::new(),
        backend_slots: Vec::new(),
        sidecars: SidecarConfig {
            embeddings_base: String::new(),
            stt_base: String::new(),
            tts_base: String::new(),
            sandbox_base: String::new(),
            search_base: String::new(),
        },
        default_context_window: 131_072,
        internal_session_secret: String::new(),
        telemetry: Arc::new(cowabunga_api::otel::SpanHub::default()),
        router_state: Arc::new(cowabunga_api::routing::RouterState::default()),
        runs: Arc::new(cowabunga_api::run_manager::RunManager::default()),
    })
}

fn build_router_for(state: Arc<AppState>) -> Router {
    router_with_chat_config(
        state,
        ChatGuardConfig {
            rate_limit: 0,
            concurrency_limit: 50,
            stream_concurrency_limit: 50,
            non_stream_timeout: Duration::from_secs(30),
            ..ChatGuardConfig::default()
        },
    )
}

async fn make_env(chunks: usize, delay_ms: u64) -> TestEnv {
    let storage = Arc::new(MemoryStorage::new());
    for (key, id, user) in [
        ("key-user-a", "key-a-id", "user-A"),
        ("key-user-b", "key-b-id", "user-B"),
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
    registry.add(Model {
        name: "test-model".to_string(),
        backend: "openai-compat".to_string(),
    });
    let registry = Arc::new(registry);
    let pack3 = make_pack3();
    let mock = Arc::new(RunMockBackend {
        chunks,
        delay_ms,
        calls: AtomicUsize::new(0),
    });
    let state = AppState::new(storage.clone(), Arc::clone(&registry))
        .with_pack3(Arc::clone(&pack3))
        .with_model_backend("test-model", mock.clone());
    let app = build_router_for(Arc::new(state));
    TestEnv {
        app,
        storage,
        mock,
        pack3,
        registry,
    }
}

async fn req_raw(
    app: &Router,
    key: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> Response {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {key}"));
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let body = match body {
        Some(v) => {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    app.clone().oneshot(b.body(body).unwrap()).await.unwrap()
}

async fn req_json(
    app: &Router,
    key: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let resp = req_raw(app, key, method, uri, body, &[]).await;
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
    (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[derive(Debug)]
struct Frame {
    id: Option<u64>,
    event: Option<String>,
    data: String,
}

fn parse_frames(text: &str) -> Vec<Frame> {
    let norm = text.replace("\r\n", "\n");
    let mut out = Vec::new();
    for block in norm.split("\n\n") {
        if block.trim().is_empty() {
            continue;
        }
        let mut id = None;
        let mut event = None;
        let mut data_lines = Vec::new();
        for line in block.lines() {
            if line.starts_with(':') {
                continue;
            }
            if let Some(v) = line.strip_prefix("id:") {
                id = v.trim().parse::<u64>().ok();
            } else if let Some(v) = line.strip_prefix("event:") {
                event = Some(v.trim().to_string());
            } else if let Some(v) = line.strip_prefix("data:") {
                data_lines.push(v.strip_prefix(' ').unwrap_or(v).to_string());
            }
        }
        if !data_lines.is_empty() {
            out.push(Frame {
                id,
                event,
                data: data_lines.join("\n"),
            });
        }
    }
    out
}

fn expected_text(n: usize) -> String {
    let mut out = String::new();
    for i in 0..n {
        out.push_str(&format!("tok{i} "));
    }
    out
}

fn chunk_text_from_frames(frames: &[Frame]) -> String {
    let mut out = String::new();
    for f in frames {
        if f.event.as_deref() == Some("run_meta")
            || f.event.as_deref() == Some("error")
            || f.data == "[DONE]"
        {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&f.data) {
            if let Some(arr) = v.get("choices").and_then(Value::as_array) {
                for c in arr {
                    if let Some(s) = c
                        .get("delta")
                        .and_then(|d| d.get("content"))
                        .and_then(Value::as_str)
                    {
                        out.push_str(s);
                    }
                }
            }
        }
    }
    out
}

async fn poll_run_until(app: &Router, run_id: &str, target_status: &str, timeout_ms: u64) -> Value {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let (st, body) = req_json(
            app,
            "key-user-a",
            "GET",
            &format!("/api/v1/runs/{run_id}"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "get_run body {body}");
        if body["status"] == json!(target_status) || body["run"]["status"] == json!(target_status) {
            return body;
        }
        assert!(
            Instant::now() < deadline,
            "run {run_id} did not reach {target_status}: {body}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[tokio::test]
async fn run_stream_persists_lists_and_replays_without_double_accounting() {
    let env = make_env(10, 2).await;
    let resp = req_raw(
        &env.app,
        "key-user-a",
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({
            "model": "test-model",
            "messages": [{"role": "user", "content": "count"}],
            "stream": true,
            "runId": "run-resume-0001"
        })),
        &[],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("x-run-id").and_then(|v| v.to_str().ok()),
        Some("run-resume-0001")
    );
    let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(text.contains("id: 1\n"), "missing id: 1 in {text}");
    assert!(
        text.contains("event: run_meta\n"),
        "missing run_meta in {text}"
    );
    assert!(text.contains("data: [DONE]"), "missing DONE in {text}");

    let frames = parse_frames(&text);
    let ids: Vec<u64> = frames.iter().filter_map(|f| f.id).collect();
    assert_eq!(
        ids,
        (1..=ids.len() as u64).collect::<Vec<_>>(),
        "ids contiguous from 1"
    );
    assert_eq!(chunk_text_from_frames(&frames), expected_text(10));

    let row = env
        .storage
        .get_api_run("run-resume-0001", "user-A")
        .await
        .unwrap()
        .expect("db row exists");
    assert_eq!(row.status, "completed");
    assert!(row.completed_at.is_some());
    let db_resp: Value = serde_json::from_str(row.response_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        db_resp["choices"][0]["message"]["content"],
        json!(expected_text(10))
    );

    for _ in 0..40 {
        let usage = env.storage.get_api_usage_today("user-A").await.unwrap();
        if usage
            .iter()
            .any(|r| r.key_id == "key-a-id" && r.requests == 1 && r.completion_tokens == 20)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let usage = env.storage.get_api_usage_today("user-A").await.unwrap();
    let urow = usage.iter().find(|r| r.key_id == "key-a-id").unwrap();
    assert_eq!(urow.requests, 1);
    assert_eq!(urow.completion_tokens, 20);

    let (st_list, list) = req_json(&env.app, "key-user-a", "GET", "/api/v1/runs", None).await;
    assert_eq!(st_list, StatusCode::OK);
    let arr = list["data"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["runId"], json!("run-resume-0001"));
    assert_eq!(arr[0]["status"], json!("completed"));

    let (st_get, got) = req_json(
        &env.app,
        "key-user-a",
        "GET",
        "/api/v1/runs/run-resume-0001",
        None,
    )
    .await;
    assert_eq!(st_get, StatusCode::OK);
    assert_eq!(got["status"], json!("completed"));
    assert_eq!(
        got["run"]["response"]["choices"][0]["message"]["content"],
        json!(expected_text(10))
    );

    // Replay stream twice: upstream not re-run and usage not double-recorded.
    for _ in 0..2 {
        let r = req_raw(
            &env.app,
            "key-user-a",
            "GET",
            "/api/v1/runs/run-resume-0001/stream",
            None,
            &[],
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        let b = to_bytes(r.into_body(), 16 * 1024 * 1024).await.unwrap();
        let f = parse_frames(&String::from_utf8_lossy(&b));
        assert_eq!(chunk_text_from_frames(&f), expected_text(10));
    }
    assert_eq!(
        env.mock.calls.load(Ordering::SeqCst),
        1,
        "upstream called once only"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let usage_after = env.storage.get_api_usage_today("user-A").await.unwrap();
    assert_eq!(
        usage_after
            .iter()
            .find(|r| r.key_id == "key-a-id")
            .unwrap()
            .requests,
        1
    );
}

#[tokio::test]
async fn run_disconnect_continues_and_resume_after_and_last_event_id_work() {
    let env = make_env(30, 15).await;
    let full = expected_text(30);

    // Start run 1 and disconnect after a few SSE blocks.
    let resp = req_raw(
        &env.app,
        "key-user-a",
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({
            "model": "test-model", "messages": [{"role": "user", "content": "slow"}], "stream": true, "runId": "run-disconnect-01"
        })),
        &[],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body_stream = resp.into_body().into_data_stream();
    let mut buf = String::new();
    while buf.matches("\n\n").count() < 6 {
        let next = tokio::time::timeout(Duration::from_secs(2), body_stream.next()).await;
        match next {
            Ok(Some(Ok(bytes))) => buf.push_str(std::str::from_utf8(&bytes).unwrap()),
            _ => panic!("stream ended early before disconnect test window: {buf}"),
        }
    }
    drop(body_stream);

    // Producer continues server-side to completion even after client drop.
    let completed_detail = poll_run_until(&env.app, "run-disconnect-01", "completed", 5000).await;
    assert_eq!(
        completed_detail["response"]["choices"][0]["message"]["content"],
        json!(full)
    );
    assert_eq!(env.pack3.runs.active_count(), 0);

    // Run 2: drop initial attachment, resume with ?after=2 while running.
    let resp2 = req_raw(
        &env.app,
        "key-user-a",
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({
            "model": "test-model", "messages": [{"role": "user", "content": "slow"}], "stream": true, "runId": "run-disconnect-02"
        })),
        &[],
    )
    .await;
    assert_eq!(resp2.status(), StatusCode::OK);
    drop(resp2);

    let res = req_raw(
        &env.app,
        "key-user-a",
        "GET",
        "/api/v1/runs/run-disconnect-02/stream?after=2",
        None,
        &[],
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let rb = to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let rframes = parse_frames(&String::from_utf8_lossy(&rb));
    let rids: Vec<u64> = rframes.iter().filter_map(|f| f.id).collect();
    assert!(
        !rids.is_empty() && rids.iter().all(|id| *id > 2),
        "only seq > 2: {rids:?}"
    );
    assert_eq!(
        rids,
        ((rids[0])..(rids[0] + rids.len() as u64)).collect::<Vec<_>>(),
        "contiguous resume ids"
    );
    assert_eq!(rframes.last().map(|f| f.data.as_str()), Some("[DONE]"));
    assert_eq!(
        chunk_text_from_frames(&rframes),
        expected_text(30).replacen("tok0 ", "", 1)
    );

    // Last-Event-ID header replay on finished run 1.
    let res_h = req_raw(
        &env.app,
        "key-user-a",
        "GET",
        "/api/v1/runs/run-disconnect-01/stream",
        None,
        &[("Last-Event-ID", "5")],
    )
    .await;
    assert_eq!(res_h.status(), StatusCode::OK);
    let hb = to_bytes(res_h.into_body(), 16 * 1024 * 1024).await.unwrap();
    let hframes = parse_frames(&String::from_utf8_lossy(&hb));
    assert!(hframes.iter().filter_map(|f| f.id).all(|id| id > 5));
    assert_eq!(hframes.last().map(|f| f.data.as_str()), Some("[DONE]"));

    assert_eq!(
        env.mock.calls.load(Ordering::SeqCst),
        2,
        "two producers only despite reconnects"
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    let usage = env.storage.get_api_usage_today("user-A").await.unwrap();
    assert_eq!(
        usage
            .iter()
            .find(|r| r.key_id == "key-a-id")
            .unwrap()
            .requests,
        2,
        "usage recorded once per upstream run"
    );
}

#[tokio::test]
async fn background_run_returns_202_fast_persists_and_emits_completed_event() {
    let env = make_env(40, 20).await;
    let mut events_rx = env.pack3.events.subscribe();

    let start = Instant::now();
    let (st, body) = req_json(
        &env.app,
        "key-user-a",
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({
            "model": "test-model", "messages": [{"role": "user", "content": "background please"}], "background": true
        })),
    )
    .await;
    let elapsed = start.elapsed();
    assert_eq!(st, StatusCode::ACCEPTED, "body: {body}");
    assert!(
        elapsed < Duration::from_millis(300),
        "background submit took {elapsed:?}"
    );
    assert_eq!(body["status"], json!("running"));
    let run_id = body["runId"].as_str().unwrap().to_string();
    assert!(run_id.len() >= 6 && run_id.len() <= 80);

    assert_eq!(env.pack3.runs.active_count(), 1);

    let mut saw_completed_event = false;
    let mut completed_detail = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(100), events_rx.recv()).await {
            Ok(Ok(ev)) => {
                if ev.get("type").and_then(Value::as_str) == Some("run_completed")
                    && ev.get("userId").and_then(Value::as_str) == Some("user-A")
                    && ev
                        .get("data")
                        .and_then(|d| d.get("runId"))
                        .and_then(Value::as_str)
                        == Some(run_id.as_str())
                {
                    assert_eq!(ev["data"]["status"], json!("completed"));
                    saw_completed_event = true;
                }
            }
            Ok(Err(_)) => break,
            Err(_) => {}
        }
        let (_, detail) = req_json(
            &env.app,
            "key-user-a",
            "GET",
            &format!("/api/v1/runs/{run_id}"),
            None,
        )
        .await;
        if detail["status"] == json!("completed") {
            completed_detail = Some(detail);
            if saw_completed_event {
                break;
            }
        }
    }

    let detail = completed_detail.expect("background run completed within 10s");
    assert!(
        saw_completed_event,
        "run_completed event emitted for {run_id}"
    );
    assert_eq!(
        detail["response"]["choices"][0]["message"]["content"],
        json!(expected_text(40))
    );
    let row = env
        .storage
        .get_api_run(&run_id, "user-A")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "completed");
    assert_eq!(env.pack3.runs.active_count(), 0);
}

#[tokio::test]
async fn unary_run_id_and_concurrent_double_submit_are_idempotent() {
    let env = make_env(10, 10).await;
    let payload = json!({
        "model": "test-model", "messages": [{"role": "user", "content": "unary run"}], "stream": false, "runId": "run-unary-idem-1"
    });
    let (st1, b1) = req_json(
        &env.app,
        "key-user-a",
        "POST",
        "/openai/v1/chat/completions",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(st1, StatusCode::OK, "body: {b1}");
    assert_eq!(b1["object"], json!("chat.completion"));
    assert_eq!(
        b1["choices"][0]["message"]["content"],
        json!(expected_text(10))
    );

    let (st2, b2) = req_json(
        &env.app,
        "key-user-a",
        "POST",
        "/openai/v1/chat/completions",
        Some(payload),
    )
    .await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(b1, b2, "repeat runId returns cached result");
    assert_eq!(env.mock.calls.load(Ordering::SeqCst), 1);

    let payload2 = json!({
        "model": "test-model", "messages": [{"role": "user", "content": "concurrent"}], "stream": false, "runId": "run-unary-conc-1"
    });
    let (r_a, r_b) = tokio::join!(
        req_json(
            &env.app,
            "key-user-a",
            "POST",
            "/openai/v1/chat/completions",
            Some(payload2.clone())
        ),
        req_json(
            &env.app,
            "key-user-a",
            "POST",
            "/openai/v1/chat/completions",
            Some(payload2)
        ),
    );
    assert_eq!(r_a.0, StatusCode::OK);
    assert_eq!(r_b.0, StatusCode::OK);
    assert_eq!(r_a.1, r_b.1);
    assert_eq!(
        r_a.1["choices"][0]["message"]["content"],
        json!(expected_text(10))
    );
    assert_eq!(
        env.mock.calls.load(Ordering::SeqCst),
        2,
        "concurrent double submit makes only one upstream call"
    );

    tokio::time::sleep(Duration::from_millis(60)).await;
    let usage = env.storage.get_api_usage_today("user-A").await.unwrap();
    assert_eq!(
        usage
            .iter()
            .find(|r| r.key_id == "key-a-id")
            .unwrap()
            .requests,
        2
    );
}

#[tokio::test]
async fn cancel_background_run_stops_producer_persists_and_replay_ends() {
    let env = make_env(100, 20).await;
    let (st, body) = req_json(
        &env.app,
        "key-user-a",
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({"model": "test-model", "messages": [{"role": "user", "content": "long"}], "background": true})),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let run_id = body["runId"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(120)).await;

    let (cst, cbody) = req_json(
        &env.app,
        "key-user-a",
        "POST",
        &format!("/api/v1/runs/{run_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(cst, StatusCode::OK);
    assert_eq!(cbody["status"], json!("cancelled"), "cancel body {cbody}");

    let row = env
        .storage
        .get_api_run(&run_id, "user-A")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "cancelled");
    let partial: Value = serde_json::from_str(row.response_json.as_deref().unwrap()).unwrap();
    let partial_text = partial["choices"][0]["message"]["content"]
        .as_str()
        .unwrap();
    assert!(!partial_text.is_empty());
    assert!(partial_text.chars().count() < expected_text(100).chars().count());

    let st_stream = tokio::time::timeout(
        Duration::from_secs(3),
        req_raw(
            &env.app,
            "key-user-a",
            "GET",
            &format!("/api/v1/runs/{run_id}/stream"),
            None,
            &[],
        ),
    )
    .await
    .expect("stream response headers prompt");
    let sresp = st_stream;
    assert_eq!(sresp.status(), StatusCode::OK);
    let body_bytes = tokio::time::timeout(
        Duration::from_secs(3),
        to_bytes(sresp.into_body(), 16 * 1024 * 1024),
    )
    .await
    .expect("replay terminates promptly")
    .unwrap();
    let text = String::from_utf8_lossy(&body_bytes);
    assert!(
        text.contains("data: [DONE]"),
        "replay ends with DONE: {text}"
    );
    assert_eq!(env.pack3.runs.active_count(), 0);

    let (cst2, cbody2) = req_json(
        &env.app,
        "key-user-a",
        "POST",
        &format!("/api/v1/runs/{run_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(cst2, StatusCode::OK);
    assert_eq!(cbody2["cancelled"], json!(false));
}

#[tokio::test]
async fn bola_isolation_validation_and_db_fallback_after_restart() {
    let env = make_env(6, 2).await;
    let (st, body) = req_json(
        &env.app,
        "key-user-a",
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({
            "model": "test-model", "messages": [{"role": "user", "content": "mine"}], "background": true, "runId": "run-bola-owned-1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let run_id = body["runId"].as_str().unwrap();
    poll_run_until(&env.app, run_id, "completed", 5000).await;

    for (method, path, b) in [
        ("GET", format!("/api/v1/runs/{run_id}"), None),
        ("GET", format!("/api/v1/runs/{run_id}/stream"), None),
        ("POST", format!("/api/v1/runs/{run_id}/cancel"), None),
    ] {
        let resp = req_raw(&env.app, "key-user-b", method, &path, b, &[]).await;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "user B {method} {path} must 404"
        );
    }
    let (_, list_b) = req_json(&env.app, "key-user-b", "GET", "/api/v1/runs", None).await;
    assert_eq!(list_b["data"].as_array().map(Vec::len), Some(0));

    let (st_owner, owner_after) = req_json(
        &env.app,
        "key-user-a",
        "GET",
        &format!("/api/v1/runs/{run_id}"),
        None,
    )
    .await;
    assert_eq!(st_owner, StatusCode::OK);
    assert_eq!(
        owner_after["status"],
        json!("completed"),
        "B cancel did not affect A run"
    );

    let (bad_st, _) = req_json(
        &env.app,
        "key-user-a",
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({"model": "test-model", "messages": [{"role": "user", "content": "x"}], "runId": "bad id!!"})),
    )
    .await;
    assert_eq!(bad_st, StatusCode::BAD_REQUEST);

    let (bad_bg, _) = req_json(
        &env.app,
        "key-user-a",
        "POST",
        "/openai/v1/chat/completions",
        Some(json!({"model": "test-model", "messages": [{"role": "user", "content": "x"}], "background": "yes"})),
    )
    .await;
    assert_eq!(bad_bg, StatusCode::BAD_REQUEST);

    // Fresh AppState and fresh RunManager over same storage simulates restart -> DB fallback.
    let storage_dyn: Arc<dyn Storage> = env.storage.clone();
    let fresh_state =
        AppState::new(storage_dyn, Arc::clone(&env.registry)).with_pack3(make_pack3());
    let fresh_app = build_router_for(Arc::new(fresh_state));

    let (fst, fbody) = req_json(
        &fresh_app,
        "key-user-a",
        "GET",
        &format!("/api/v1/runs/{run_id}"),
        None,
    )
    .await;
    assert_eq!(fst, StatusCode::OK);
    assert_eq!(fbody["status"], json!("completed"));
    assert_eq!(
        fbody["response"]["choices"][0]["message"]["content"],
        json!(expected_text(6))
    );

    let fstream = req_raw(
        &fresh_app,
        "key-user-a",
        "GET",
        &format!("/api/v1/runs/{run_id}/stream"),
        None,
        &[],
    )
    .await;
    assert_eq!(fstream.status(), StatusCode::OK);
    let fb = to_bytes(fstream.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let ftext = String::from_utf8_lossy(&fb);
    assert!(ftext.contains("data: [DONE]"));
    assert_eq!(
        chunk_text_from_frames(&parse_frames(&ftext)),
        expected_text(6)
    );

    // Unauthenticated access to runs endpoints rejected by auth middleware.
    let unauth = fresh_app
        .clone()
        .oneshot(Request::get("/api/v1/runs").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
}
