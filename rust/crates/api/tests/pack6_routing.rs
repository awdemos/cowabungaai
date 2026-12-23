//! Pack 6 routing, queues, circuit breaker, prefix affinity, and fallback tests.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use cowabunga_api::auth::AuthUser;
use cowabunga_api::backend::{Backend, OpenAiChunkStream, OpenAiCompatBackend};
use cowabunga_api::error::{ApiError, upstream_http_error};
use cowabunga_api::pack3_runtime::{HttpModelTarget, Pack3Runtime, SidecarConfig};
use cowabunga_api::router::{ChatGuardConfig, router_with_chat_config};
use cowabunga_api::routing::{
    InFlightGuard, RouterState, parse_fallback_chains, parse_model_concurrency_limits,
    parse_model_replicas, prefix_hashes_for_parts, prompt_prefix_hashes,
};
use cowabunga_api::state::AppState;
use cowabunga_api::types::chat::{ChatCompletionRequest, ChatMessage};
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_db::{MemoryStorage, Storage};
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;
use cowabunga_sdk::generated::chat::ChatCompletionResponse as GrpcChatResponse;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tower::ServiceExt;

#[test]
fn pure_config_parsers_rules() {
    let raw_fb =
        "modelA = modelB, modelC, modelB, modelA; modelB=modelD; bad entry; empty=; spaces model=x";
    let fb = parse_fallback_chains(raw_fb);
    assert_eq!(
        fb.get("modelA").cloned(),
        Some(vec!["modelB".to_string(), "modelC".to_string()])
    );
    assert_eq!(fb.get("modelB").cloned(), Some(vec!["modelD".to_string()]));
    assert!(!fb.contains_key("empty"));

    let many = (0..15)
        .map(|i| format!("m{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let capped = parse_fallback_chains(&format!("src={many}"));
    assert_eq!(capped.get("src").map(Vec::len), Some(8));

    let limits =
        parse_model_concurrency_limits("modelA=4; modelB=16; zero=0; big=2000; nan=abc; ws = 64");
    assert_eq!(limits.get("modelA"), Some(&4));
    assert_eq!(limits.get("modelB"), Some(&16));
    assert!(!limits.contains_key("zero"));
    assert!(!limits.contains_key("big"));
    assert!(!limits.contains_key("nan"));
    assert_eq!(limits.get("ws"), Some(&64));

    let reps = parse_model_replicas(
        "multi = http://h1:8000/v1/ | http://h2:8000/v1 | http://h1:8000/v1 ; m2=https://only/v1; bad=ftp://x",
    );
    assert_eq!(
        reps.get("multi").cloned(),
        Some(vec![
            "http://h1:8000/v1".to_string(),
            "http://h2:8000/v1".to_string()
        ])
    );
    assert_eq!(
        reps.get("m2").cloned(),
        Some(vec!["https://only/v1".to_string()])
    );
    assert!(!reps.contains_key("bad"));
}

fn msg(role: &str, content: &str) -> ChatMessage {
    serde_json::from_value(json!({"role": role, "content": content})).unwrap()
}

#[test]
fn prefix_hash_rules_and_shared_prefix() {
    let short = vec![msg("user", "hi")];
    assert!(
        prompt_prefix_hashes("m", &short).is_empty(),
        "short prompts produce no hashes"
    );

    let sys = "You are a precise assistant that answers coding questions with detailed reasoning. "
        .repeat(3);
    let user1 =
        "Explain how prefix caching and KV cache block reuse work in vLLM serving engines? "
            .repeat(3);
    let r1 = vec![msg("system", &sys), msg("user", &user1)];
    let h1 = prompt_prefix_hashes("multi-model", &r1);
    assert!(!h1.is_empty());
    assert_eq!(
        h1,
        prompt_prefix_hashes("multi-model", &r1),
        "stable hashes"
    );

    let mut r2 = r1.clone();
    r2.push(msg(
        "assistant",
        "Prefix caching reuses KV blocks across requests with matching prefixes.",
    ));
    r2.push(msg(
        "user",
        "Now explain cache eviction under memory pressure in detail.",
    ));
    let h2 = prompt_prefix_hashes("multi-model", &r2);
    assert!(
        h1.iter().any(|h| h2.contains(h)),
        "follow-up shares prefix hashes"
    );

    let r3 = vec![msg(
        "system",
        "Completely unrelated system instructions for another tenant with different policy rules.",
    )];
    let h3 = prompt_prefix_hashes("multi-model", &r3);
    assert!(h1.iter().all(|h| !h3.contains(h)));

    let parts = vec![sys.clone(), user1.clone()];
    assert!(!prefix_hashes_for_parts("multi-model", &parts).is_empty());

    // Pure pick_replica preference behavior on RouterState.
    let rs = RouterState::new();
    rs.configure_circuit_breaker(2, 10_000);
    let replicas = vec![
        "http://r1:8000/v1".to_string(),
        "http://r2:8000/v1".to_string(),
    ];
    let none_pick = rs.pick_replica("multi-model", &replicas, &[]).unwrap();
    assert_eq!(none_pick.0, "http://r1:8000/v1");
    assert_eq!(none_pick.1, "least_inflight");

    // Simulate r1 having an in-flight request so least_inflight favors r2 on tie.
    let _guard = InFlightGuard::new(&rs, "multi-model", "http://r1:8000/v1");
    let tie_pick = rs.pick_replica("multi-model", &replicas, &[]).unwrap();
    assert_eq!(tie_pick.0, "http://r2:8000/v1");

    rs.record_prefix_hashes("multi-model", &h1, "http://r1:8000/v1");
    let affinity = rs.pick_replica("multi-model", &replicas, &h2).unwrap();
    assert_eq!(
        affinity.0, "http://r1:8000/v1",
        "prefix affinity beats lower in-flight"
    );
    assert_eq!(affinity.1, "prefix_affinity");

    // Circuit-open backend is skipped when alternatives exist even with prefix match.
    rs.circuit_failure("http://r1:8000/v1", true);
    rs.circuit_failure("http://r1:8000/v1", true);
    let open_skip = rs.pick_replica("multi-model", &replicas, &h2).unwrap();
    assert_eq!(
        open_skip.0, "http://r2:8000/v1",
        "circuit-open backend skipped"
    );
}

#[tokio::test]
async fn circuit_breaker_state_machine_and_queue_unit() {
    let rs = RouterState::new();
    rs.configure_circuit_breaker(2, 400);
    assert!(rs.circuit_acquire("backend-x"));
    rs.circuit_failure("backend-x", true);
    assert!(rs.circuit_acquire("backend-x"));
    rs.circuit_failure("backend-x", true);
    assert!(!rs.circuit_acquire("backend-x"), "opens after 2 failures");
    assert!(!rs.circuit_available("backend-x"));

    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(
        rs.circuit_acquire("backend-x"),
        "half-open single probe allowed"
    );
    assert!(
        !rs.circuit_acquire("backend-x"),
        "second concurrent probe rejected"
    );
    rs.circuit_failure("backend-x", true);
    assert!(
        !rs.circuit_acquire("backend-x"),
        "failed probe reopens circuit"
    );

    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(rs.circuit_acquire("backend-x"));
    rs.circuit_success("backend-x");
    assert!(rs.circuit_acquire("backend-x"));
    assert!(rs.circuit_acquire("backend-x"), "closed circuit allows all");

    rs.circuit_failure("non-retry", false);
    assert!(
        rs.circuit_acquire("non-retry"),
        "non-retryable 4xx does not trip breaker"
    );

    rs.configure_model_queue("qm", 1, 100);
    let g1 = rs.acquire_queue("qm", None).await.expect("first permit");
    assert!(g1.queue_ms() >= 0.0);
    let start = Instant::now();
    assert!(
        rs.acquire_queue("qm", None).await.is_err(),
        "queue timeout fires"
    );
    assert!(start.elapsed() >= Duration::from_millis(90));

    let snap = rs.snapshot_json();
    assert!(snap.get("totalPrefixEntries").is_some());
    let m = &snap["models"]["qm"];
    for key in [
        "queueActive",
        "queueWaiting",
        "limit",
        "queueTimeoutMs",
        "inFlight",
        "circuitState",
        "consecutiveFailures",
        "openUntilMs",
        "prefixCacheEntries",
    ] {
        assert!(m.get(key).is_some(), "missing snapshot key {key}: {m}");
    }
    assert_eq!(m["queueActive"], json!(1));
    assert_eq!(m["limit"], json!(1));
    drop(g1);
    assert!(
        rs.acquire_queue("qm", Some(50)).await.is_ok(),
        "permit released on drop"
    );
}

struct ReplicaServer {
    base_v1: String,
    state: Arc<ReplicaState>,
}

struct ReplicaState {
    calls: AtomicUsize,
    fail_status: AtomicU16,
    delay_ms: AtomicU64,
    bodies: Mutex<Vec<Value>>,
}

async fn replica_chat(State(st): State<Arc<ReplicaState>>, body: axum::Json<Value>) -> Response {
    st.calls.fetch_add(1, Ordering::SeqCst);
    st.bodies.lock().unwrap().push(body.0.clone());
    let delay = st.delay_ms.load(Ordering::SeqCst);
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    let fail = st.fail_status.load(Ordering::SeqCst);
    if fail != 0 {
        return (
            StatusCode::from_u16(fail).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
            axum::Json(json!({"error": {"message": format!("injected failure {fail}"), "type": "server_error"}})),
        )
            .into_response();
    }

    if body.0.get("stream").and_then(Value::as_bool) == Some(true) {
        let sse = concat!(
            "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"multi-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"rA-\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"multi-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"rB\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(sse))
            .unwrap();
    }

    (
        StatusCode::OK,
        axum::Json(json!({
            "id": "chatcmpl-rep",
            "object": "chat.completion",
            "created": 1,
            "model": "multi-model",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok replica"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
        })),
    )
        .into_response()
}

async fn spawn_replica() -> ReplicaServer {
    let state = Arc::new(ReplicaState {
        calls: AtomicUsize::new(0),
        fail_status: AtomicU16::new(0),
        delay_ms: AtomicU64::new(0),
        bodies: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route("/v1/chat/completions", post(replica_chat))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    ReplicaServer {
        base_v1: format!("http://{addr}/v1"),
        state,
    }
}

async fn make_storage() -> Arc<MemoryStorage> {
    let storage = Arc::new(MemoryStorage::new());
    storage
        .add_api_key(
            "route-key".to_string(),
            ApiKeyRecord {
                id: "route-key-id".to_string(),
                user_id: "user-route".to_string(),
                name: "route".to_string(),
                scopes: Vec::new(),
                allowed_models: Vec::new(),
                allowed_cidrs: Vec::new(),
                workspace_id: None,
            },
        )
        .await;
    storage
}

fn make_pack3_with_targets(targets: Vec<HttpModelTarget>) -> Arc<Pack3Runtime> {
    let (tx, _rx) = tokio::sync::broadcast::channel(256);
    Arc::new(Pack3Runtime {
        events: tx,
        errors: Mutex::new(std::collections::VecDeque::new()),
        model_contexts: HashMap::new(),
        vision_models: Default::default(),
        http_model_targets: targets,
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
        router_state: Arc::new(RouterState::default()),
        runs: Arc::new(cowabunga_api::run_manager::RunManager::default()),
    })
}

async fn post_chat_raw(app: &Router, body: Value) -> Response {
    app.clone()
        .oneshot(
            Request::post("/openai/v1/chat/completions")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer route-key")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn http_multi_replica_prefix_affinity_pins_followup_to_same_replica() {
    let r1 = spawn_replica().await;
    let r2 = spawn_replica().await;
    let storage = make_storage().await;
    let mut reg = ModelRegistry::new();
    reg.add(Model {
        name: "multi-model".to_string(),
        backend: "openai-compat".to_string(),
    });
    let target = HttpModelTarget {
        public_name: "multi-model".to_string(),
        base_url: format!("{}|{}", r1.base_v1, r2.base_v1),
        upstream_model: "upstream-multi".to_string(),
    };
    let pack3 = make_pack3_with_targets(vec![target]);
    let rs = Arc::clone(&pack3.router_state);
    let state = AppState::new(storage as Arc<dyn Storage>, Arc::new(reg)).with_pack3(pack3);
    let app = router_with_chat_config(
        Arc::new(state),
        ChatGuardConfig {
            rate_limit: 0,
            ..ChatGuardConfig::default()
        },
    );

    let sys = "System instructions: you are an inference cache benchmark assistant for multi-replica tests. ".repeat(3);
    let u1 =
        "First question about KV cache page tables and prefix hashing across inference workers? "
            .repeat(3);
    let (st1, r1_resp) =
        {
            let resp = post_chat_raw(&app, json!({
            "model": "multi-model", "stream": false,
            "messages": [{"role": "system", "content": sys}, {"role": "user", "content": u1}]
        })).await;
            let st = resp.status();
            let b = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
            (st, serde_json::from_slice::<Value>(&b).unwrap())
        };
    assert_eq!(st1, StatusCode::OK, "body: {r1_resp}");
    let c1 = r1.state.calls.load(Ordering::SeqCst);
    let c2 = r2.state.calls.load(Ordering::SeqCst);
    assert_eq!(c1 + c2, 1);
    let first_model = {
        let bodies = if c1 == 1 {
            r1.state.bodies.lock().unwrap()
        } else {
            r2.state.bodies.lock().unwrap()
        };
        bodies[0]["model"].clone()
    };
    assert_eq!(
        first_model,
        json!("upstream-multi"),
        "upstream model id used"
    );

    let (st2, _) = {
        let resp = post_chat_raw(&app, json!({
            "model": "multi-model", "stream": false,
            "messages": [
                {"role": "system", "content": sys},
                {"role": "user", "content": u1},
                {"role": "assistant", "content": "KV blocks are hashed and indexed per prefix page so matching requests can reuse cached KV."},
                {"role": "user", "content": "Follow-up question: how does eviction choose which cached blocks to free first under load?"}
            ]
        })).await;
        let st = resp.status();
        let b = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
        (st, serde_json::from_slice::<Value>(&b).unwrap())
    };
    assert_eq!(st2, StatusCode::OK);
    let n1 = r1.state.calls.load(Ordering::SeqCst);
    let n2 = r2.state.calls.load(Ordering::SeqCst);
    let expected_counts = if c1 == 1 { (2, 0) } else { (0, 2) };
    assert_eq!(
        (n1, n2),
        expected_counts,
        "second request pinned to first-serving replica via prefix affinity"
    );

    let snap = rs.snapshot_json();
    assert!(snap["totalPrefixEntries"].as_u64().unwrap_or(0) > 0);
    assert!(
        snap["models"]["multi-model"]["prefixCacheEntries"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
}

#[tokio::test]
async fn per_model_queue_backpressure_returns_429_retry_after_and_releases_permits() {
    let server = spawn_replica().await;
    server.state.delay_ms.store(400, Ordering::SeqCst);
    let storage = make_storage().await;
    let mut reg = ModelRegistry::new();
    reg.add(Model {
        name: "q-model".to_string(),
        backend: "openai-compat".to_string(),
    });
    let pack3 = make_pack3_with_targets(Vec::new());
    let rs = Arc::clone(&pack3.router_state);
    rs.configure_model_queue("q-model", 1, 150);
    let mock = Arc::new(OpenAiCompatBackend::new(
        server.base_v1.clone(),
        "q-model".to_string(),
        None,
    ));
    let state = AppState::new(storage, Arc::new(reg))
        .with_pack3(pack3)
        .with_model_backend("q-model", mock);
    let app = router_with_chat_config(
        Arc::new(state),
        ChatGuardConfig {
            rate_limit: 0,
            concurrency_limit: 50,
            ..ChatGuardConfig::default()
        },
    );

    let body_a = json!({"model": "q-model", "stream": false, "messages": [{"role": "user", "content": "a"}]});
    let app_a = app.clone();
    let task_a = tokio::spawn(async move {
        let r = post_chat_raw(&app_a, body_a).await;
        r.status()
    });

    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        rs.snapshot_json()["models"]["q-model"]["queueActive"],
        json!(1)
    );

    let app_b = app.clone();
    let task_b = tokio::spawn(async move {
        let r = post_chat_raw(&app_b, json!({"model": "q-model", "stream": false, "messages": [{"role": "user", "content": "b"}]})).await;
        let retry_after = r
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let st = r.status();
        let bytes = to_bytes(r.into_body(), 4 * 1024 * 1024).await.unwrap();
        let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (st, retry_after, val)
    });

    tokio::time::sleep(Duration::from_millis(80)).await;
    let snap_mid = rs.snapshot_json();
    assert_eq!(
        snap_mid["models"]["q-model"]["queueWaiting"],
        json!(1),
        "B waiting in queue: {snap_mid}"
    );

    let (b_status, retry_after, b_body) = task_b.await.unwrap();
    assert_eq!(b_status, StatusCode::TOO_MANY_REQUESTS, "body: {b_body}");
    assert_eq!(b_body["error"]["code"], json!("model_queue_timeout"));
    assert_eq!(retry_after.as_deref(), Some("2"));

    assert_eq!(task_a.await.unwrap(), StatusCode::OK);

    let r_c = post_chat_raw(&app, json!({"model": "q-model", "stream": false, "messages": [{"role": "user", "content": "c"}]})).await;
    assert_eq!(
        r_c.status(),
        StatusCode::OK,
        "permit released after A completes and B timed out"
    );
    assert_eq!(
        rs.snapshot_json()["models"]["q-model"]["queueActive"],
        json!(0)
    );
}

struct FallbackMockBackend {
    fail_status: Option<StatusCode>,
    stream_fail: bool,
    content: String,
    calls: AtomicUsize,
    stream_calls: AtomicUsize,
}

#[async_trait]
impl Backend for FallbackMockBackend {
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(st) = self.fail_status {
            return Err(upstream_http_error(
                st,
                &format!(
                    "{{\"error\":{{\"message\":\"mock fail {}\",\"type\":\"invalid_request_error\"}}}}",
                    st.as_u16()
                ),
            ));
        }
        Ok(json!({
            "id": "chatcmpl-fb",
            "object": "chat.completion",
            "created": 1,
            "model": request.model,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": self.content}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 8, "completion_tokens": 4, "total_tokens": 12}
        }))
    }

    async fn complete_stream_openai(
        &self,
        _auth: &AuthUser,
        _request: ChatCompletionRequest,
    ) -> Result<OpenAiChunkStream, ApiError> {
        self.stream_calls.fetch_add(1, Ordering::SeqCst);
        if self.stream_fail {
            return Err(upstream_http_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "stream down",
            ));
        }
        let c = self.content.clone();
        Ok(futures::stream::iter(vec![
            Ok(Some(json!({"id": "c", "object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {"content": c}, "finish_reason": "stop"}]}))),
            Ok(None),
        ])
        .boxed())
    }
}

#[tokio::test]
async fn server_side_fallback_chain_retries_5xx_and_skips_4xx() {
    let run_case = |fail_status: Option<StatusCode>| async move {
        let storage = make_storage().await;
        let mut reg = ModelRegistry::new();
        for name in ["primary-model", "backup-model"] {
            reg.add(Model {
                name: name.to_string(),
                backend: "openai-compat".to_string(),
            });
        }
        let primary = Arc::new(FallbackMockBackend {
            fail_status,
            stream_fail: fail_status.is_some(),
            content: "FROM_PRIMARY".to_string(),
            calls: AtomicUsize::new(0),
            stream_calls: AtomicUsize::new(0),
        });
        let backup = Arc::new(FallbackMockBackend {
            fail_status: None,
            stream_fail: false,
            content: "FROM_BACKUP".to_string(),
            calls: AtomicUsize::new(0),
            stream_calls: AtomicUsize::new(0),
        });
        let pack3 = make_pack3_with_targets(Vec::new());
        pack3
            .router_state
            .set_fallback_chain_for_test("primary-model", vec!["backup-model".to_string()]);
        let state = AppState::new(storage.clone(), Arc::new(reg))
            .with_pack3(pack3)
            .with_model_backend("primary-model", primary.clone())
            .with_model_backend("backup-model", backup.clone());
        let app = router_with_chat_config(
            Arc::new(state),
            ChatGuardConfig {
                rate_limit: 0,
                ..ChatGuardConfig::default()
            },
        );
        (app, primary, backup, storage)
    };

    // 503 retryable -> fallback succeeds.
    let (app, primary, backup, storage) = run_case(Some(StatusCode::SERVICE_UNAVAILABLE)).await;
    let resp = post_chat_raw(
        &app,
        json!({"model": "primary-model", "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let b = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], json!("FROM_BACKUP"));
    assert_eq!(primary.calls.load(Ordering::SeqCst), 1);
    assert_eq!(backup.calls.load(Ordering::SeqCst), 1);
    let usage = storage.get_api_usage_today("user-route").await.unwrap();
    assert_eq!(
        usage
            .iter()
            .find(|r| r.key_id == "route-key-id")
            .map(|r| r.requests),
        Some(1),
        "only successful upstream call counted in request usage"
    );

    // Stream 503 retryable -> stream fallback succeeds.
    let (app_s, primary_s, backup_s, _) = run_case(Some(StatusCode::SERVICE_UNAVAILABLE)).await;
    let sresp = post_chat_raw(&app_s, json!({"model": "primary-model", "stream": true, "messages": [{"role": "user", "content": "hi"}]})).await;
    assert_eq!(sresp.status(), StatusCode::OK);
    let sb = to_bytes(sresp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let stext = String::from_utf8_lossy(&sb);
    assert!(
        stext.contains("FROM_BACKUP") && stext.contains("data: [DONE]"),
        "{stext}"
    );
    assert_eq!(primary_s.stream_calls.load(Ordering::SeqCst), 1);
    assert_eq!(backup_s.stream_calls.load(Ordering::SeqCst), 1);

    // 400 non-retryable -> no fallback attempted, 400 returned and one push_error.
    let (app4, primary4, backup4, _) = run_case(Some(StatusCode::BAD_REQUEST)).await;
    let r4 = post_chat_raw(
        &app4,
        json!({"model": "primary-model", "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(r4.status(), StatusCode::BAD_REQUEST);
    assert_eq!(primary4.calls.load(Ordering::SeqCst), 1);
    assert_eq!(backup4.calls.load(Ordering::SeqCst), 0);
}
