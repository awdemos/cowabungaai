//! Pack 6 Lane 3 integration tests for SpanHub, cost model, OTLP export, and admin routes.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State as AxumState;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::post;
use cowabunga_api::otel::{
    RequestTelemetry, SpanHub, build_otlp_payload, cost_for_prices, estimate_cost_usd, now_unix_ms,
    otlp_span_json, parse_price_table,
};
use cowabunga_api::router::{ChatGuardConfig, router_with_chat_config};
use cowabunga_api::state::AppState;
use cowabunga_db::storage::Storage;
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage};
use cowabunga_models::ModelRegistry;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN_KEY: &str = "admin-test-secret-key";
const USER_KEY: &str = "user-test-secret-key";
const TRACE_1: &str = "11111111111111111111111111111111";
const TRACE_2: &str = "22222222222222222222222222222222";
const TRACE_3: &str = "33333333333333333333333333333333";
const TRACE_4: &str = "44444444444444444444444444444444";
const SPAN_1: &str = "1111111111111111";
const SPAN_2: &str = "2222222222222222";
const SPAN_3: &str = "3333333333333333";
const SPAN_4: &str = "4444444444444444";

fn hex_hash(raw: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(raw.as_bytes()))
}

async fn seed_key(store: &dyn Storage, raw: &str, user_id: &str, admin: bool) {
    store.ensure_user(user_id, None, admin).await.unwrap();
    let hash = hex_hash(raw);
    let id = format!("key-{}", &hash[..16]);
    store
        .insert_api_key(user_id, &id, &hash, "test-key")
        .await
        .unwrap();
}

fn registry() -> Arc<ModelRegistry> {
    Arc::new(ModelRegistry::new())
}

async fn make_app_with_storage(storage: Arc<dyn Storage>) -> (Router, Arc<AppState>) {
    seed_key(storage.as_ref(), ADMIN_KEY, "admin-user", true).await;
    seed_key(storage.as_ref(), USER_KEY, "plain-user", false).await;
    let state = Arc::new(AppState::new(storage, registry()));
    let app = router_with_chat_config(state.clone(), ChatGuardConfig::default());
    (app, state)
}

async fn make_app() -> (Router, Arc<AppState>) {
    make_app_with_storage(Arc::new(MemoryStorage::new())).await
}

async fn get_json(app: &Router, uri: &str, bearer: Option<&str>) -> (StatusCode, Value) {
    let mut b = Request::builder().method("GET").uri(uri);
    if let Some(k) = bearer {
        b = b.header(header::AUTHORIZATION, format!("Bearer {k}"));
    }
    let resp = app
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

fn base_ev(trace_id: &str, span_id: &str, model: &str, key_id: &str) -> RequestTelemetry {
    RequestTelemetry {
        trace_id: trace_id.to_string(),
        span_id: span_id.to_string(),
        parent_span_id: None,
        user_id: "admin-user".to_string(),
        key_id: key_id.to_string(),
        model: model.to_string(),
        backend: "backend-a".to_string(),
        stream: false,
        status_code: 200,
        ttft_ms: None,
        total_ms: 100.0,
        prompt_tokens: 100,
        completion_tokens: 50,
        tokens_per_sec: None,
        cost_usd: 0.001,
        queue_ms: None,
        route_reason: "primary".to_string(),
        created_at: now_unix_ms(),
    }
}

fn approx(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "expected {b}, got {a}");
}

#[test]
fn price_table_and_cost_math() {
    let prices =
        parse_price_table("m1=0.5:1.5, m2=2:8; *=1:2, bad=-1:2, nope, x=1:bad, y=99999999:1");
    assert_eq!(prices.len(), 3);
    approx(cost_for_prices("m1", 1_000_000, 500_000, &prices), 1.25);
    approx(
        cost_for_prices("unknown-model", 1_000_000, 1_000_000, &prices),
        3.0,
    );
    approx(cost_for_prices("m2", -5, -1, &prices), 0.0);
    let empty = HashMap::new();
    approx(cost_for_prices("m1", 1000, 1000, &empty), 0.0);
    approx(estimate_cost_usd("any-model", 100, 50), 0.0);
}

