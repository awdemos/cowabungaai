//! Pack 6 Lane 3 UI proxy tests for observability and trace endpoints.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, Request, State as AxumState};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cowabunga_ui::server::{AppCfg, build_router};
use serde_json::{Value, json};
use tower::ServiceExt;

#[derive(Default)]
struct Captured {
    obs_calls: Vec<(String, Option<String>)>,
    trace_calls: Vec<(String, String)>,
}

type Shared = Arc<Mutex<Captured>>;

async fn mock_obs(AxumState(shared): AxumState<Shared>, req: Request) -> Response {
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let query = req.uri().query().map(str::to_string);
    shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .obs_calls
        .push((bearer, query));
    (
        StatusCode::OK,
        axum::Json(json!({"source": "mock-obs", "requests": 7})),
    )
        .into_response()
}

async fn mock_trace(
    AxumState(shared): AxumState<Shared>,
    Path(trace_id): Path<String>,
    req: Request,
) -> Response {
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .trace_calls
        .push((bearer, trace_id.clone()));
    (
        StatusCode::OK,
        axum::Json(json!({"traceId": trace_id, "spans": [{"spanId": "0123456789abcdef"}]})),
    )
        .into_response()
}

async fn setup() -> (Shared, axum::Router) {
    let shared: Shared = Arc::new(Mutex::new(Captured::default()));
    let mock = Router::new()
        .route("/api/v1/admin/observability", get(mock_obs))
        .route("/api/v1/admin/traces/{trace_id}", get(mock_trace))
        .with_state(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let cfg = AppCfg::new(format!("http://{addr}"), "m".to_string());
    (shared, build_router(Arc::new(cfg)))
}

fn req(uri: &str, bearer: Option<&str>) -> axum::http::Request<axum::body::Body> {
    let mut b = axum::http::Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::HOST, "localhost");
    if let Some(k) = bearer {
        b = b.header(header::AUTHORIZATION, format!("Bearer {k}"));
    }
    b.body(axum::body::Body::empty()).unwrap()
}

async fn body_json(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[tokio::test]
async fn observability_proxy_forwards_sanitized_hours_and_bearer() {
    let (shared, router) = setup().await;
    let trace_hex = "abcdef0123456789abcdef0123456789";

    let r = router
        .clone()
        .oneshot(req(
            "/ui-api/admin/observability?hours=2&other=injected",
            Some("test-key"),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["requests"], 7);

    let r = router
        .clone()
        .oneshot(req(
            "/ui-api/admin/observability?hours=99999&x=y",
            Some("test-key"),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    let r = router
        .clone()
        .oneshot(req(
            &format!("/ui-api/admin/traces/{trace_hex}"),
            Some("test-key"),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["traceId"], trace_hex);

    // Invalid trace id rejected locally without calling upstream.
    let r = router
        .clone()
        .oneshot(req("/ui-api/admin/traces/zz", Some("test-key")))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Unauthenticated requests rejected with 401 and never hit upstream.
    let r = router
        .clone()
        .oneshot(req("/ui-api/admin/observability", None))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = router
        .clone()
        .oneshot(req(&format!("/ui-api/admin/traces/{trace_hex}"), None))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(guard.obs_calls.len(), 2);
    assert_eq!(guard.obs_calls[0].0, "Bearer test-key");
    assert_eq!(guard.obs_calls[0].1.as_deref(), Some("hours=2"));
    assert_eq!(guard.obs_calls[1].1, None);
    assert_eq!(guard.trace_calls.len(), 1);
    assert_eq!(guard.trace_calls[0].0, "Bearer test-key");
    assert_eq!(guard.trace_calls[0].1, trace_hex);
}
