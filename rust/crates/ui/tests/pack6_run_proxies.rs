//! Pack 6 UI run proxy integration tests.

use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use cowabunga_ui::server::{AppCfg, build_router};
use futures::StreamExt;
use serde_json::{Value, json};
use tower::ServiceExt;

#[derive(Default)]
struct Recorded {
    list_query: String,
    bearer: Option<String>,
    stream_leid: Option<String>,
    stream_query: String,
    cancel_hit: bool,
    stream_hits: usize,
}

struct MockApi {
    recorded: Mutex<Recorded>,
}

fn bearer_from(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::to_string)
}

async fn runs_list(State(st): State<Arc<MockApi>>, req: Request<Body>) -> Response {
    {
        let mut rec = st.recorded.lock().unwrap();
        rec.list_query = req.uri().query().unwrap_or("").to_string();
        rec.bearer = bearer_from(req.headers());
    }
    (
        StatusCode::OK,
        axum::Json(json!({
            "object": "list",
            "data": [{"runId": "run-proxy-01", "status": "running", "model": "m1"}]
        })),
    )
        .into_response()
}

async fn runs_get(
    Path(id): Path<String>,
    State(st): State<Arc<MockApi>>,
    req: Request<Body>,
) -> Response {
    st.recorded.lock().unwrap().bearer = bearer_from(req.headers());
    if id == "run-notfound-01" {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(
                json!({"error": {"message": "Run was not found", "type": "not_found_error"}}),
            ),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        axum::Json(json!({"run": {"runId": id, "status": "completed", "model": "m1"}})),
    )
        .into_response()
}

async fn runs_cancel(
    Path(id): Path<String>,
    State(st): State<Arc<MockApi>>,
    req: Request<Body>,
) -> Response {
    let mut rec = st.recorded.lock().unwrap();
    rec.cancel_hit = true;
    rec.bearer = bearer_from(req.headers());
    (
        StatusCode::OK,
        axum::Json(json!({"runId": id, "status": "cancelled", "cancelled": true})),
    )
        .into_response()
}