#[test]
fn otlp_json_structure_and_nano_strings() {
    let mut ev = RequestTelemetry {
        ttft_ms: Some(12.5),
        total_ms: 100.4,
        tokens_per_sec: Some(25.0),
        cost_usd: 0.0025,
        created_at: 1_700_000_000_100,
        ..base_ev(TRACE_1, SPAN_1, "m1", "k1")
    };
    let s = otlp_span_json(&ev);
    assert_eq!(s["traceId"], TRACE_1);
    assert_eq!(s["spanId"], SPAN_1);
    assert!(s.get("parentSpanId").is_none());
    assert_eq!(s["kind"], 2);
    assert_eq!(s["name"], "chat.completion");
    let start_ns = s["startTimeUnixNano"].as_str().unwrap();
    assert!(start_ns.ends_with("000000"));
    assert_eq!(start_ns, "1700000000000000000");
    assert_eq!(s["endTimeUnixNano"], "1700000000100000000");
    assert_eq!(s["status"]["code"], 1);

    let attrs = s["attributes"].as_array().unwrap();
    let find_val = |key: &str| -> Value {
        attrs
            .iter()
            .find(|a| a["key"] == key)
            .map(|a| a["value"].clone())
            .unwrap_or(Value::Null)
    };
    assert_eq!(find_val("gen_ai.request.model")["stringValue"], "m1");
    assert_eq!(find_val("http.response.status_code")["intValue"], "200");
    assert_eq!(find_val("gen_ai.usage.prompt_tokens")["intValue"], "100");
    assert_eq!(find_val("cowabunga.ttft_ms")["doubleValue"], 12.5);
    assert_eq!(find_val("cowabunga.cost_usd")["doubleValue"], 0.0025);

    ev.status_code = 500;
    ev.parent_span_id = Some(SPAN_2.to_string());
    let s2 = otlp_span_json(&ev);
    assert_eq!(s2["parentSpanId"], SPAN_2);
    assert_eq!(s2["status"]["code"], 2);
    assert_eq!(s2["status"]["message"], "HTTP 500");

    let payload = build_otlp_payload("custom-svc", &[ev]);
    let rs = &payload["resourceSpans"][0];
    assert_eq!(
        rs["resource"]["attributes"][0]["value"]["stringValue"],
        "custom-svc"
    );
    let scope = &rs["scopeSpans"][0];
    assert_eq!(scope["scope"]["name"], "cowabunga-api");
    assert_eq!(scope["spans"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn admin_gating_observability_math_merge_dedup_and_traces() {
    let (app, state) = make_app().await;

    let (st, _) = get_json(&app, "/api/v1/admin/observability", Some(USER_KEY)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = get_json(
        &app,
        &format!("/api/v1/admin/traces/{TRACE_1}"),
        Some(USER_KEY),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = get_json(&app, "/api/v1/admin/observability", None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let now = now_unix_ms();
    let events = vec![
        RequestTelemetry {
            ttft_ms: Some(10.0),
            tokens_per_sec: Some(20.0),
            created_at: now - 40,
            ..base_ev(TRACE_1, SPAN_1, "m-a", "k1")
        },
        RequestTelemetry {
            total_ms: 200.0,
            prompt_tokens: 200,
            completion_tokens: 100,
            cost_usd: 0.002,
            created_at: now - 30,
            ..base_ev(TRACE_2, SPAN_2, "m-a", "k2")
        },
        RequestTelemetry {
            status_code: 500,
            ttft_ms: Some(30.0),
            total_ms: 300.0,
            prompt_tokens: 50,
            completion_tokens: 25,
            tokens_per_sec: Some(10.0),
            cost_usd: 0.003,
            created_at: now - 20,
            ..base_ev(TRACE_3, SPAN_3, "m-b", "k1")
        },
        RequestTelemetry {
            ttft_ms: Some(50.0),
            total_ms: 400.0,
            prompt_tokens: 25,
            completion_tokens: 25,
            tokens_per_sec: Some(40.0),
            cost_usd: 0.004,
            created_at: now - 10,
            ..base_ev(TRACE_4, SPAN_4, "m-b", "k2")
        },
    ];
    for ev in &events {
        state
            .pack3
            .telemetry
            .record(state.storage.clone(), ev.clone());
    }

    let (st, body) = get_json(&app, "/api/v1/admin/observability?hours=1", Some(ADMIN_KEY)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["hours"], 1);
    assert!(body["routing"].is_object());
    assert!(body["activeRuns"].is_number());
    assert!(body["otlpEnabled"].is_boolean());
    let sum = &body["summary"];
    assert_eq!(sum["requests"], 4);
    assert_eq!(sum["errors"], 1);
    approx(sum["errorRate"].as_f64().unwrap(), 0.25);
    assert_eq!(sum["totalPromptTokens"], 375);
    assert_eq!(sum["totalCompletionTokens"], 200);
    assert_eq!(sum["totalTokens"], 575);
    approx(sum["totalCostUsd"].as_f64().unwrap(), 0.010);
    approx(sum["avgTtftMs"].as_f64().unwrap(), 30.0);
    approx(sum["p50TtftMs"].as_f64().unwrap(), 30.0);
    approx(sum["p95TtftMs"].as_f64().unwrap(), 30.0);
    approx(sum["avgTotalMs"].as_f64().unwrap(), 250.0);
    approx(sum["avgTokensPerSec"].as_f64().unwrap(), 23.333);

    let by_model = body["byModel"].as_array().unwrap();
    assert_eq!(by_model.len(), 2);
    assert_eq!(by_model[0]["model"], "m-a");
    assert_eq!(by_model[0]["requests"], 2);
    assert_eq!(by_model[0]["errors"], 0);
    assert_eq!(by_model[0]["totalTokens"], 450);
    approx(by_model[0]["costUsd"].as_f64().unwrap(), 0.003);
    approx(by_model[0]["avgTtftMs"].as_f64().unwrap(), 10.0);
    assert_eq!(by_model[1]["model"], "m-b");
    assert_eq!(by_model[1]["errors"], 1);

    let by_key = body["byKey"].as_array().unwrap();
    assert_eq!(by_key.len(), 2);
    assert_eq!(by_key[0]["keyId"], "k2");
    approx(by_key[0]["costUsd"].as_f64().unwrap(), 0.006);
    assert_eq!(by_key[0]["totalTokens"], 350);
    assert_eq!(by_key[1]["keyId"], "k1");

    let recent = body["recentRequests"].as_array().unwrap();
    assert_eq!(recent.len(), 4);
    assert_eq!(recent[0]["traceId"], TRACE_4);

    // Before flush, DB is empty so these came purely from in-memory merge.
    assert_eq!(
        state
            .storage
            .list_api_request_metrics(0, 100)
            .await
            .unwrap()
            .len(),
        0
    );
    let inserted = state
        .pack3
        .telemetry
        .flush_once(state.storage.clone())
        .await;
    assert_eq!(inserted, 4);
    assert_eq!(
        state
            .storage
            .list_api_request_metrics(0, 100)
            .await
            .unwrap()
            .len(),
        4
    );

    // Second call merges DB + in-memory recent deduplicated by (trace_id, span_id).
    let (_, body2) = get_json(&app, "/api/v1/admin/observability?hours=1", Some(ADMIN_KEY)).await;
    assert_eq!(body2["summary"]["requests"], 4);
    approx(body2["summary"]["totalCostUsd"].as_f64().unwrap(), 0.010);

    // Hours query clamping: 0 -> 1, 9999 -> 720.
    let (_, b_low) = get_json(&app, "/api/v1/admin/observability?hours=0", Some(ADMIN_KEY)).await;
    assert_eq!(b_low["hours"], 1);
    let (_, b_high) = get_json(
        &app,
        "/api/v1/admin/observability?hours=9999",
        Some(ADMIN_KEY),
    )
    .await;
    assert_eq!(b_high["hours"], 720);

    // Trace lookup with parent span ordering and uppercase input normalization.
    let mut child = RequestTelemetry {
        total_ms: 40.0,
        prompt_tokens: 10,
        completion_tokens: 5,
        cost_usd: 0.0001,
        created_at: now - 5,
        ..base_ev(TRACE_1, "aaaaaaaaaaaaaaaa", "m-a", "k1")
    };
    child.parent_span_id = Some(SPAN_1.to_string());
    state.pack3.telemetry.record(state.storage.clone(), child);
    let upper_trace = TRACE_1.to_ascii_uppercase();
    let (st, tj) = get_json(
        &app,
        &format!("/api/v1/admin/traces/{upper_trace}"),
        Some(ADMIN_KEY),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tj["traceId"], TRACE_1);
    let spans = tj["spans"].as_array().unwrap();
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0]["spanId"], SPAN_1);
    assert_eq!(spans[0]["attributes"]["model"], "m-a");
    assert_eq!(spans[0]["durationMs"], 100.0);
    assert_eq!(spans[1]["parentSpanId"], SPAN_1);

    let (st, _) = get_json(&app, "/api/v1/admin/traces/abc", Some(ADMIN_KEY)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let unknown = "9".repeat(32);
    let (st, empty_trace) = get_json(
        &app,
        &format!("/api/v1/admin/traces/{unknown}"),
        Some(ADMIN_KEY),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(empty_trace["spans"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn spanhub_flush_persists_to_libsql_and_survives_reopen() {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "pack6-otel-test-{}.db",
        uuid::Uuid::new_v4().simple()
    ));
    let path_str = path.to_string_lossy().to_string();

    let store = LibsqlStorage::new(LibsqlConfig {
        url: path_str.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    let store_arc: Arc<dyn Storage> = Arc::new(store);
    let hub = SpanHub::new();
    let now = now_unix_ms();
    hub.record(
        store_arc.clone(),
        RequestTelemetry {
            ttft_ms: Some(15.0),
            total_ms: 80.0,
            prompt_tokens: 12,
            completion_tokens: 6,
            cost_usd: 0.0005,
            created_at: now,
            ..base_ev(TRACE_1, SPAN_1, "m-db", "k-db")
        },
    );
    // Invalid hex ids must be skipped for DB insert without failing flush.
    hub.record(
        store_arc.clone(),
        RequestTelemetry {
            total_ms: 10.0,
            prompt_tokens: 1,
            completion_tokens: 1,
            cost_usd: 0.0,
            created_at: now,
            ..base_ev("short", "bad", "m-db", "k-db")
        },
    );
    let inserted = hub.flush_once(store_arc.clone()).await;
    assert_eq!(inserted, 1);
    drop(hub);

    let fresh = LibsqlStorage::new(LibsqlConfig {
        url: path_str.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    let rows = fresh.list_api_request_metrics(0, 100).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].trace_id, TRACE_1);
    assert_eq!(rows[0].span_id, SPAN_1);
    assert_eq!(rows[0].model, "m-db");
    drop(fresh);
    drop(store_arc);

    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path_str}{suffix}"));
    }
}

#[derive(Clone, Default)]
struct MockOtlpState {
    posts: Arc<tokio::sync::Mutex<Vec<(String, Value)>>>,
}

async fn mock_otlp_handler(
    AxumState(st): AxumState<MockOtlpState>,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let val: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    st.posts.lock().await.push((ct, val));
    (StatusCode::OK, axum::Json(json!({"partialSuccess": {}}))).into_response()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn otlp_http_export_reaches_local_mock_receiver() {
    let st = MockOtlpState::default();
    let mock_app = Router::new()
        .route("/v1/traces", post(mock_otlp_handler))
        .with_state(st.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let url = format!("http://{addr}/v1/traces");
    let hub = SpanHub::new();
    assert!(!hub.otlp_enabled());
    hub.set_otlp_endpoint_for_test(Some(url));
    assert!(hub.otlp_enabled());

    let store: Arc<dyn Storage> = Arc::new(MemoryStorage::new());
    hub.start_background(store.clone());
    hub.start_background(store.clone());
    let ev = RequestTelemetry {
        ttft_ms: Some(11.0),
        total_ms: 60.0,
        prompt_tokens: 10,
        completion_tokens: 4,
        tokens_per_sec: Some(20.0),
        created_at: now_unix_ms(),
        ..base_ev(TRACE_2, SPAN_2, "m-otlp", "k-otlp")
    };
    hub.record(store.clone(), ev);
    let inserted = tokio::time::timeout(Duration::from_secs(10), hub.flush_once(store.clone()))
        .await
        .expect("flush_once timed out");
    assert_eq!(inserted, 1);

    let posts = st.posts.lock().await;
    assert!(!posts.is_empty(), "expected at least one OTLP POST");
    let (ct, payload) = &posts[0];
    assert!(ct.contains("application/json"));
    let spans = payload["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    assert!(!spans.is_empty());
    assert!(spans.iter().any(|s| s["traceId"] == TRACE_2));
    drop(posts);

    server.abort();
}