async fn runs_stream(
    Path(id): Path<String>,
    State(st): State<Arc<MockApi>>,
    req: Request<Body>,
) -> Response {
    {
        let mut rec = st.recorded.lock().unwrap();
        rec.stream_hits += 1;
        rec.stream_query = req.uri().query().unwrap_or("").to_string();
        rec.stream_leid = req
            .headers()
            .get("last-event-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        rec.bearer = bearer_from(req.headers());
    }
    if id == "run-missing-01" {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(
                json!({"error": {"message": "Run was not found", "type": "not_found_error"}}),
            ),
        )
            .into_response();
    }

    let stream = futures::stream::unfold(0u8, |step| async move {
        match step {
            0 => Some((
                Ok::<Bytes, Infallible>(Bytes::from_static(
                    b"id: 1\nevent: run_meta\ndata: {\"runId\":\"run-proxy-01\"}\n\n",
                )),
                1,
            )),
            1 => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Some((
                    Ok::<Bytes, Infallible>(Bytes::from_static(b"id: 2\ndata: [DONE]\n\n")),
                    2,
                ))
            }
            _ => None,
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

async fn spawn_mock_api() -> (String, Arc<MockApi>) {
    let st = Arc::new(MockApi {
        recorded: Mutex::new(Recorded::default()),
    });
    let app = Router::new()
        .route("/api/v1/runs", get(runs_list))
        .route("/api/v1/runs/{id}", get(runs_get))
        .route("/api/v1/runs/{id}/cancel", post(runs_cancel))
        .route("/api/v1/runs/{id}/stream", get(runs_stream))
        .with_state(st.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), st)
}

async fn spawn_ui_router(api_base: &str) -> Router {
    let mut cfg = AppCfg::new(api_base.to_string(), "m1".to_string());
    cfg.allowed_hosts.push("127.0.0.1:3000".to_string());
    build_router(Arc::new(cfg))
}

fn req_with_bearer(method: &str, uri: &str, bearer: Option<&str>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:3000");
    if let Some(k) = bearer {
        b = b.header(header::AUTHORIZATION, format!("Bearer {k}"));
    }
    b.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn runs_list_get_cancel_proxies_forward_and_auth_guard() {
    let (base, mock_api) = spawn_mock_api().await;
    let app = spawn_ui_router(&base).await;

    let unauth = app
        .clone()
        .oneshot(req_with_bearer("GET", "/ui-api/runs", None))
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let list_resp = app
        .clone()
        .oneshot(req_with_bearer(
            "GET",
            "/ui-api/runs?limit=7",
            Some("test-key"),
        ))
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let lb = to_bytes(list_resp.into_body(), 1024 * 1024).await.unwrap();
    let lv: Value = serde_json::from_slice(&lb).unwrap();
    assert_eq!(lv["object"], json!("list"));
    assert_eq!(lv["data"][0]["runId"], json!("run-proxy-01"));
    {
        let rec = mock_api.recorded.lock().unwrap();
        assert_eq!(rec.list_query, "limit=7");
        assert_eq!(rec.bearer.as_deref(), Some("test-key"));
    }

    let get_resp = app
        .clone()
        .oneshot(req_with_bearer(
            "GET",
            "/ui-api/runs/run-proxy-01",
            Some("test-key"),
        ))
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let gb = to_bytes(get_resp.into_body(), 1024 * 1024).await.unwrap();
    let gv: Value = serde_json::from_slice(&gb).unwrap();
    assert_eq!(gv["run"]["runId"], json!("run-proxy-01"));

    let nf_resp = app
        .clone()
        .oneshot(req_with_bearer(
            "GET",
            "/ui-api/runs/run-notfound-01",
            Some("test-key"),
        ))
        .await
        .unwrap();
    assert_eq!(nf_resp.status(), StatusCode::NOT_FOUND);

    let cancel_resp = app
        .clone()
        .oneshot(req_with_bearer(
            "POST",
            "/ui-api/runs/run-proxy-01/cancel",
            Some("test-key"),
        ))
        .await
        .unwrap();
    assert_eq!(cancel_resp.status(), StatusCode::OK);
    let cb = to_bytes(cancel_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let cv: Value = serde_json::from_slice(&cb).unwrap();
    assert_eq!(cv["status"], json!("cancelled"));
    assert!(mock_api.recorded.lock().unwrap().cancel_hit);

    let invalid = app
        .clone()
        .oneshot(req_with_bearer("GET", "/ui-api/runs/bad", Some("test-key")))
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn run_stream_proxy_streams_incrementally_and_forwards_headers_and_404() {
    let (base, mock_api) = spawn_mock_api().await;
    let app = spawn_ui_router(&base).await;

    let mut req = req_with_bearer(
        "GET",
        "/ui-api/runs/run-proxy-01/stream?after=1",
        Some("test-key"),
    );
    req.headers_mut()
        .insert("last-event-id", "1".parse().unwrap());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );

    let start = Instant::now();
    let mut data_stream = resp.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(1), data_stream.next())
        .await
        .expect("first SSE frame arrives before upstream second frame delay")
        .expect("some first chunk")
        .expect("no stream error");
    assert!(
        start.elapsed() < Duration::from_millis(180),
        "first frame streamed without buffering"
    );
    let mut text = String::from_utf8_lossy(&first).to_string();
    assert!(
        text.contains("id: 1") && text.contains("run_meta"),
        "{text}"
    );

    let rest = tokio::time::timeout(Duration::from_secs(5), async {
        let mut s = String::new();
        while let Some(item) = data_stream.next().await {
            s.push_str(&String::from_utf8_lossy(&item?));
        }
        Ok::<String, axum::Error>(s)
    })
    .await
    .expect("stream finishes within 5s")
    .unwrap();
    text.push_str(&rest);
    assert!(
        text.contains("id: 2") && text.contains("data: [DONE]"),
        "{text}"
    );

    {
        let rec = mock_api.recorded.lock().unwrap();
        assert_eq!(rec.bearer.as_deref(), Some("test-key"));
        assert_eq!(rec.stream_leid.as_deref(), Some("1"));
        assert_eq!(rec.stream_query, "after=1");
    }

    let missing = app
        .clone()
        .oneshot(req_with_bearer(
            "GET",
            "/ui-api/runs/run-missing-01/stream?after=0",
            Some("test-key"),
        ))
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let mb = to_bytes(missing.into_body(), 64 * 1024).await.unwrap();
    let mv: Value = serde_json::from_slice(&mb).unwrap_or(Value::Null);
    assert!(mv.get("error").is_some(), "error body passthrough: {mv}");

    let invalid = app
        .oneshot(req_with_bearer(
            "GET",
            "/ui-api/runs/xx/stream",
            Some("test-key"),
        ))
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
}
