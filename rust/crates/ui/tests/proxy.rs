use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cowabunga_ui::server::{
    AppCfg, SESSION_COOKIE, build_allowlisted_payload, build_router, default_bind_addr,
};
use futures::{Stream, StreamExt};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::sync::Semaphore;
use tower::ServiceExt;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

async fn spawn_server(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{}", addr), handle)
}

struct MockShared {
    calls: AtomicUsize,
    bearers: Mutex<Vec<String>>,
    bodies: Mutex<Vec<Value>>,
    self_base: Mutex<String>,
    drop_flag: AtomicBool,
    drop_notify: Notify,
}

impl MockShared {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            bearers: Mutex::new(Vec::new()),
            bodies: Mutex::new(Vec::new()),
            self_base: Mutex::new(String::new()),
            drop_flag: AtomicBool::new(false),
            drop_notify: Notify::new(),
        }
    }
}

fn is_known_test_key(bearer: Option<&str>) -> bool {
    matches!(
        bearer,
        Some("good-key") | Some("user-a-key") | Some("user-b-key") | Some("bearer-direct-token")
    )
}

fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::to_string)
}

async fn mock_models(State(shared): State<Arc<MockShared>>, req: Request) -> Response {
    shared.calls.fetch_add(1, Ordering::SeqCst);
    let bearer = extract_bearer(req.headers());
    lock(&shared.bearers).push(bearer.clone().unwrap_or_default());
    if is_known_test_key(bearer.as_deref()) {
        return (
            StatusCode::OK,
            axum::Json(json!({"data": [{"id": "model-1"}, {"id": "stub-model"}]})),
        )
            .into_response();
    }
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(
            json!({"error": {"message": "Invalid API key", "type": "authentication_error"}}),
        ),
    )
        .into_response()
}

struct DropNotifyStream {
    inner: futures::stream::BoxStream<'static, Result<Bytes, Infallible>>,
    shared: Arc<MockShared>,
}

impl Stream for DropNotifyStream {
    type Item = Result<Bytes, Infallible>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.poll_next_unpin(cx)
    }
}

impl Drop for DropNotifyStream {
    fn drop(&mut self) {
        self.shared.drop_flag.store(true, Ordering::SeqCst);
        self.shared.drop_notify.notify_waiters();
    }
}

async fn mock_chat(State(shared): State<Arc<MockShared>>, req: Request) -> Response {
    shared.calls.fetch_add(1, Ordering::SeqCst);
    let bearer = extract_bearer(req.headers()).unwrap_or_default();
    lock(&shared.bearers).push(bearer.clone());
    let bytes = to_bytes(req.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let model = val
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let want_usage = val
        .get("stream_options")
        .and_then(|so| so.get("include_usage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    lock(&shared.bodies).push(val);

    if model == "err-json-429" {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({
                "error": {"message": "specific rate reason", "type": "rate_limit_error", "param": null, "code": "rate_limit"}
            })),
        )
            .into_response();
    }
    if model == "err-json-leak" {
        let base = lock(&shared.self_base).clone();
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error": {"message": format!("failed contacting {}", base)}})),
        )
            .into_response();
    }
    if model == "err-html" {
        let base = lock(&shared.self_base).clone();
        return Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header(header::CONTENT_TYPE, "text/html")
            .body(Body::from(format!(
                "<!DOCTYPE html><html>Jinja {{{{ block }}}} at {base}</html>"
            )))
            .unwrap();
    }
    if model == "err-big" {
        return Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(vec![b'A'; 5 * 1024 * 1024]))
            .unwrap();
    }
    if model == "stall-headers" {
        std::future::pending::<()>().await;
    }

    if model == "stall-stream" {
        let first = format!(
            "data: {}\n\n",
            json!({"choices": [{"delta": {"content": "partial-piece"}, "finish_reason": null}]})
        );
        let first_stream =
            futures::stream::once(async move { Ok::<Bytes, Infallible>(Bytes::from(first)) });
        let tail = futures::stream::pending::<Result<Bytes, Infallible>>();
        let wrapped = DropNotifyStream {
            inner: first_stream.chain(tail).boxed(),
            shared: Arc::clone(&shared),
        };
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(wrapped))
            .unwrap();
    }

    if model == "idle-then-stall" {
        let first = format!(
            "data: {}\n\n",
            json!({"choices": [{"delta": {"content": "tick"}, "finish_reason": null}]})
        );
        let first_stream =
            futures::stream::once(async move { Ok::<Bytes, Infallible>(Bytes::from(first)) });
        let tail = futures::stream::pending::<Result<Bytes, Infallible>>();
        let wrapped = DropNotifyStream {
            inner: first_stream.chain(tail).boxed(),
            shared: Arc::clone(&shared),
        };
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(wrapped))
            .unwrap();
    }

    let usage_part = if want_usage {
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n"
    } else {
        ""
    };
    let sse = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"Hello\"}},\"finish_reason\":null}}]}}\n\n         data: {{\"choices\":[{{\"delta\":{{\"content\":\" world\"}},\"finish_reason\":\"stop\"}}]}}\n\n         {usage_part}data: [DONE]\n\n"
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse))
        .unwrap()
}

struct MockHandle {
    base: String,
    shared: Arc<MockShared>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_default_mock() -> MockHandle {
    let shared = Arc::new(MockShared::new());
    let router = Router::new()
        .route("/openai/v1/models", get(mock_models))
        .route("/openai/v1/chat/completions", post(mock_chat))
        .with_state(shared.clone());
    let (base, task) = spawn_server(router).await;
    *lock(&shared.self_base) = base.clone();
    MockHandle { base, shared, task }
}

fn make_cfg(mock_base: &str) -> Arc<AppCfg> {
    let mut cfg = AppCfg::new(mock_base.to_string(), "default-test-model".to_string());
    cfg.chat_header_timeout = Duration::from_secs(5);
    cfg.models_timeout = Duration::from_secs(2);
    cfg.login_timeout = Duration::from_secs(2);
    cfg.stream_idle_timeout = Duration::from_secs(5);
    Arc::new(cfg)
}

fn req_builder(method: &str, uri: &str) -> axum::http::request::Builder {
    axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "localhost:3000")
}

async fn body_json(resp: Response) -> Value {
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn login_and_cookie(router: &Router, key: &str) -> (StatusCode, String, String) {
    let req = req_builder("POST", "/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"api_key": key}).to_string()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let set_cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let cookie_pair = set_cookie.split(';').next().unwrap_or("").to_string();
    let body_bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        cookie_pair,
        format!("{}|{}", set_cookie, String::from_utf8_lossy(&body_bytes)),
    )
}

fn chat_post(cookie: Option<&str>, body: Value) -> Request<Body> {
    let mut b =
        req_builder("POST", "/ui-api/chat").header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

#[test]
fn default_bind_is_loopback() {
    assert_eq!(default_bind_addr(None), "127.0.0.1:3000");
    assert_eq!(
        default_bind_addr(Some("0.0.0.0:4000".to_string())),
        "0.0.0.0:4000"
    );
}

#[tokio::test]
async fn healthz_is_public_and_login_page_hides_internal_url() {
    let mock = start_default_mock().await;
    let cfg = make_cfg(&mock.base);
    let api_base = cfg.api_base.clone();
    let router = build_router(cfg);

    let resp = router
        .clone()
        .oneshot(req_builder("GET", "/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await, json!({"status": "ok"}));

    let resp = router
        .clone()
        .oneshot(req_builder("GET", "/login").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!html.contains(&api_base));
    assert!(html.contains("api-key"));

    let resp = router
        .oneshot(req_builder("GET", "/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        resp.headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
        "/login"
    );
}

#[tokio::test]
async fn unauthenticated_proxy_and_page_access_rejected_without_upstream_calls() {
    let mock = start_default_mock().await;
    let router = build_router(make_cfg(&mock.base));

    let r1 = router
        .clone()
        .oneshot(
            req_builder("GET", "/ui-api/models")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::UNAUTHORIZED);

    let r2 = router
        .clone()
        .oneshot(chat_post(
            None,
            json!({"model": "model-1", "messages": [{"role": "user", "content": "hi"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::UNAUTHORIZED);

    let r3 = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/chat")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(mock.shared.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn login_sets_httponly_session_and_rejects_invalid_key_and_html_escapes_model() {
    let mock = start_default_mock().await;
    let mut cfg = AppCfg::new(
        mock.base.clone(),
        "m\"><script>alert(1)</script>".to_string(),
    );
    cfg.chat_header_timeout = Duration::from_secs(5);
    let cfg = Arc::new(cfg);
    let api_base = cfg.api_base.clone();
    let router = build_router(cfg);

    let (bad_status, bad_pair, _) = login_and_cookie(&router, "wrong-key").await;
    assert_eq!(bad_status, StatusCode::UNAUTHORIZED);
    assert!(bad_pair.is_empty() || !bad_pair.contains("wrong-key"));

    let (status, cookie_pair, cookie_debug) = login_and_cookie(&router, "good-key").await;
    assert_eq!(status, StatusCode::OK);
    assert!(cookie_pair.starts_with(&format!("{}=", SESSION_COOKIE)));
    assert!(cookie_debug.contains("HttpOnly"));
    assert!(cookie_debug.contains("SameSite=Lax"));
    assert!(cookie_debug.contains("Path=/"));
    assert!(!cookie_debug.contains("good-key"));

    let page = router
        .clone()
        .oneshot(
            req_builder("GET", "/")
                .header(header::COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(page.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!html.contains("data-api-base"));
    assert!(!html.contains(&api_base));
    assert!(!html.contains("<script>alert(1)</script>"));
    assert!(html.contains("&lt;script&gt;"));
    assert!(
        html.contains("<label for=\"model\">"),
        "model label must render for= attribute: {}",
        html
    );
    assert!(html.contains("role=\"log\""));
    assert!(html.contains("id=\"status-live\""));
    assert!(html.contains("role=\"status\""));
    assert!(html.contains("aria-label=\"Message to model\""));
    assert!(html.contains("id=\"sidebar\""));
    assert!(html.contains("id=\"thread-list\""));

    for path in ["/style.css", "/app.js"] {
        let r = router
            .clone()
            .oneshot(req_builder("GET", path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let ct = r
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap();
        if path.ends_with(".css") {
            assert!(ct.starts_with("text/css"));
        } else {
            assert!(ct.contains("javascript"));
        }
    }

    let models = router
        .oneshot(
            req_builder("GET", "/ui-api/models")
                .header(header::COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models.status(), StatusCode::OK);
}

#[tokio::test]
async fn forwards_each_callers_own_key_upstream() {
    let mock = start_default_mock().await;
    let router = build_router(make_cfg(&mock.base));
    let (_, cookie_a, _) = login_and_cookie(&router, "user-a-key").await;
    let (_, cookie_b, _) = login_and_cookie(&router, "user-b-key").await;

    for cookie in [&cookie_a, &cookie_b] {
        let r = router
            .clone()
            .oneshot(
                req_builder("GET", "/ui-api/models")
                    .header(header::COOKIE, cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    let r_direct = router
        .clone()
        .oneshot(
            req_builder("GET", "/ui-api/models")
                .header(header::AUTHORIZATION, "Bearer bearer-direct-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_direct.status(), StatusCode::OK);

    let bearers = lock(&mock.shared.bearers);
    let last_three = &bearers[bearers.len() - 3..];
    assert_eq!(
        last_three,
        ["user-a-key", "user-b-key", "bearer-direct-token"]
    );
}

#[tokio::test]
async fn rejects_rebound_host_and_cross_origin_posts() {
    let mock = start_default_mock().await;
    let router = build_router(make_cfg(&mock.base));
    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;

    let bad_host = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri("/ui-api/models")
                .header(header::HOST, "evil-rebind.example:3000")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_host.status(), StatusCode::FORBIDDEN);

    let bad_origin = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/chat")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://evil-rebind.example:3000")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"messages": [{"role": "user", "content": "hi"}]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

    let cross_site = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/chat")
                .header(header::COOKIE, &cookie)
                .header("sec-fetch-site", "cross-site")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);

    let same_origin = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/chat")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://localhost:3000")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"messages": [{"role": "user", "content": "hi"}]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(same_origin.status(), StatusCode::OK);
}

#[test]
fn allowlist_payload_unit_rules() {
    let base = json!({
        "model": "m1",
        "messages": [{"role": "user", "content": "hi", "name": "evil-extra"}],
        "max_tokens": 999999,
        "temperature": 0.5,
        "top_p": 0.9,
        "reasoning_effort": "high",
        "tools": [{"type": "function", "function": {"name": "calc"}}],
        "stream": false
    });
    let out = build_allowlisted_payload(&base, "def", 100, 32000, 128000, 32768, 4096).unwrap();
    let obj = out.as_object().unwrap();
    assert_eq!(obj.get("max_tokens").unwrap(), 32768);
    assert_eq!(obj.get("stream").unwrap(), &Value::Bool(true));
    assert_eq!(
        obj.get("tools").unwrap(),
        &json!([{"type": "function", "function": {"name": "calc"}}])
    );
    assert!(obj.get("user").is_none());
    assert!(
        build_allowlisted_payload(
            &json!({
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [{"type": "function"}]
            }),
            "def",
            100,
            32000,
            128000,
            32768,
            4096
        )
        .is_err(),
        "tool definitions without function.name must be rejected"
    );
    assert_eq!(obj.get("temperature").unwrap(), 0.5);
    assert_eq!(obj.get("top_p").unwrap(), 0.9);
    assert_eq!(obj.get("reasoning_effort").unwrap(), "high");
    assert_eq!(obj["messages"][0], json!({"role": "user", "content": "hi"}));

    assert!(
        build_allowlisted_payload(
            &json!({"messages": [{"role": "user", "content": "hi"}], "max_tokens": -1}),
            "def",
            100,
            32000,
            128000,
            32768,
            4096
        )
        .is_err()
    );
    assert!(
        build_allowlisted_payload(
            &json!({"messages": [{"role": "user", "content": "hi"}], "max_tokens": 0}),
            "def",
            100,
            32000,
            128000,
            32768,
            4096
        )
        .is_err()
    );
}

#[tokio::test]
async fn chat_validation_rejects_bad_inputs_and_clamps_and_strips_fields() {
    let mock = start_default_mock().await;
    let cfg = Arc::new(AppCfg::new(
        mock.base.clone(),
        "server-default-model".to_string(),
    ));
    let router = build_router(cfg);
    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;

    let wrong_ct = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/chat")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "text/plain")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let bad_cases = vec![
        json!({"messages": [{"role": "user", "content": "hi"}], "max_tokens": -1}),
        json!({"messages": [{"role": "user", "content": "hi"}], "temperature": 5}),
        json!({"messages": [{"role": "user", "content": "hi"}], "top_p": 1.5}),
        json!({"messages": [{"role": "user", "content": "hi"}], "top_p": 0}),
        json!({"messages": [{"role": "user", "content": "hi"}], "reasoning_effort": "bogus"}),
        json!({"model": 42, "messages": [{"role": "user", "content": "hi"}]}),
        json!({"messages": [{"role": "root", "content": "hi"}]}),
        json!({"messages": []}),
        json!({"messages": [{"role": "user", "content": "x".repeat(40_000)}]}),
    ];
    for case in bad_cases {
        let before = mock.shared.calls.load(Ordering::SeqCst);
        let r = router
            .clone()
            .oneshot(chat_post(Some(&cookie), case))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert_eq!(mock.shared.calls.load(Ordering::SeqCst), before);
    }

    let ok = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie),
            json!({
                "messages": [{"role": "user", "content": "hi"}],
                "max_tokens": 999999,
                "extra_untrusted": "a".repeat(10_000),
                "reasoning_effort": "low"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let sse_text = String::from_utf8(
        to_bytes(ok.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(sse_text.contains("Hello"));
    assert!(sse_text.contains("[DONE]"));

    let bodies = lock(&mock.shared.bodies);
    let sent = bodies.last().unwrap().as_object().unwrap();
    assert_eq!(sent.get("model").unwrap(), "server-default-model");
    assert_eq!(sent.get("max_tokens").unwrap(), 32768);
    assert_eq!(sent.get("reasoning_effort").unwrap(), "low");
    assert_eq!(sent.get("stream").unwrap(), true);
    assert!(sent.get("extra_untrusted").is_none());
}

#[tokio::test]
async fn non_2xx_errors_sanitized_and_bounded() {
    let mock = start_default_mock().await;
    let cfg = make_cfg(&mock.base);
    let api_base = cfg.api_base.clone();
    let router = build_router(cfg);
    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;

    let r429 = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie),
            json!({"model": "err-json-429", "messages": [{"role": "user", "content": "hi"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(r429.status(), StatusCode::TOO_MANY_REQUESTS);
    let v429 = body_json(r429).await;
    assert_eq!(v429["error"]["message"], "specific rate reason");

    let rleak = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie),
            json!({"model": "err-json-leak", "messages": [{"role": "user", "content": "hi"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(rleak.status(), StatusCode::BAD_REQUEST);
    let leak_bytes = to_bytes(rleak.into_body(), 65536).await.unwrap();
    let leak_str = String::from_utf8(leak_bytes.to_vec()).unwrap();
    assert!(!leak_str.contains(&api_base));
    assert!(!leak_str.contains("http://"));

    let rhtml = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie),
            json!({"model": "err-html", "messages": [{"role": "user", "content": "hi"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(rhtml.status(), StatusCode::BAD_GATEWAY);
    let html_bytes = to_bytes(rhtml.into_body(), 65536).await.unwrap();
    let html_str = String::from_utf8(html_bytes.to_vec()).unwrap();
    assert!(!html_str.contains("Jinja"));
    assert!(!html_str.contains("<!DOCTYPE"));
    assert!(!html_str.contains(&api_base));

    let rbig = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie),
            json!({"model": "err-big", "messages": [{"role": "user", "content": "hi"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(rbig.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let big_bytes = to_bytes(rbig.into_body(), 65536).await.unwrap();
    assert!(big_bytes.len() < 2048);
}

#[tokio::test]
async fn models_proxy_unreachable_and_timeout_return_502_without_leaks() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = listener.local_addr().unwrap();
    drop(listener);
    let dead_base = format!("http://{}", dead_addr);
    let mut cfg = AppCfg::new(dead_base.clone(), "def".to_string());
    cfg.models_timeout = Duration::from_millis(150);
    let cfg = Arc::new(cfg);
    lock(&cfg.sessions).insert(
        "tok-direct".to_string(),
        cowabunga_ui::server::Session {
            api_key: "user-a-key".to_string(),
            expires_at: tokio::time::Instant::now() + Duration::from_secs(3600),
        },
    );
    let router = build_router(Arc::clone(&cfg));
    let router2 = router.clone();
    let r = router
        .oneshot(
            req_builder("GET", "/ui-api/models")
                .header(header::COOKIE, format!("{}=tok-direct", SESSION_COOKIE))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
    let body = String::from_utf8(to_bytes(r.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert!(!body.contains(&dead_base));
    assert!(!body.contains("reqwest"));
    let r2 = router2
        .oneshot(
            req_builder("GET", "/ui-api/models")
                .header(header::COOKIE, format!("{}=tok-direct", SESSION_COOKIE))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::BAD_GATEWAY);

    let slow_router = Router::new().route(
        "/openai/v1/models",
        get(|| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            StatusCode::OK
        }),
    );
    let (slow_base, slow_task) = spawn_server(slow_router).await;
    let mut slow_cfg = AppCfg::new(slow_base, "def".to_string());
    slow_cfg.models_timeout = Duration::from_millis(120);
    let slow_cfg = Arc::new(slow_cfg);
    lock(&slow_cfg.sessions).insert(
        "tok-slow".to_string(),
        cowabunga_ui::server::Session {
            api_key: "user-a-key".to_string(),
            expires_at: tokio::time::Instant::now() + Duration::from_secs(3600),
        },
    );
    let start = tokio::time::Instant::now();
    let r3 = build_router(slow_cfg)
        .oneshot(
            req_builder("GET", "/ui-api/models")
                .header(header::COOKIE, format!("{}=tok-slow", SESSION_COOKIE))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::BAD_GATEWAY);
    assert!(start.elapsed() < Duration::from_secs(2));
    slow_task.abort();
}

#[tokio::test]
async fn concurrency_cap_and_rate_limit_enforced() {
    let mock = start_default_mock().await;
    let mut cfg = AppCfg::new(mock.base.clone(), "model-1".to_string());
    cfg.per_caller_concurrency = 1;
    cfg.chat_rate_limit = 100;
    let cfg = Arc::new(cfg);
    lock(&cfg.sessions).insert(
        "tok-conc".to_string(),
        cowabunga_ui::server::Session {
            api_key: "user-a-key".to_string(),
            expires_at: tokio::time::Instant::now() + Duration::from_secs(3600),
        },
    );
    let router = build_router(cfg);
    let cookie = format!("{}=tok-conc", SESSION_COOKIE);

    let first = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie),
            json!({"model": "stall-stream", "messages": [{"role": "user", "content": "1"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);

    let second = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie),
            json!({"model": "model-1", "messages": [{"role": "user", "content": "2"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(first);

    let after_drop = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie),
            json!({"model": "model-1", "messages": [{"role": "user", "content": "3"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(after_drop.status(), StatusCode::OK);

    let mut rate_cfg = AppCfg::new(mock.base.clone(), "model-1".to_string());
    rate_cfg.chat_rate_limit = 2;
    rate_cfg.rate_window = Duration::from_secs(60);
    let rate_cfg = Arc::new(rate_cfg);
    lock(&rate_cfg.sessions).insert(
        "tok-rate".to_string(),
        cowabunga_ui::server::Session {
            api_key: "user-a-key".to_string(),
            expires_at: tokio::time::Instant::now() + Duration::from_secs(3600),
        },
    );
    let rate_router = build_router(rate_cfg);
    let rate_cookie = format!("{}=tok-rate", SESSION_COOKIE);
    for expected in [
        StatusCode::OK,
        StatusCode::OK,
        StatusCode::TOO_MANY_REQUESTS,
    ] {
        let r = rate_router
            .clone()
            .oneshot(chat_post(
                Some(&rate_cookie),
                json!({"messages": [{"role": "user", "content": "x"}]}),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), expected);
    }
}

#[tokio::test]
async fn global_concurrency_semaphore_bounds_across_sessions() {
    let mock = start_default_mock().await;
    let mut cfg = AppCfg::new(mock.base.clone(), "model-1".to_string());
    cfg.per_caller_concurrency = 5;
    cfg.global_sem = Arc::new(Semaphore::new(1));
    let cfg = Arc::new(cfg);
    for (tok, key) in [("tok-1", "user-a-key"), ("tok-2", "user-b-key")] {
        lock(&cfg.sessions).insert(
            tok.to_string(),
            cowabunga_ui::server::Session {
                api_key: key.to_string(),
                expires_at: tokio::time::Instant::now() + Duration::from_secs(3600),
            },
        );
    }
    let router = build_router(cfg);
    let c1 = format!("{}=tok-1", SESSION_COOKIE);
    let c2 = format!("{}=tok-2", SESSION_COOKIE);

    let r1 = router
        .clone()
        .oneshot(chat_post(
            Some(&c1),
            json!({"model": "stall-stream", "messages": [{"role": "user", "content": "1"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let r2 = router
        .clone()
        .oneshot(chat_post(
            Some(&c2),
            json!({"model": "stall-stream", "messages": [{"role": "user", "content": "2"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(r1);
}

#[tokio::test]
async fn real_server_stream_disconnect_closes_upstream_and_idle_timeout_ends_stream() {
    let mock = start_default_mock().await;
    let mut cfg = AppCfg::new(mock.base.clone(), "model-1".to_string());
    cfg.stream_idle_timeout = Duration::from_millis(400);
    cfg.chat_header_timeout = Duration::from_millis(400);
    cfg.chat_rate_limit = 100;
    let cfg_arc = Arc::new(cfg);
    lock(&cfg_arc.sessions).insert(
        "tok-stream".to_string(),
        cowabunga_ui::server::Session {
            api_key: "user-a-key".to_string(),
            expires_at: tokio::time::Instant::now() + Duration::from_secs(3600),
        },
    );
    let router = build_router(cfg_arc);
    let (ui_base, ui_task) = spawn_server(router).await;
    let cookie = format!("{}=tok-stream", SESSION_COOKIE);
    let client = reqwest::Client::new();

    // 1. Downstream disconnect during upstream stall closes the upstream body promptly.
    mock.shared.drop_flag.store(false, Ordering::SeqCst);
    let resp = client
        .post(format!("{}/ui-api/chat", ui_base))
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .json(&json!({"model": "stall-stream", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut byte_stream = resp.bytes_stream();
    let first = tokio::time::timeout(Duration::from_secs(3), byte_stream.next())
        .await
        .expect("first SSE chunk timed out")
        .expect("stream ended early")
        .expect("chunk error");
    assert!(String::from_utf8_lossy(&first).contains("partial-piece"));
    drop(byte_stream);

    tokio::time::timeout(Duration::from_secs(5), async {
        while !mock.shared.drop_flag.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("upstream body was not dropped after downstream disconnect");

    // 2. Mid-stream idle stall emits SSE error frame and terminates without [DONE].
    let r2 = client
        .post(format!("{}/ui-api/chat", ui_base))
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .json(&json!({"model": "idle-then-stall", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let body2 = tokio::time::timeout(Duration::from_secs(5), r2.text())
        .await
        .expect("idle timeout did not terminate stream")
        .unwrap();
    assert!(body2.contains("\"tick\""));
    assert!(body2.contains("idle timeout"));
    assert!(!body2.contains("[DONE]"));

    // 3. Header acquisition timeout returns bounded 504 JSON error without URL leak.
    let start = tokio::time::Instant::now();
    let r3 = client
        .post(format!("{}/ui-api/chat", ui_base))
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .json(&json!({"model": "stall-headers", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::GATEWAY_TIMEOUT);
    assert!(start.elapsed() < Duration::from_secs(3));
    let text3 = r3.text().await.unwrap();
    assert!(!text3.contains(&mock.base));

    ui_task.abort();
}

#[tokio::test]
async fn model_proxy_passes_through_upstream_401_with_clean_json() {
    let mock = start_default_mock().await;
    let router = build_router(make_cfg(&mock.base));
    let r = router
        .oneshot(
            req_builder("GET", "/ui-api/models")
                .header(header::AUTHORIZATION, "Bearer user-a-key-wrong")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let v = body_json(r).await;
    assert!(v["error"]["message"].is_string());
}

async fn spawn_server_connect_info(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (format!("http://{}", addr), handle)
}

fn client_from_local_ip(local: &str) -> reqwest::Client {
    reqwest::Client::builder()
        .local_address(IpAddr::from_str(local).unwrap())
        .pool_max_idle_per_host(4)
        .build()
        .unwrap()
}

async fn post_login_http(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    xff: Option<&str>,
) -> StatusCode {
    let mut b = client
        .post(format!("{base}/login"))
        .json(&json!({"api_key": key}));
    if let Some(h) = xff {
        b = b.header("x-forwarded-for", h);
    }
    b.send().await.unwrap().status()
}

#[tokio::test]
async fn real_tcp_login_rate_limits_peer_ip_ignores_spoofed_xff_and_honors_trusted_proxies() {
    let shared = Arc::new(MockShared::new());
    let mock_router = Router::new()
        .route("/openai/v1/models", get(mock_models))
        .with_state(shared.clone());
    let (mock_base, mock_task) = spawn_server(mock_router).await;

    // Scenario 1: rotating untrusted XFF from socket peer 127.0.0.1 shares one peer bucket even across separate clients.
    let mut cfg1 = AppCfg::new(mock_base.clone(), "model-1".to_string());
    cfg1.login_rate_limit = 15;
    let (base1, task1) = spawn_server_connect_info(build_router(Arc::new(cfg1))).await;
    let peer_a = client_from_local_ip("127.0.0.1");
    let peer_b_second_client = client_from_local_ip("127.0.0.1");
    for i in 0..15 {
        let st =
            post_login_http(&peer_a, &base1, "bad-key", Some(&format!("198.51.100.{i}"))).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "attempt {i} must be 401");
    }
    assert_eq!(
        post_login_http(
            &peer_b_second_client,
            &base1,
            "bad-key",
            Some("203.0.113.99")
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS,
        "fresh client from same peer IP 127.0.0.1 is limited despite spoofed XFF of a new IP"
    );
    task1.abort();

    // Scenario 2: XFF is ignored when real socket peer is NOT in trusted_proxies.
    let mut cfg2 = AppCfg::new(mock_base.clone(), "model-1".to_string());
    cfg2.login_rate_limit = 15;
    cfg2.trusted_proxies = cowabunga_ui::server::parse_cidr_list("127.0.0.2/32");
    let (base2, task2) = spawn_server_connect_info(build_router(Arc::new(cfg2))).await;
    let untrusted_client = client_from_local_ip("127.0.0.1");
    for _ in 0..15 {
        assert_eq!(
            post_login_http(&untrusted_client, &base2, "bad-key", Some("203.0.113.10")).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        post_login_http(&untrusted_client, &base2, "bad-key", Some("203.0.113.10")).await,
        StatusCode::TOO_MANY_REQUESTS,
        "untrusted peer cannot spoof a forwarded IP to bypass or pre-fill victim bucket"
    );
    task2.abort();

    // Scenario 3: trusted proxy 127.0.0.1/32 honors rightmost untrusted XFF hop; distinct clients get independent buckets.
    let mut cfg3 = AppCfg::new(mock_base.clone(), "model-1".to_string());
    cfg3.login_rate_limit = 15;
    cfg3.trusted_proxies = cowabunga_ui::server::parse_cidr_list("127.0.0.1/32");
    let (base3, task3) = spawn_server_connect_info(build_router(Arc::new(cfg3))).await;
    let proxy_client = client_from_local_ip("127.0.0.1");
    for i in 0..15 {
        let xff = format!("198.51.100.{i}, 203.0.113.10");
        assert_eq!(
            post_login_http(&proxy_client, &base3, "bad-key", Some(&xff)).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        post_login_http(
            &proxy_client,
            &base3,
            "bad-key",
            Some("198.51.100.250, 203.0.113.10")
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS,
        "rightmost untrusted hop bucket exhausted despite changing leftmost spoof"
    );
    assert_eq!(
        post_login_http(
            &proxy_client,
            &base3,
            "bad-key",
            Some("198.51.100.250, 203.0.113.11")
        )
        .await,
        StatusCode::UNAUTHORIZED,
        "distinct rightmost untrusted forwarded client gets independent bucket"
    );

    task3.abort();
    mock_task.abort();
}

#[tokio::test]
async fn real_tcp_rate_buckets_stay_under_hard_cap_over_20k_spoofed_xff() {
    let shared = Arc::new(MockShared::new());
    let mock_router = Router::new()
        .route("/openai/v1/models", get(mock_models))
        .with_state(shared);
    let (mock_base, mock_task) = spawn_server(mock_router).await;
    let mut cfg = AppCfg::new(mock_base, "model-1".to_string());
    cfg.max_rate_buckets = 128;
    cfg.trusted_proxies = cowabunga_ui::server::parse_cidr_list("127.0.0.1/32");
    cfg.login_rate_limit = 15;
    let cfg = Arc::new(cfg);
    let (base, task) = spawn_server_connect_info(build_router(Arc::clone(&cfg))).await;

    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(8)
        .build()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        for i in 0..20_500usize {
            let xff = format!("10.{}.{}.{i}", (i / 65025) % 250, (i / 255) % 250);
            let _ = client
                .post(format!("{base}/login"))
                .header("x-forwarded-for", xff)
                .json(&json!({"api_key": "bad"}))
                .send()
                .await
                .unwrap()
                .status();
        }
    })
    .await
    .expect("20,500 requests completed in time");
    assert!(
        lock(&cfg.rate_buckets).len() <= 128,
        "rate_buckets length bounded by hard cap"
    );
    task.abort();
    mock_task.abort();
}

#[tokio::test]
async fn concurrent_login_burst_bounded_by_global_login_semaphore() {
    struct LoginLoadState {
        in_flight: AtomicUsize,
        peak: AtomicUsize,
    }
    async fn slow_models(State(st): State<Arc<LoginLoadState>>, headers: HeaderMap) -> Response {
        let now = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        st.peak.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(200)).await;
        st.in_flight.fetch_sub(1, Ordering::SeqCst);
        let _ = headers;
        (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({"error": {"message": "Invalid API key"}})),
        )
            .into_response()
    }
    let st = Arc::new(LoginLoadState {
        in_flight: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
    });
    let mock = Router::new()
        .route("/openai/v1/models", get(slow_models))
        .with_state(st.clone());
    let (mock_base, mock_task) = spawn_server(mock).await;

    let mut cfg = AppCfg::new(mock_base, "model-1".to_string());
    cfg.login_sem = Arc::new(Semaphore::new(4));
    cfg.login_queue_timeout = Duration::from_millis(100);
    cfg.login_rate_limit = 10_000;
    let cfg = Arc::new(cfg);
    let (base, task) = spawn_server_connect_info(build_router(Arc::clone(&cfg))).await;

    let client = reqwest::Client::new();
    let mut handles = Vec::new();
    for _ in 0..20 {
        let c = client.clone();
        let b = base.clone();
        handles.push(tokio::spawn(async move {
            post_login_http(&c, &b, "bad-key", Some("1.2.3.4")).await
        }));
    }
    let mut statuses = Vec::new();
    for h in handles {
        statuses.push(h.await.unwrap());
    }
    let peak = st.peak.load(Ordering::SeqCst);
    assert!(
        peak <= 4,
        "peak concurrent upstream /models checks {peak} <= 4"
    );
    assert!(peak >= 1);
    assert!(
        statuses.iter().any(|s| *s == StatusCode::TOO_MANY_REQUESTS),
        "excess concurrent logins returned 429"
    );
    assert_eq!(
        cfg.login_sem.available_permits(),
        4,
        "all login semaphore permits released"
    );
    task.abort();
    mock_task.abort();
}

#[tokio::test]
async fn chat_limits_follow_api_key_across_sessions_and_bearer_tokens() {
    let mock = start_default_mock().await;

    // Concurrency: per_caller_concurrency = 2 shared across 2 sessions and Bearer of same key.
    let mut cfg = AppCfg::new(mock.base.clone(), "model-1".to_string());
    cfg.per_caller_concurrency = 2;
    cfg.chat_rate_limit = 10_000;
    let cfg = Arc::new(cfg);
    let router = build_router(Arc::clone(&cfg));
    let (_, cookie1, _) = login_and_cookie(&router, "user-a-key").await;
    let (_, cookie2, _) = login_and_cookie(&router, "user-a-key").await;
    assert_ne!(cookie1, cookie2);

    let r1 = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie1),
            json!({"model": "stall-stream", "messages": [{"role": "user", "content": "1"}]}),
        ))
        .await
        .unwrap();
    let r2 = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie2),
            json!({"model": "stall-stream", "messages": [{"role": "user", "content": "2"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r2.status(), StatusCode::OK);

    let third_other_session = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie2),
            json!({"model": "stall-stream", "messages": [{"role": "user", "content": "3"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(third_other_session.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        body_json(third_other_session).await["error"]["code"],
        "concurrency_limit"
    );

    let third_bearer = router.clone().oneshot(
        req_builder("POST", "/ui-api/chat")
            .header(header::AUTHORIZATION, "Bearer user-a-key")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"model": "stall-stream", "messages": [{"role": "user", "content": "3b"}]}).to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(third_bearer.status(), StatusCode::TOO_MANY_REQUESTS);

    let other_key = router.clone().oneshot(
        req_builder("POST", "/ui-api/chat")
            .header(header::AUTHORIZATION, "Bearer user-b-key")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"model": "stall-stream", "messages": [{"role": "user", "content": "b"}]}).to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(
        other_key.status(),
        StatusCode::OK,
        "distinct API key independent concurrency budget"
    );
    drop(r1);
    drop(r2);
    drop(other_key);

    // Rate limit: chat_rate_limit = 3 shared across sessions and Bearer of same key; other key independent.
    let mut rcfg = AppCfg::new(mock.base.clone(), "model-1".to_string());
    rcfg.chat_rate_limit = 3;
    let rcfg = Arc::new(rcfg);
    let rrouter = build_router(rcfg);
    let (_, c1, _) = login_and_cookie(&rrouter, "user-a-key").await;
    let (_, c2, _) = login_and_cookie(&rrouter, "user-a-key").await;

    assert_eq!(
        rrouter
            .clone()
            .oneshot(chat_post(
                Some(&c1),
                json!({"messages": [{"role": "user", "content": "a1"}]})
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        rrouter
            .clone()
            .oneshot(
                req_builder("POST", "/ui-api/chat")
                    .header(header::AUTHORIZATION, "Bearer user-a-key")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"messages": [{"role": "user", "content": "b1"}]}).to_string()
                    ))
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        rrouter
            .clone()
            .oneshot(chat_post(
                Some(&c2),
                json!({"messages": [{"role": "user", "content": "a2"}]})
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let limited = rrouter
        .clone()
        .oneshot(chat_post(
            Some(&c2),
            json!({"messages": [{"role": "user", "content": "a3"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body_json(limited).await["error"]["code"], "rate_limited");
    assert_eq!(
        rrouter
            .clone()
            .oneshot(
                req_builder("POST", "/ui-api/chat")
                    .header(header::AUTHORIZATION, "Bearer user-b-key")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"messages": [{"role": "user", "content": "other"}]}).to_string()
                    ))
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn session_map_global_cap_and_expiry_sweep_via_http_login() {
    let mock = start_default_mock().await;
    let mut cfg = AppCfg::new(mock.base.clone(), "model-1".to_string());
    cfg.max_sessions = 20;
    cfg.max_sessions_per_key = 500;
    cfg.login_rate_limit = 500;
    let cfg = Arc::new(cfg);
    let router = build_router(Arc::clone(&cfg));

    for _ in 0..60 {
        let (st, _, _) = login_and_cookie(&router, "user-a-key").await;
        assert_eq!(st, StatusCode::OK);
        assert!(lock(&cfg.sessions).len() <= 20);
    }
    assert!(lock(&cfg.sessions).len() <= 20);

    // Inject abandoned expired sessions and one active session, then a fresh login sweeps expired entries.
    let now = tokio::time::Instant::now();
    {
        let mut map = lock(&cfg.sessions);
        for i in 0..25 {
            map.insert(
                format!("expired-token-{i}"),
                cowabunga_ui::server::Session {
                    api_key: "old".to_string(),
                    expires_at: now - Duration::from_secs(30),
                },
            );
        }
        map.insert(
            "active-token-keep".to_string(),
            cowabunga_ui::server::Session {
                api_key: "user-b-key".to_string(),
                expires_at: now + Duration::from_secs(cowabunga_ui::server::SESSION_TTL_SECS * 2),
            },
        );
    }
    let (st, _, _) = login_and_cookie(&router, "user-a-key").await;
    assert_eq!(st, StatusCode::OK);
    let map = lock(&cfg.sessions);
    assert!(map.len() <= 20);
    assert!(
        map.keys().all(|k| !k.starts_with("expired-token-")),
        "abandoned expired sessions swept on login insert"
    );
    assert!(map.contains_key("active-token-keep"));
}

#[tokio::test]
async fn stream_options_usage_forwarding_and_top_p_validation() {
    let mock = start_default_mock().await;
    let router = build_router(make_cfg(&mock.base));
    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;

    let r_true = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie),
            json!({
                "messages": [{"role": "user", "content": "usage please"}],
                "stream_options": {"include_usage": true}
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_true.status(), StatusCode::OK);
    let sse_true =
        String::from_utf8(to_bytes(r_true.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert!(
        sse_true.contains("\"prompt_tokens\":10"),
        "client SSE contains usage chunk: {sse_true}"
    );
    assert!(sse_true.contains("[DONE]"));
    assert_eq!(
        lock(&mock.shared.bodies).last().unwrap()["stream_options"]["include_usage"],
        true
    );

    let r_false = router
        .clone()
        .oneshot(chat_post(
            Some(&cookie),
            json!({
                "messages": [{"role": "user", "content": "no usage"}],
                "stream_options": {"include_usage": false}
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_false.status(), StatusCode::OK);
    let sse_false =
        String::from_utf8(to_bytes(r_false.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert_eq!(
        lock(&mock.shared.bodies).last().unwrap()["stream_options"]["include_usage"],
        false
    );
    assert!(
        !sse_false.contains("prompt_tokens"),
        "explicit include_usage false respected, no usage chunk forced"
    );

    let calls_before = mock.shared.calls.load(Ordering::SeqCst);
    for bad_so in [
        json!("not-an-object"),
        json!(123),
        json!({"include_usage": "true"}),
        json!({"include_usage": null}),
    ] {
        let r = router
            .clone()
            .oneshot(chat_post(
                Some(&cookie),
                json!({
                    "messages": [{"role": "user", "content": "bad stream_options"}],
                    "stream_options": bad_so
                }),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let body = body_json(r).await;
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("stream_options")
        );
    }
    for bad_top in [json!(0), json!(-0.5), json!(1.5)] {
        let r = router
            .clone()
            .oneshot(chat_post(
                Some(&cookie),
                json!({
                    "messages": [{"role": "user", "content": "bad top_p"}],
                    "top_p": bad_top
                }),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let body = body_json(r).await;
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("greater than 0")
        );
    }
    assert_eq!(
        mock.shared.calls.load(Ordering::SeqCst),
        calls_before,
        "zero upstream calls for rejected stream_options/top_p"
    );

    for ok_top in [json!(0.01), json!(1)] {
        let r = router
            .clone()
            .oneshot(chat_post(
                Some(&cookie),
                json!({
                    "messages": [{"role": "user", "content": "valid top_p"}],
                    "top_p": ok_top
                }),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn authenticated_index_renders_context_window_data_attribute() {
    let mock = start_default_mock().await;
    let mut cfg = AppCfg::new(mock.base.clone(), "model-1".to_string());
    cfg.context_window = 262_144;
    let router = build_router(Arc::new(cfg));
    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;
    let page = router
        .oneshot(
            req_builder("GET", "/")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(page.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        html.contains("data-context-window=\"262144\""),
        "SSR HTML carries data-context-window: {}",
        &html[..html.len().min(500)]
    );
    assert!(
        html.contains("<script>window.__cbComposerGuard=function(e){e.preventDefault();};"),
        "SSR HTML includes pre-hydration composer submit guard inline script"
    );
    assert!(
        !html.contains("inner_html="),
        "SSR HTML must not leak inner_html attribute"
    );
}

struct KeysMockShared {
    create_calls: AtomicUsize,
    revoke_calls: AtomicUsize,
    bearers: Mutex<Vec<String>>,
    bodies: Mutex<Vec<Value>>,
}

async fn mock_keys_models() -> Response {
    (
        StatusCode::OK,
        axum::Json(json!({"data": [{"id": "model-1"}]})),
    )
        .into_response()
}

async fn mock_keys_list(State(s): State<Arc<KeysMockShared>>, req: Request) -> Response {
    lock(&s.bearers).push(extract_bearer(req.headers()).unwrap_or_default());
    (
        StatusCode::OK,
        axum::Json(json!({"object": "list", "data": [{"id": "key-1", "name": "laptop", "is_active": true, "current": true}]})),
    )
        .into_response()
}

async fn mock_keys_create(State(s): State<Arc<KeysMockShared>>, req: Request) -> Response {
    let bearer = extract_bearer(req.headers()).unwrap_or_default();
    lock(&s.bearers).push(bearer);
    let b = to_bytes(req.into_body(), 65536).await.unwrap();
    let val: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    lock(&s.bodies).push(val);
    s.create_calls.fetch_add(1, Ordering::SeqCst);
    if name == "conflict-me" {
        return (
            StatusCode::CONFLICT,
            axum::Json(json!({"error": {"message": "Key conflict at http://internal:8080/keys", "type": "invalid_request_error"}})),
        )
            .into_response();
    }
    (
        StatusCode::CREATED,
        axum::Json(
            json!({"id": "key-new", "object": "api_key", "name": name, "key": "cb-mocked-secret"}),
        ),
    )
        .into_response()
}

async fn mock_keys_revoke(State(s): State<Arc<KeysMockShared>>, req: Request) -> Response {
    lock(&s.bearers).push(extract_bearer(req.headers()).unwrap_or_default());
    s.revoke_calls.fetch_add(1, Ordering::SeqCst);
    (
        StatusCode::OK,
        axum::Json(json!({"id": "key-new", "object": "api_key.deleted", "deleted": true})),
    )
        .into_response()
}

async fn start_keys_mock() -> (MockHandle, Arc<KeysMockShared>) {
    let shared = Arc::new(KeysMockShared {
        create_calls: AtomicUsize::new(0),
        revoke_calls: AtomicUsize::new(0),
        bearers: Mutex::new(Vec::new()),
        bodies: Mutex::new(Vec::new()),
    });
    let router = Router::new()
        .route("/openai/v1/models", get(mock_keys_models))
        .route(
            "/openai/v1/keys",
            get(mock_keys_list).post(mock_keys_create),
        )
        .route(
            "/openai/v1/keys/{id}",
            axum::routing::delete(mock_keys_revoke),
        )
        .with_state(shared.clone());
    let (base, task) = spawn_server(router).await;
    (
        MockHandle {
            base,
            shared: Arc::new(MockShared::new()),
            task,
        },
        shared,
    )
}

#[tokio::test]
async fn ui_keys_proxy_auth_csrf_validation_forwarding_and_errors() {
    let (mock, shared) = start_keys_mock().await;
    let router = build_router(make_cfg(&mock.base));

    let unauth = router
        .clone()
        .oneshot(
            req_builder("GET", "/ui-api/keys")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let unauth_post = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/keys")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"name":"x"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_post.status(), StatusCode::UNAUTHORIZED);

    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;
    assert!(cookie.starts_with("cb_session="));

    let list = router
        .clone()
        .oneshot(
            req_builder("GET", "/ui-api/keys")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(
        list.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let list_body = body_json(list).await;
    assert_eq!(list_body["data"][0]["id"], "key-1");
    assert_eq!(
        lock(&shared.bearers).last().map(String::as_str),
        Some("good-key")
    );

    let csrf = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/keys")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, "http://evil.example")
                .body(Body::from(r#"{"name":"csrf"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(csrf.status(), StatusCode::FORBIDDEN);
    assert_eq!(shared.create_calls.load(Ordering::SeqCst), 0);

    for bad in [
        json!({"name": ""}),
        json!({"name": "a".repeat(65)}),
        json!({"name": "bad\tname"}),
        json!({}),
    ] {
        let r = router
            .clone()
            .oneshot(
                req_builder("POST", "/ui-api/keys")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ORIGIN, "http://localhost:3000")
                    .body(Body::from(bad.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        shared.create_calls.load(Ordering::SeqCst),
        0,
        "invalid names never reach upstream"
    );

    let ok = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/keys")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, "http://localhost:3000")
                .body(Body::from(json!({"name": "  my-laptop  "}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::CREATED);
    assert_eq!(body_json(ok).await["key"], "cb-mocked-secret");
    assert_eq!(lock(&shared.bodies).last().unwrap()["name"], "my-laptop");
    assert_eq!(shared.create_calls.load(Ordering::SeqCst), 1);

    let conflict = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/keys")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, "http://localhost:3000")
                .body(Body::from(json!({"name": "conflict-me"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let raw_conflict = String::from_utf8(
        to_bytes(conflict.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        !raw_conflict.contains("http://internal"),
        "internal upstream URL must be redacted"
    );

    let direct = router
        .clone()
        .oneshot(
            req_builder("GET", "/ui-api/keys")
                .header(header::AUTHORIZATION, "Bearer bearer-direct-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(direct.status(), StatusCode::OK);
    assert_eq!(
        lock(&shared.bearers).last().map(String::as_str),
        Some("bearer-direct-token")
    );

    let del = router
        .clone()
        .oneshot(
            req_builder("DELETE", "/ui-api/keys/key-new")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://localhost:3000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    assert_eq!(body_json(del).await["deleted"], true);
    assert_eq!(shared.revoke_calls.load(Ordering::SeqCst), 1);

    let bad_id = router
        .clone()
        .oneshot(
            req_builder("DELETE", "/ui-api/keys/bad%20id")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://localhost:3000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_id.status(), StatusCode::BAD_REQUEST);
    assert_eq!(shared.revoke_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn templates_include_zen_preferences_keys_dialogs_and_copyright() {
    let mock = start_default_mock().await;
    let router = build_router(make_cfg(&mock.base));

    let login_html = String::from_utf8(
        to_bytes(
            router
                .clone()
                .oneshot(req_builder("GET", "/login").body(Body::empty()).unwrap())
                .await
                .unwrap()
                .into_body(),
            1024 * 1024,
        )
        .await
        .unwrap()
        .to_vec(),
    )
    .unwrap();
    assert!(login_html.contains("<footer class=\"login-footer\">© 2026 CowauingaAI</footer>"));

    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;
    let html = String::from_utf8(
        to_bytes(
            router
                .oneshot(
                    req_builder("GET", "/")
                        .header(header::COOKIE, cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .into_body(),
            1024 * 1024,
        )
        .await
        .unwrap()
        .to_vec(),
    )
    .unwrap();
    for marker in [
        "id=\"preferences-dialog\"",
        "id=\"api-keys-dialog\"",
        "id=\"zen-toggle\"",
        "id=\"zen-exit\"",
        "id=\"preferences-btn\"",
        "id=\"api-keys-btn\"",
        "id=\"new-key-name\"",
        "id=\"create-key-form\"",
        "© 2026 CowauingaAI",
        "2026 CowauingaAI",
    ] {
        assert!(html.contains(marker), "missing template marker {marker}");
    }
    assert!(html.contains("class=\"product-copyright\""));
}

#[test]
fn allowlist_accepts_top_k_penalties_seed_stop_and_rejects_out_of_range() {
    let base = |extra: Value| {
        let mut o =
            json!({"model": "m", "messages": [{"role": "user", "content": "hi"}], "stream": true})
                .as_object()
                .unwrap()
                .clone();
        for (k, v) in extra.as_object().unwrap() {
            o.insert(k.clone(), v.clone());
        }
        Value::Object(o)
    };

    let ok = build_allowlisted_payload(
        &base(json!({
          "top_k": 0,
          "frequency_penalty": 0.5,
          "presence_penalty": -1.25,
          "seed": 12345,
          "stop": ["END", "###"]
        })),
        "m",
        100,
        32000,
        128000,
        32768,
        4096,
    )
    .expect("valid sampling extras allowed");
    assert_eq!(ok["top_k"], 0);
    assert_eq!(ok["frequency_penalty"], 0.5);
    assert_eq!(ok["presence_penalty"], -1.25);
    assert_eq!(ok["seed"], 12345);
    assert_eq!(ok["stop"], json!(["END", "###"]));

    let single_stop = build_allowlisted_payload(
        &base(json!({"stop": "DONE"})),
        "m",
        100,
        32000,
        128000,
        32768,
        4096,
    )
    .unwrap();
    assert_eq!(single_stop["stop"], json!(["DONE"]));

    for bad in [
        json!({"top_k": -1}),
        json!({"top_k": 201}),
        json!({"top_k": 1.5}),
        json!({"top_k": "20"}),
        json!({"frequency_penalty": 2.1}),
        json!({"presence_penalty": -3}),
        json!({"seed": -1}),
        json!({"seed": 4294967296u64}),
        json!({"stop": []}),
        json!({"stop": ["a", "b", "c", "d", "e"]}),
        json!({"stop": [123]}),
        json!({"stop": [""]}),
        json!({"stop": ["x".repeat(300)]}),
    ] {
        assert!(
            build_allowlisted_payload(&base(bad.clone()), "m", 100, 32000, 128000, 32768, 4096)
                .is_err(),
            "expected rejection for {bad}"
        );
    }
}

struct Pack2MockShared {
    calls: AtomicUsize,
    public_calls: AtomicUsize,
    routes: Mutex<Vec<String>>,
    bearers: Mutex<Vec<Option<String>>>,
    bodies: Mutex<Vec<Value>>,
    base: Mutex<String>,
}

async fn p2_record(shared: &Pack2MockShared, req: Request, method: &str, path: &str) -> Value {
    shared.calls.fetch_add(1, Ordering::SeqCst);
    lock(&shared.routes).push(format!("{} {}", method, path));
    let bearer = extract_bearer(req.headers());
    lock(&shared.bearers).push(bearer);
    let bytes = to_bytes(req.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    lock(&shared.bodies).push(val.clone());
    val
}

async fn p2_chats(State(s): State<Arc<Pack2MockShared>>, req: Request) -> Response {
    p2_record(&s, req, "GET", "/api/v1/chats").await;
    axum::Json(json!({"threads": [{"id": "t1", "updatedAt": 100}]})).into_response()
}

async fn p2_sync(State(s): State<Arc<Pack2MockShared>>, req: Request) -> Response {
    let val = p2_record(&s, req, "POST", "/api/v1/chats/sync").await;
    if val.get("trigger_error").and_then(Value::as_bool) == Some(true) {
        let base = lock(&s.base).clone();
        return (
            StatusCode::CONFLICT,
            axum::Json(json!({
                "error": {"message": format!("conflict connecting to {} database", base), "type": "conflict_error"}
            })),
        )
            .into_response();
    }
    axum::Json(json!({"threads": val.get("threads").cloned().unwrap_or(json!([]))})).into_response()
}

async fn p2_chat_delete(
    State(s): State<Arc<Pack2MockShared>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    req: Request,
) -> Response {
    p2_record(&s, req, "DELETE", &format!("/api/v1/chats/{id}")).await;
    if id == "plainjson" {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from("not json"))
            .unwrap();
    }
    axum::Json(json!({"id": id, "deleted": true})).into_response()
}

async fn p2_shares_get(State(s): State<Arc<Pack2MockShared>>, req: Request) -> Response {
    p2_record(&s, req, "GET", "/api/v1/shares").await;
    axum::Json(json!({"shares": [{"id": "share-1", "title": "Shared plan", "created_at": 1, "is_active": true}]}))
        .into_response()
}

async fn p2_shares_post(State(s): State<Arc<Pack2MockShared>>, req: Request) -> Response {
    p2_record(&s, req, "POST", "/api/v1/shares").await;
    (
        StatusCode::CREATED,
        axum::Json(json!({
            "id": "share-new",
            "token": "a".repeat(32),
            "path": format!("/shared/{}", "a".repeat(32)),
            "title": "Shared plan",
            "created_at": 1234
        })),
    )
        .into_response()
}

async fn p2_share_delete(
    State(s): State<Arc<Pack2MockShared>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    req: Request,
) -> Response {
    p2_record(&s, req, "DELETE", &format!("/api/v1/shares/{id}")).await;
    axum::Json(json!({"id": id, "deleted": true})).into_response()
}

async fn p2_public_share(
    State(s): State<Arc<Pack2MockShared>>,
    axum::extract::Path(token): axum::extract::Path<String>,
    req: Request,
) -> Response {
    s.calls.fetch_add(1, Ordering::SeqCst);
    s.public_calls.fetch_add(1, Ordering::SeqCst);
    lock(&s.bearers).push(extract_bearer(req.headers()));
    if token == "c".repeat(32) {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(json!({"error": {"message": "Shared chat was not found or has been revoked", "type": "not_found_error"}})),
        )
            .into_response();
    }
    if token == "d".repeat(32) {
        return (
            StatusCode::OK,
            axum::Json(json!({
                "title": "<script>alert(1)</script> & \"q\" 'a'",
                "model": "<img src=x onerror=alert(2)>",
                "systemPrompt": "<b>sys</b>",
                "messages": [
                    {"role": "user", "content": "<script>window.pwned=1</script>\nsecond line"},
                    {"role": "assistant", "content": "ok <img src=y onerror=alert(3)>", "reasoning": "<script>think()</script>"}
                ],
                "created_at": 123,
                "shared": true
            })),
        )
            .into_response();
    }
    axum::Json(json!({
        "title": "Shared plan",
        "model": "model-1",
        "systemPrompt": "",
        "messages": [
            {"role": "user", "content": "hello\nworld"},
            {"role": "assistant", "content": "hi there", "reasoning": "let me think"}
        ],
        "created_at": 123,
        "shared": true
    }))
    .into_response()
}

async fn p2_files_get(State(s): State<Arc<Pack2MockShared>>, req: Request) -> Response {
    p2_record(&s, req, "GET", "/api/v1/files").await;
    axum::Json(json!({"data": [{"id": "doc-1", "name": "notes.txt", "size_bytes": 12, "chunk_count": 1, "created_at": 1}]}))
        .into_response()
}

async fn p2_files_post(State(s): State<Arc<Pack2MockShared>>, req: Request) -> Response {
    let val = p2_record(&s, req, "POST", "/api/v1/files").await;
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    (
        StatusCode::CREATED,
        axum::Json(json!({"id": "doc-new", "name": name, "size_bytes": 12, "chunk_count": 1, "created_at": 2})),
    )
        .into_response()
}

async fn p2_file_delete(
    State(s): State<Arc<Pack2MockShared>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    req: Request,
) -> Response {
    p2_record(&s, req, "DELETE", &format!("/api/v1/files/{id}")).await;
    axum::Json(json!({"id": id, "deleted": true})).into_response()
}

async fn p2_rag(State(s): State<Arc<Pack2MockShared>>, req: Request) -> Response {
    p2_record(&s, req, "POST", "/api/v1/rag/query").await;
    axum::Json(json!({"results": [], "method": "bm25", "doc_count": 1})).into_response()
}

async fn p2_web_search(State(s): State<Arc<Pack2MockShared>>, req: Request) -> Response {
    p2_record(&s, req, "POST", "/api/v1/tools/web_search").await;
    axum::Json(json!({
        "results": [{"title": "Example", "url": "https://example.com", "content": "snippet"}],
        "engine": "searxng"
    }))
    .into_response()
}

async fn start_pack2_mock() -> (MockHandle, Arc<Pack2MockShared>) {
    let shared = Arc::new(Pack2MockShared {
        calls: AtomicUsize::new(0),
        public_calls: AtomicUsize::new(0),
        routes: Mutex::new(Vec::new()),
        bearers: Mutex::new(Vec::new()),
        bodies: Mutex::new(Vec::new()),
        base: Mutex::new(String::new()),
    });
    let router = Router::new()
        .route("/openai/v1/models", get(mock_keys_models))
        .route("/api/v1/chats", get(p2_chats))
        .route("/api/v1/chats/sync", post(p2_sync))
        .route("/api/v1/chats/{id}", axum::routing::delete(p2_chat_delete))
        .route("/api/v1/shares", get(p2_shares_get).post(p2_shares_post))
        .route("/api/v1/shares/public/{token}", get(p2_public_share))
        .route(
            "/api/v1/shares/{id}",
            axum::routing::delete(p2_share_delete),
        )
        .route("/api/v1/files", get(p2_files_get).post(p2_files_post))
        .route("/api/v1/files/{id}", axum::routing::delete(p2_file_delete))
        .route("/api/v1/rag/query", post(p2_rag))
        .route("/api/v1/tools/web_search", post(p2_web_search))
        .with_state(shared.clone());
    let (base, task) = spawn_server(router).await;
    *lock(&shared.base) = base.clone();
    (
        MockHandle {
            base,
            shared: Arc::new(MockShared::new()),
            task,
        },
        shared,
    )
}

async fn p2_json_req(
    router: &Router,
    cookie: Option<&str>,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> Response {
    let mut b = req_builder(method, uri).header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b
            .header(header::COOKIE, c)
            .header(header::ORIGIN, "http://localhost:3000");
    }
    let body_bytes = body
        .map(|v| Body::from(v.to_string()))
        .unwrap_or_else(Body::empty);
    router
        .clone()
        .oneshot(b.body(body_bytes).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn pack2_proxies_enforce_auth_csrf_and_forward_caller_bearer() {
    let (mock, shared) = start_pack2_mock().await;
    let router = build_router(make_cfg(&mock.base));

    let protected = [
        ("GET", "/ui-api/chats"),
        ("POST", "/ui-api/chats/sync"),
        ("DELETE", "/ui-api/chats/t1"),
        ("GET", "/ui-api/shares"),
        ("POST", "/ui-api/shares"),
        ("DELETE", "/ui-api/shares/share-1"),
        ("GET", "/ui-api/files"),
        ("POST", "/ui-api/files"),
        ("DELETE", "/ui-api/files/doc-1"),
        ("POST", "/ui-api/rag/query"),
        ("POST", "/ui-api/tools/web_search"),
    ];
    for (method, uri) in protected {
        let r = p2_json_req(&router, None, method, uri, Some(json!({}))).await;
        assert_eq!(
            r.status(),
            StatusCode::UNAUTHORIZED,
            "unauth {} {}",
            method,
            uri
        );
    }
    assert_eq!(
        shared.calls.load(Ordering::SeqCst),
        0,
        "unauthenticated requests make zero upstream calls"
    );

    let (_, cookie, _) = login_and_cookie(&router, "user-a-key").await;
    assert!(cookie.starts_with("cb_session="));

    let state_changes = [
        ("POST", "/ui-api/chats/sync"),
        ("DELETE", "/ui-api/chats/t1"),
        ("POST", "/ui-api/shares"),
        ("DELETE", "/ui-api/shares/share-1"),
        ("POST", "/ui-api/files"),
        ("DELETE", "/ui-api/files/doc-1"),
        ("POST", "/ui-api/rag/query"),
        ("POST", "/ui-api/tools/web_search"),
    ];
    for (method, uri) in state_changes {
        for hdr in [
            ("origin", "http://evil.example"),
            ("sec-fetch-site", "cross-site"),
        ] {
            let mut b = req_builder(method, uri)
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header(hdr.0, hdr.1);
            b = b.header(header::HOST, "localhost:3000");
            let r = router
                .clone()
                .oneshot(b.body(Body::from("{}")).unwrap())
                .await
                .unwrap();
            assert_eq!(
                r.status(),
                StatusCode::FORBIDDEN,
                "CSRF rejected for {} {} via {}",
                method,
                uri,
                hdr.0
            );
        }
    }
    assert_eq!(
        shared.calls.load(Ordering::SeqCst),
        0,
        "CSRF rejected requests make zero upstream calls"
    );

    let list = p2_json_req(&router, Some(&cookie), "GET", "/ui-api/chats", None).await;
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(
        list.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(body_json(list).await["threads"][0]["id"], "t1");

    let sync_body = json!({"threads": [{"id": "t1", "updatedAt": 101}], "deletedIds": ["old-1"]});
    let sync = p2_json_req(
        &router,
        Some(&cookie),
        "POST",
        "/ui-api/chats/sync",
        Some(sync_body),
    )
    .await;
    assert_eq!(sync.status(), StatusCode::OK);
    assert_eq!(body_json(sync).await["threads"][0]["updatedAt"], 101);

    let del_c = p2_json_req(&router, Some(&cookie), "DELETE", "/ui-api/chats/t1", None).await;
    assert_eq!(del_c.status(), StatusCode::OK);
    assert_eq!(body_json(del_c).await["deleted"], true);

    let shares_list = p2_json_req(&router, Some(&cookie), "GET", "/ui-api/shares", None).await;
    assert_eq!(shares_list.status(), StatusCode::OK);
    assert_eq!(body_json(shares_list).await["shares"][0]["id"], "share-1");

    let created_share = p2_json_req(
        &router,
        Some(&cookie),
        "POST",
        "/ui-api/shares",
        Some(json!({"thread": {"id": "t1", "title": "T", "messages": [{"role": "user", "content": "hi"}]}})),
    )
    .await;
    assert_eq!(created_share.status(), StatusCode::CREATED);
    assert_eq!(body_json(created_share).await["id"], "share-new");

    let del_s = p2_json_req(
        &router,
        Some(&cookie),
        "DELETE",
        "/ui-api/shares/share-1",
        None,
    )
    .await;
    assert_eq!(del_s.status(), StatusCode::OK);

    let files_list = p2_json_req(&router, Some(&cookie), "GET", "/ui-api/files", None).await;
    assert_eq!(files_list.status(), StatusCode::OK);
    assert_eq!(body_json(files_list).await["data"][0]["id"], "doc-1");

    let up_file = p2_json_req(
        &router,
        Some(&cookie),
        "POST",
        "/ui-api/files",
        Some(json!({"name": "notes.txt", "content_text": "hello world\n"})),
    )
    .await;
    assert_eq!(up_file.status(), StatusCode::CREATED);
    assert_eq!(body_json(up_file).await["id"], "doc-new");

    let del_f = p2_json_req(
        &router,
        Some(&cookie),
        "DELETE",
        "/ui-api/files/doc-1",
        None,
    )
    .await;
    assert_eq!(del_f.status(), StatusCode::OK);

    let rag = p2_json_req(
        &router,
        Some(&cookie),
        "POST",
        "/ui-api/rag/query",
        Some(json!({"query": "hello", "top_k": 4, "doc_ids": ["doc-1"]})),
    )
    .await;
    assert_eq!(rag.status(), StatusCode::OK);
    assert_eq!(body_json(rag).await["method"], "bm25");

    let ws = p2_json_req(
        &router,
        Some(&cookie),
        "POST",
        "/ui-api/tools/web_search",
        Some(json!({"query": "rust news", "max_results": 3})),
    )
    .await;
    assert_eq!(ws.status(), StatusCode::OK);
    assert_eq!(body_json(ws).await["engine"], "searxng");

    {
        let bearers = lock(&shared.bearers);
        assert!(bearers.len() >= 11);
        for b in bearers.iter() {
            assert_eq!(
                b.as_deref(),
                Some("user-a-key"),
                "session API key forwarded upstream"
            );
        }
    }

    let direct = router
        .clone()
        .oneshot(
            req_builder("GET", "/ui-api/chats")
                .header(header::AUTHORIZATION, "Bearer bearer-direct-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(direct.status(), StatusCode::OK);
    assert_eq!(
        lock(&shared.bearers).last().and_then(|b| b.as_deref()),
        Some("bearer-direct-token")
    );

    let thread_body = lock(&shared.bodies)[1].clone();
    assert_eq!(
        thread_body,
        json!({"threads": [{"id": "t1", "updatedAt": 101}], "deletedIds": ["old-1"]})
    );
}

#[tokio::test]
async fn pack2_proxies_local_validation_and_upstream_error_passthrough() {
    let (mock, shared) = start_pack2_mock().await;
    let router = build_router(make_cfg(&mock.base));
    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;

    for (uri, method) in [
        ("/ui-api/chats/bad%20id", "DELETE"),
        ("/ui-api/shares/bad$id", "DELETE"),
        ("/ui-api/files/bad%20id", "DELETE"),
    ] {
        let r = p2_json_req(&router, Some(&cookie), method, uri, None).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "bad id {}", uri);
    }
    let long_id = "a".repeat(81);
    for base_uri in ["/ui-api/chats/", "/ui-api/shares/", "/ui-api/files/"] {
        let r = p2_json_req(
            &router,
            Some(&cookie),
            "DELETE",
            &format!("{}{}", base_uri, long_id),
            None,
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    for bad in [
        json!({"name": "", "content_text": "hello"}),
        json!({"name": "   ", "content_text": "hello"}),
        json!({"name": "a".repeat(121), "content_text": "hello"}),
        json!({"name": "ok.txt", "content_text": ""}),
        json!({"name": "ok.txt"}),
        json!({"content_text": "hello"}),
        json!({"name": 42, "content_text": "hello"}),
        json!({"name": "ok.txt", "content_text": "a".repeat(200_001)}),
    ] {
        let r = p2_json_req(&router, Some(&cookie), "POST", "/ui-api/files", Some(bad)).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    for bad in [
        json!({}),
        json!({"query": ""}),
        json!({"query": "a".repeat(4001)}),
        json!({"query": "hi", "top_k": 0}),
        json!({"query": "hi", "top_k": 11}),
        json!({"query": "hi", "doc_ids": ["bad id"]}),
        json!({"query": "hi", "doc_ids": vec!["d1"; 51]}),
    ] {
        let r = p2_json_req(
            &router,
            Some(&cookie),
            "POST",
            "/ui-api/rag/query",
            Some(bad),
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    for bad in [
        json!({"query": ""}),
        json!({"query": "a".repeat(401)}),
        json!({"query": "bad\nquery"}),
        json!({"query": "ok", "max_results": 0}),
        json!({"query": "ok", "max_results": 9}),
    ] {
        let r = p2_json_req(
            &router,
            Some(&cookie),
            "POST",
            "/ui-api/tools/web_search",
            Some(bad),
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    assert_eq!(
        shared.calls.load(Ordering::SeqCst),
        0,
        "all invalid local inputs rejected before upstream"
    );

    let exact_ok_file = p2_json_req(
        &router,
        Some(&cookie),
        "POST",
        "/ui-api/files",
        Some(json!({"name": "a".repeat(120), "content_text": "b".repeat(200_000)})),
    )
    .await;
    assert_eq!(exact_ok_file.status(), StatusCode::CREATED);
    assert_eq!(shared.calls.load(Ordering::SeqCst), 1);

    let big_sync = format!("{{\"pad\":\"{}\"}}", "x".repeat(4 * 1024 * 1024)).into_bytes();
    let r_big_sync = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/chats/sync")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(big_sync))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_big_sync.status(), StatusCode::BAD_REQUEST);

    let big_share = format!(
        "{{\"thread\":{{\"pad\":\"{}\"}}}}",
        "x".repeat(3 * 1024 * 1024)
    )
    .into_bytes();
    let r_big_share = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/shares")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(big_share))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_big_share.status(), StatusCode::BAD_REQUEST);

    let no_thread = p2_json_req(
        &router,
        Some(&cookie),
        "POST",
        "/ui-api/shares",
        Some(json!({})),
    )
    .await;
    assert_eq!(no_thread.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        shared.calls.load(Ordering::SeqCst),
        1,
        "oversized or malformed bodies rejected locally"
    );

    let conflict = p2_json_req(
        &router,
        Some(&cookie),
        "POST",
        "/ui-api/chats/sync",
        Some(json!({"trigger_error": true})),
    )
    .await;
    assert_eq!(
        conflict.status(),
        StatusCode::CONFLICT,
        "upstream non-2xx status passed through"
    );
    let c_text = String::from_utf8(
        to_bytes(conflict.into_body(), 65536)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(c_text.contains("\"error\"") && c_text.contains("\"message\""));
    assert!(
        !c_text.contains(&mock.base) && !c_text.contains("http://"),
        "internal URL scrubbed: {c_text}"
    );

    let bad_json_ok_status = p2_json_req(
        &router,
        Some(&cookie),
        "DELETE",
        "/ui-api/chats/plainjson",
        None,
    )
    .await;
    assert_eq!(
        bad_json_ok_status.status(),
        StatusCode::BAD_GATEWAY,
        "2xx non-JSON upstream response becomes 502"
    );
}

#[tokio::test]
async fn web_search_rate_limit_30_per_caller() {
    let (mock, shared) = start_pack2_mock().await;
    let router = build_router(make_cfg(&mock.base));
    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;

    for i in 0..30 {
        let r = p2_json_req(
            &router,
            Some(&cookie),
            "POST",
            "/ui-api/tools/web_search",
            Some(json!({"query": format!("query {i}")})),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK, "request {i} within limit");
    }
    let r31 = p2_json_req(
        &router,
        Some(&cookie),
        "POST",
        "/ui-api/tools/web_search",
        Some(json!({"query": "one too many"})),
    )
    .await;
    assert_eq!(r31.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(shared.calls.load(Ordering::SeqCst), 30);

    // Another caller key has its own bucket.
    let other = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/tools/web_search")
                .header(header::AUTHORIZATION, "Bearer user-b-key")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"query": "other"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(other.status(), StatusCode::OK);
}

#[tokio::test]
async fn public_share_routes_no_login_no_auth_header_xss_safe_and_404() {
    let (mock, shared) = start_pack2_mock().await;
    let router = build_router(make_cfg(&mock.base));
    let token = "a".repeat(32);

    let r_json = router
        .clone()
        .oneshot(
            req_builder("GET", &format!("/ui-api/public-shares/{token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_json.status(), StatusCode::OK);
    assert_eq!(
        r_json
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let jv = body_json(r_json).await;
    assert_eq!(jv["title"], "Shared plan");
    assert_eq!(jv["shared"], true);

    let page = router
        .clone()
        .oneshot(
            req_builder("GET", &format!("/shared/{token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert!(
        page.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert_eq!(
        page.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let html = String::from_utf8(
        to_bytes(page.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains("<link rel=\"stylesheet\" href=\"/style.css\">"));
    assert!(html.contains("<title>Shared plan - CowabungaAI</title>"));
    assert!(html.contains("<div class=\"share-msg user\">"));
    assert!(html.contains("<div class=\"share-msg assistant\">"));
    assert!(html.contains("hello\nworld"));
    assert!(html.contains("<details class=\"thinking\"><summary>Thinking</summary>"));
    assert!(html.contains("<footer class=\"share-footer\">© 2026 CowauingaAI</footer>"));
    assert!(html.contains("<a class=\"share-open-link\" href=\"/\">Open CowabungaAI</a>"));
    assert!(!html.contains(&mock.base));

    {
        let bearers = lock(&shared.bearers);
        assert_eq!(bearers.len(), 2);
        assert_eq!(
            bearers[0], None,
            "public JSON proxy sends no Authorization header upstream"
        );
        assert_eq!(
            bearers[1], None,
            "public page sends no Authorization header upstream"
        );
    }

    let xss_token = "d".repeat(32);
    let xss_page = router
        .clone()
        .oneshot(
            req_builder("GET", &format!("/shared/{xss_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(xss_page.status(), StatusCode::OK);
    let xhtml = String::from_utf8(
        to_bytes(xss_page.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    for raw_payload in [
        "<script>alert(1)</script>",
        "<script>window.pwned=1</script>",
        "<script>think()</script>",
        "<b>sys</b>",
        "<img src=x onerror=alert(2)>",
    ] {
        assert!(
            !xhtml.contains(raw_payload),
            "unescaped HTML leaked: {raw_payload}"
        );
    }
    assert!(xhtml.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(xhtml.contains("&amp; &quot;q&quot; &#39;a&#39;"));
    assert!(xhtml.contains("&lt;b&gt;sys&lt;/b&gt;"));
    assert!(xhtml.contains("window.pwned=1"));

    let missing = "c".repeat(32);
    let r_miss_json = router
        .clone()
        .oneshot(
            req_builder("GET", &format!("/ui-api/public-shares/{missing}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_miss_json.status(), StatusCode::NOT_FOUND);
    assert!(body_json(r_miss_json).await.get("error").is_some());

    let r_miss_html = router
        .clone()
        .oneshot(
            req_builder("GET", &format!("/shared/{missing}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_miss_html.status(), StatusCode::NOT_FOUND);
    let mhtml = String::from_utf8(
        to_bytes(r_miss_html.into_body(), 65536)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(mhtml.contains("status 404"));
    assert!(mhtml.contains("href=\"/\""));

    let pub_before = shared.public_calls.load(Ordering::SeqCst);
    for bad_tok in [
        "short",
        "bad-token-123456789",
        &"a".repeat(65),
        &"a".repeat(15),
    ] {
        let r1 = router
            .clone()
            .oneshot(
                req_builder("GET", &format!("/ui-api/public-shares/{bad_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            r1.status(),
            StatusCode::NOT_FOUND,
            "invalid token {bad_tok}"
        );
        let r2 = router
            .clone()
            .oneshot(
                req_builder("GET", &format!("/shared/{bad_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r2.status(), StatusCode::NOT_FOUND);
    }
    assert_eq!(
        shared.public_calls.load(Ordering::SeqCst),
        pub_before,
        "invalid token format never hits upstream public endpoint"
    );

    let bad_host = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri(format!("/shared/{token}"))
                .header(header::HOST, "evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        bad_host.status(),
        StatusCode::FORBIDDEN,
        "security_mw Host check applies to /shared"
    );
}

#[tokio::test]
async fn public_share_per_ip_rate_limit_60_per_minute() {
    let (mock, _shared) = start_pack2_mock().await;
    let router = build_router(make_cfg(&mock.base));
    let token = "a".repeat(32);
    for i in 0..60 {
        let r = router
            .clone()
            .oneshot(
                req_builder("GET", &format!("/ui-api/public-shares/{token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "request {i}");
    }
    let r61 = router
        .clone()
        .oneshot(
            req_builder("GET", &format!("/shared/{token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r61.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[test]
fn allowlist_tools_tool_calls_multimodal_and_text_budget_rules() {
    let call_ok =
        |body: Value| build_allowlisted_payload(&body, "def", 100, 32_000, 128_000, 32_768, 4096);

    let full = call_ok(json!({
        "model": "vision-model",
        "messages": [
            {"role": "user", "content": "Weather in NYC?"},
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "get_weather", "arguments": "{\"city\":\"NYC\"}"},
                    "extra_tc": "drop"
                }],
                "extra_msg": "drop"
            },
            {"role": "tool", "tool_call_id": "call_1", "content": "sunny 22C", "name": "get_weather"}
        ],
        "tools": [{
            "type": "function",
            "function": {
                "name": "get_weather",
                "description": "Fetch weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}},
                "extra_fn": "drop"
            },
            "extra_tool": "drop"
        }],
        "tool_choice": "auto",
        "parallel_tool_calls": false
    }))
    .expect("valid tool conversation allowed");

    assert_eq!(
        full["messages"][1],
        json!({
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"NYC\"}"}
            }]
        })
    );
    assert_eq!(
        full["messages"][2],
        json!({"role": "tool", "content": "sunny 22C", "tool_call_id": "call_1"})
    );
    assert_eq!(
        full["tools"],
        json!([{
            "type": "function",
            "function": {
                "name": "get_weather",
                "description": "Fetch weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
            }
        }])
    );
    assert_eq!(full["tool_choice"], "auto");
    assert_eq!(full["parallel_tool_calls"], false);

    for tc in [
        json!({"type": "function", "function": {"name": "get_weather"}}),
        json!("none"),
        json!("required"),
    ] {
        let ok = call_ok(json!({
            "messages": [{"role": "user", "content": "hi"}],
            "tool_choice": tc
        }))
        .unwrap();
        assert_eq!(ok["tool_choice"], tc);
    }

    for bad in [
        json!({"messages": [{"role": "user", "content": "hi"}], "tool_choice": "bogus"}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tool_choice": 123}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tool_choice": {"type": "function", "function": {"name": "bad name"}}}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tool_choice": {"type": "function"}}),
        json!({"messages": [{"role": "user", "content": "hi"}], "parallel_tool_calls": "yes"}),
        json!({"messages": [{"role": "assistant", "content": null}]}),
        json!({"messages": [{"role": "assistant", "content": null, "tool_calls": []}]}),
        json!({"messages": [{"role": "assistant", "content": [{"type": "text", "text": "hi"}]}]}),
        json!({"messages": [{"role": "system", "content": [{"type": "text", "text": "hi"}]}]}),
        json!({"messages": [{"role": "tool", "content": "res"}]}),
        json!({"messages": [{"role": "tool", "tool_call_id": "", "content": "res"}]}),
        json!({"messages": [{"role": "tool", "tool_call_id": "a".repeat(129), "content": "res"}]}),
        json!({"messages": [{"role": "tool", "tool_call_id": "t1", "content": [{"type": "text", "text": "res"}]}]}),
        json!({"messages": [{"role": "user", "content": "hi", "tool_calls": [{"id": "x", "function": {"name": "f", "arguments": "{}"}}]}]}),
        json!({"messages": [{"role": "user", "content": [{"type": "video_url", "video_url": {"url": "https://x.com/v"}}]}]}),
        json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/gif;base64,AAAA"}}]}]}),
        json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:text/html;base64,AAAA"}}]}]}),
        json!({"messages": [{"role": "user", "content": Value::Array((0..17).map(|_| json!({"type": "text", "text": "x"})).collect())}]}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tools": Value::Array((0..17).map(|_| json!({"type": "function", "function": {"name": "f"}})).collect())}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "other", "function": {"name": "f"}}]}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "function", "function": {"name": "bad!name"}}]}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "function", "function": {"name": ""}}]}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "function", "function": {"name": "a".repeat(65)}}]}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "function", "function": {"name": "f", "description": "d".repeat(1025)}}]}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "function", "function": {"name": "f", "parameters": "not-object"}}]}),
        json!({"messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "function", "function": {"name": "f", "parameters": {"pad": "x".repeat(17_000)}}}]}),
        json!({"messages": [
            {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "function": {"name": "f", "arguments": "x".repeat(16_001)}}]}
        ]}),
        json!({"messages": [
            {"role": "assistant", "content": null, "tool_calls": [{"id": "", "function": {"name": "f", "arguments": "{}"}}]}
        ]}),
        json!({"messages": [
            {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "other", "function": {"name": "f", "arguments": "{}"}}]}
        ]}),
    ] {
        assert!(
            call_ok(bad.clone()).is_err(),
            "expected rejection for {bad}"
        );
    }

    // Image data URL exact size boundary: <= 8_000_000 chars accepted, +1 rejected.
    let prefix = "data:image/png;base64,";
    let exact_url = format!("{}{}", prefix, "A".repeat(8_000_000 - prefix.len()));
    assert_eq!(exact_url.len(), 8_000_000);
    let big_msg = json!({
        "messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": exact_url}}
        ]}]
    });
    assert!(build_allowlisted_payload(&big_msg, "def", 100, 10, 20, 32_768, 4096).is_ok());

    let over_url = format!("{}A", exact_url);
    let over_msg = json!({
        "messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": over_url}}
        ]}]
    });
    assert!(build_allowlisted_payload(&over_msg, "def", 100, 10, 20, 32_768, 4096).is_err());

    let http_2048 = format!(
        "https://example.com/{}",
        "a".repeat(2048 - "https://example.com/".len())
    );
    assert_eq!(http_2048.len(), 2048);
    let http_2049 = format!("{}a", http_2048);
    assert!(
        call_ok(json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": http_2048}}]}]}))
            .is_ok()
    );
    assert!(
        call_ok(json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": http_2049}}]}]}))
            .is_err()
    );

    // Multimodal parts cleaned and only text chars count toward message/total char limits.
    let mm = build_allowlisted_payload(
        &json!({
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "12345", "cache_control": {"type": "ephemeral"}},
                {"type": "image_url", "image_url": {"url": "https://example.com/pic.png", "detail": "high"}}
            ]}]
        }),
        "def",
        100,
        5,
        5,
        32_768,
        4096,
    )
    .unwrap();
    assert_eq!(
        mm["messages"][0]["content"],
        json!([
            {"type": "text", "text": "12345"},
            {"type": "image_url", "image_url": {"url": "https://example.com/pic.png"}}
        ])
    );
    assert!(
        build_allowlisted_payload(
            &json!({"messages": [{"role": "user", "content": [
                {"type": "text", "text": "12345"},
                {"type": "text", "text": "67890"}
            ]}]}),
            "def",
            100,
            5,
            10,
            32_768,
            4096,
        )
        .is_err(),
        "sum of text part chars counts against max_message_chars"
    );
}

#[tokio::test]
async fn chat_proxy_tools_multimodal_end_to_end_and_24mib_cap() {
    let mock = start_default_mock().await;
    let router = build_router(make_cfg(&mock.base));
    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;

    let img = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    let body = json!({
        "model": "model-1",
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "Describe"}, {"type": "image_url", "image_url": {"url": img}}]},
            {"role": "assistant", "content": null, "tool_calls": [{"id": "tc1", "function": {"name": "calculator", "arguments": "{\"expression\":\"2+2\"}"}}]},
            {"role": "tool", "tool_call_id": "tc1", "content": "4"}
        ],
        "tools": [{"type": "function", "function": {"name": "calculator", "parameters": {"type": "object"}}}],
        "tool_choice": "auto",
        "parallel_tool_calls": true
    });
    let r = router
        .clone()
        .oneshot(chat_post(Some(&cookie), body))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let sse = String::from_utf8(to_bytes(r.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert!(sse.contains("Hello"));
    let sent = lock(&mock.shared.bodies).last().unwrap().clone();
    assert_eq!(sent["messages"].as_array().unwrap().len(), 3);
    assert_eq!(sent["messages"][1]["tool_calls"][0]["id"], "tc1");
    assert_eq!(sent["messages"][1]["tool_calls"][0]["type"], "function");
    assert_eq!(
        sent["messages"][2],
        json!({"role": "tool", "content": "4", "tool_call_id": "tc1"})
    );
    assert_eq!(sent["tools"][0]["function"]["name"], "calculator");
    assert_eq!(sent["tool_choice"], "auto");
    assert_eq!(sent["parallel_tool_calls"], true);

    let before = mock.shared.calls.load(Ordering::SeqCst);
    let boundary_text = chat_post(
        Some(&cookie),
        json!({"messages": [{"role": "user", "content": "x".repeat(32_001)}]}),
    );
    let rb = router.clone().oneshot(boundary_text).await.unwrap();
    assert_eq!(rb.status(), StatusCode::BAD_REQUEST);

    let oversized_bytes =
        format!("{{\"pad\":\"{}\"}}", "a".repeat(24 * 1024 * 1024 + 16)).into_bytes();
    let r_over = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/chat")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(oversized_bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_over.status(), StatusCode::BAD_REQUEST);
    assert_eq!(mock.shared.calls.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn pack2_template_renders_all_required_ids_once_and_in_order() {
    let mock = start_default_mock().await;
    let router = build_router(make_cfg(&mock.base));
    let (_, cookie, _) = login_and_cookie(&router, "good-key").await;
    let page = router
        .oneshot(
            req_builder("GET", "/")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(page.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();

    let required_ids = [
        "sidebar",
        "thread-search",
        "folder-filter",
        "thread-list",
        "preferences-btn",
        "api-keys-btn",
        "prompts-btn",
        "files-btn",
        "zen-toggle",
        "logout-btn",
        "model",
        "new-chat",
        "model-status",
        "branch-bar",
        "branch-select",
        "branch-new-btn",
        "branch-rename-btn",
        "branch-delete-btn",
        "messages",
        "empty-state",
        "composer",
        "params-error",
        "param-preset-select",
        "param-preset-save",
        "param-preset-delete",
        "system-prompt",
        "max-tokens",
        "temperature",
        "top-p",
        "top-k",
        "freq-penalty",
        "pres-penalty",
        "seed",
        "reasoning-effort",
        "stop-sequences",
        "reset-chat-params",
        "export-md-btn",
        "export-json-btn",
        "share-chat-btn",
        "chat-folder",
        "chat-tags",
        "chat-tools-enabled",
        "chat-rag-enabled",
        "share-link-box",
        "share-link-value",
        "copy-share-link-btn",
        "revoke-share-btn",
        "image-attach-btn",
        "image-file-input",
        "voice-input-btn",
        "read-last-btn",
        "web-search-btn",
        "voice-status",
        "image-preview-strip",
        "prompt",
        "send",
        "stop",
        "preferences-dialog",
        "pref-theme",
        "pref-font-size",
        "pref-sync-chats",
        "pref-tools-enabled",
        "preferences-status",
        "sync-chats-btn",
        "prompts-dialog",
        "prompts-title",
        "prompts-close",
        "prompt-form",
        "prompt-name-input",
        "prompt-template-input",
        "prompt-reset-btn",
        "prompt-save-btn",
        "prompts-status",
        "prompts-list",
        "files-dialog",
        "files-title",
        "files-close",
        "file-upload-input",
        "file-upload-btn",
        "files-status",
        "files-list",
        "status-live",
    ];
    for id in required_ids {
        let needle = format!("id=\"{}\"", id);
        assert_eq!(
            html.matches(&needle).count(),
            1,
            "expected exactly one element with {needle}"
        );
    }

    for marker in [
        "<label for=\"model\">",
        "role=\"log\"",
        "id=\"status-live\"",
        "role=\"status\"",
        "aria-label=\"Message to model\"",
        "class=\"product-copyright\">© 2026 CowauingaAI</div>",
        "<script src=\"/app.js\" type=\"module\"></script>",
        "window.__cbComposerGuard",
        "Reusable prompts. Use {{input}} in a template",
        "Summarize this: {{input}}",
        "Public read-only link. Anyone with this URL can view the snapshot until revoked.",
    ] {
        assert!(html.contains(marker), "missing marker {marker}");
    }
    assert_eq!(
        html.matches("<script src=\"/app.js\" type=\"module\"></script>")
            .count(),
        1,
        "module script tag appears exactly once"
    );

    let sidebar_tools_start = html.find("class=\"sidebar-tools\"").unwrap();
    let sidebar_tools_end = html[sidebar_tools_start..]
        .find("</div>")
        .map(|i| sidebar_tools_start + i)
        .unwrap();
    let tools_html = &html[sidebar_tools_start..sidebar_tools_end];
    let pos = |id: &str| tools_html.find(&format!("id=\"{id}\"")).unwrap();
    assert!(pos("preferences-btn") < pos("api-keys-btn"));
    assert!(pos("api-keys-btn") < pos("prompts-btn"));
    assert!(pos("prompts-btn") < pos("files-btn"));
    assert!(pos("files-btn") < pos("zen-toggle"));

    let ms = html.find("id=\"model-status\"").unwrap();
    let bb = html.find("id=\"branch-bar\"").unwrap();
    let ca = html.find("class=\"chat-area\"").unwrap();
    assert!(
        ms < bb && bb < ca,
        "branch bar sits after model-status before chat-area"
    );

    let form_start = html.find("<form id=\"composer\"").unwrap();
    let form_end = html[form_start..]
        .find("</form>")
        .map(|i| form_start + i)
        .unwrap();
    let form_html = &html[form_start..form_end];
    assert!(!form_html.contains("id=\"prompt-form\""));
    assert!(
        form_html.find("class=\"composer-attach-bar\"").unwrap()
            < form_html.find("class=\"composer-row\"").unwrap()
    );
    assert!(
        form_html.find("id=\"image-preview-strip\"").unwrap()
            > form_html.find("class=\"composer-attach-bar\"").unwrap()
    );
}

// Pack 3 UI server proxy, PWA, and shared page tests.

struct P3MockCall {
    method: String,
    path: String,
    bearer: Option<String>,
    raw: Vec<u8>,
    body: Option<Value>,
}

#[derive(Default)]
struct P3MockState {
    calls: Mutex<Vec<P3MockCall>>,
}

async fn p3_mock_fallback(State(st): State<Arc<P3MockState>>, req: Request) -> Response {
    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let bearer = extract_bearer(req.headers());
    let raw = to_bytes(req.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let parsed: Option<Value> = serde_json::from_slice(&raw).ok();
    st.calls
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(P3MockCall {
            method: method.clone(),
            path: path.clone(),
            bearer: bearer.clone(),
            raw: raw.to_vec(),
            body: parsed.clone(),
        });

    if path == "/openai/v1/models" {
        return axum::Json(json!({"data": [{"id": "model-1"}]})).into_response();
    }
    if path == "/api/v1/events" {
        if bearer.as_deref() == Some("stream-unauthorized") {
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(json!({"error": {"message": "bad key"}})),
            )
                .into_response();
        }
        if bearer.is_none() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(
                "event: hello\ndata: {\"type\":\"hello\"}\n\ndata: {\"type\":\"chats_changed\"}\n\n",
            ))
            .unwrap();
    }
    if path == "/openai/v1/audio/speech" {
        let input = parsed
            .as_ref()
            .and_then(|v| v.get("input"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if input.contains("FAIL_TTS") {
            return (
                StatusCode::BAD_GATEWAY,
                axum::Json(json!({"error": {"message": "tts sidecar failed"}})),
            )
                .into_response();
        }
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "audio/wav")
            .body(Body::from(vec![
                0x52, 0x49, 0x46, 0x46, 0x00, 0xff, 0x01, 0x7f, 0x80,
            ]))
            .unwrap();
    }
    if path == "/openai/v1/audio/transcriptions" {
        return axum::Json(json!({"text": "transcribed hello", "extra": 1})).into_response();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/shares/public/") {
        if let Some(token) = rest.strip_suffix("/comments") {
            if token == "c".repeat(32) || token == "e".repeat(31) + "c" {
                return (
                    StatusCode::NOT_FOUND,
                    axum::Json(json!({"error": {"message": "Share missing"}})),
                )
                    .into_response();
            }
            let author = parsed
                .as_ref()
                .and_then(|v| v.get("author"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let body_s = parsed
                .as_ref()
                .and_then(|v| v.get("body"))
                .and_then(Value::as_str)
                .unwrap_or("");
            return (
                StatusCode::CREATED,
                axum::Json(json!({
                    "ok": true,
                    "comment": {"author": author, "body": body_s, "created_at": 1_700_000_000_000i64}
                })),
            )
                .into_response();
        }
        if rest == "c".repeat(32) {
            return (
                StatusCode::NOT_FOUND,
                axum::Json(json!({"error": {"message": "Shared chat was not found"}})),
            )
                .into_response();
        }
        if rest == "d".repeat(32) {
            return axum::Json(json!({
                "title": "<script>alert(1)</script>",
                "model": "<img src=x onerror=alert(2)>",
                "live": true,
                "messages": [
                    {"role": "user", "content": "<script>window.pwned=1</script>", "model": "m1"},
                    {"role": "assistant", "content": "ok", "sources": [{"title": "S", "url": "https://example.com"}]}
                ],
                "comments": [{"author": "<b>eve</b>", "body": "<script>alert(9)</script>", "created_at": 1_700_000_000_000i64}],
                "created_at": 123,
                "shared": true
            }))
            .into_response();
        }
        return axum::Json(json!({
            "title": "Live share",
            "model": "model-1",
            "live": true,
            "messages": [{"role": "user", "content": "hello world"}],
            "comments": [{"author": "Alice", "body": "Nice chat", "created_at": 1_700_000_000_000i64}],
            "created_at": 123,
            "shared": true
        }))
        .into_response();
    }
    if path.ends_with("/run") && method == "POST" {
        return (
            StatusCode::ACCEPTED,
            axum::Json(json!({"ok": true, "started": true})),
        )
            .into_response();
    }
    axum::Json(json!({
        "method": method,
        "path": path,
        "received": parsed
    }))
    .into_response()
}

struct P3Fixture {
    router: Router,
    mock_state: Arc<P3MockState>,
    _mock_task: tokio::task::JoinHandle<()>,
}

impl P3Fixture {
    async fn new() -> Self {
        let mock_state = Arc::new(P3MockState::default());
        let mock_router = Router::new()
            .fallback(p3_mock_fallback)
            .with_state(mock_state.clone());
        let (base, task) = spawn_server(mock_router).await;
        let router = build_router(make_cfg(&base));
        Self {
            router,
            mock_state,
            _mock_task: task,
        }
    }

    fn calls(&self) -> Vec<(String, String, Option<String>)> {
        self.mock_state
            .calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|c| (c.method.clone(), c.path.clone(), c.bearer.clone()))
            .collect()
    }

    fn call_count(&self) -> usize {
        self.mock_state
            .calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    fn last_raw_len(&self) -> usize {
        self.mock_state
            .calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .map(|c| c.raw.len())
            .unwrap_or(0)
    }

    fn last_call_body(&self) -> Value {
        self.mock_state
            .calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .and_then(|c| c.body.clone())
            .unwrap_or(Value::Null)
    }

    async fn req(
        &self,
        method: &str,
        uri: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> Response {
        let mut b = req_builder(method, uri).header(header::CONTENT_TYPE, "application/json");
        if let Some(k) = bearer {
            b = b.header(header::AUTHORIZATION, format!("Bearer {k}"));
        }
        let body = body
            .map(|v| Body::from(v.to_string()))
            .unwrap_or_else(Body::empty);
        self.router
            .clone()
            .oneshot(b.body(body).unwrap())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn pack3_preferences_kv_feedback_and_admin_proxies_forward_bearer_and_validate() {
    let fx = P3Fixture::new().await;

    let r = fx
        .req(
            "PUT",
            "/ui-api/preferences",
            Some("user-a-key"),
            Some(json!({"preferences": {"theme": "light", "fontSize": "large"}})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let jv = body_json(r).await;
    assert_eq!(jv["path"], "/api/v1/preferences");
    assert_eq!(jv["received"]["preferences"]["theme"], "light");

    let r = fx
        .req("GET", "/ui-api/preferences", Some("user-b-key"), None)
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["path"], "/api/v1/preferences");

    // Cookie session auth also works and forwards session user's own API key.
    let (_, cookie, _) = login_and_cookie(&fx.router, "user-b-key").await;
    let r = fx
        .router
        .clone()
        .oneshot(
            req_builder("GET", "/ui-api/preferences")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // KV whitelist allows persona/routing_rule/eval_suite/eval_run and rejects other kinds.
    for kind in ["persona", "routing_rule", "eval_suite", "eval_run"] {
        let r = fx
            .req(
                "PUT",
                &format!("/ui-api/kv/{kind}/item-1"),
                Some("user-a-key"),
                Some(json!({"id": "item-1", "name": "Test"})),
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK, "kv kind {kind} allowed");
        assert_eq!(
            body_json(r).await["path"],
            format!("/api/v1/kv/{kind}/item-1")
        );
        let r = fx
            .req(
                "GET",
                &format!("/ui-api/kv/{kind}"),
                Some("user-a-key"),
                None,
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        let r = fx
            .req(
                "DELETE",
                &format!("/ui-api/kv/{kind}/item-1"),
                Some("user-a-key"),
                None,
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK);
    }

    let before = fx.call_count();
    for bad_uri in [
        "/ui-api/kv/schedule",
        "/ui-api/kv/mcp_server/item-1",
        "/ui-api/kv/admin/item-1",
        "/ui-api/kv/persona/bad.id",
        "/ui-api/kv/persona/..%2Fadmin",
        "/ui-api/kv/persona/..%2F..%2Fpreferences",
    ] {
        for method in ["GET", "PUT", "DELETE"] {
            let r = fx
                .req(method, bad_uri, Some("user-a-key"), Some(json!({"a": 1})))
                .await;
            assert!(
                r.status() == StatusCode::BAD_REQUEST
                    || r.status() == StatusCode::NOT_FOUND
                    || r.status() == StatusCode::METHOD_NOT_ALLOWED,
                "bad kv uri {method} {bad_uri} status {}",
                r.status()
            );
        }
    }
    assert_eq!(
        fx.call_count(),
        before,
        "invalid kv paths never hit upstream"
    );

    // Unauthenticated request rejected.
    let r = fx.req("GET", "/ui-api/preferences", None, None).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // Cross-site POST rejected by CSRF middleware.
    let csrf = fx
        .router
        .clone()
        .oneshot(
            req_builder("PUT", "/ui-api/preferences")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer user-a-key")
                .header("sec-fetch-site", "cross-site")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(csrf.status(), StatusCode::FORBIDDEN);

    // Feedback GET/PUT/export.
    assert_eq!(
        fx.req("GET", "/ui-api/feedback", Some("user-a-key"), None)
            .await
            .status(),
        StatusCode::OK
    );
    let r = fx
        .req(
            "PUT",
            "/ui-api/feedback",
            Some("user-a-key"),
            Some(json!({"id": "k1", "rating": "up", "tags": ["accurate"]})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["path"], "/api/v1/feedback");
    assert_eq!(
        fx.req("GET", "/ui-api/feedback/export", Some("user-a-key"), None)
            .await
            .status(),
        StatusCode::OK
    );

    // Admin overview & quotas.
    assert_eq!(
        fx.req("GET", "/ui-api/admin/overview", Some("user-a-key"), None)
            .await
            .status(),
        StatusCode::OK
    );
    let r = fx
        .req(
            "POST",
            "/ui-api/admin/quotas",
            Some("user-a-key"),
            Some(json!({"keyId": "key-1", "dailyRequests": 100, "dailyTokens": 5000})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["path"], "/api/v1/admin/quotas");

    // Backup & restore.
    assert_eq!(
        fx.req("GET", "/ui-api/backup", Some("user-a-key"), None)
            .await
            .status(),
        StatusCode::OK
    );
    let r = fx
        .req(
            "POST",
            "/ui-api/restore",
            Some("user-a-key"),
            Some(json!({"version": 3, "preferences": {"theme": "dark"}, "kv": {}, "chats": []})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["path"], "/api/v1/restore");

    // Verify per-user Bearer forwarded upstream (login calls use session key too).
    let calls = fx.calls();
    assert!(calls.contains(&(
        "PUT".to_string(),
        "/api/v1/preferences".to_string(),
        Some("user-a-key".to_string())
    )));
    assert!(calls.contains(&(
        "GET".to_string(),
        "/api/v1/preferences".to_string(),
        Some("user-b-key".to_string())
    )));
}

#[tokio::test]
async fn pack3_schedules_collections_mcp_openapi_sandbox_and_shares_routes() {
    let fx = P3Fixture::new().await;

    // Schedules CRUD + run with empty body and with {} body.
    assert_eq!(
        fx.req("GET", "/ui-api/schedules", Some("user-a-key"), None)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "POST",
            "/ui-api/schedules",
            Some("user-a-key"),
            Some(json!({"name": "Daily", "prompt": "hi", "intervalMinutes": 60})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "PUT",
            "/ui-api/schedules/sched-1",
            Some("user-a-key"),
            Some(json!({"enabled": false})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "DELETE",
            "/ui-api/schedules/sched-1",
            Some("user-a-key"),
            None,
        )
        .await
        .status(),
        StatusCode::OK
    );

    // Empty body POST with no content-type header.
    let r = fx
        .router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/schedules/sched-1/run")
                .header(header::AUTHORIZATION, "Bearer user-a-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    assert_eq!(body_json(r).await["started"], true);
    assert_eq!(fx.last_raw_len(), 0);

    let r = fx
        .req(
            "POST",
            "/ui-api/schedules/sched-1/run",
            Some("user-a-key"),
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    assert_eq!(fx.last_raw_len(), 2);

    // Path traversal in schedule id never reaches upstream.
    let before = fx.call_count();
    for bad_id in ["..%2Fadmin", "..%2F..%2Fkv", "bad$id"] {
        let r = fx
            .req(
                "POST",
                &format!("/ui-api/schedules/{bad_id}/run"),
                Some("user-a-key"),
                Some(json!({})),
            )
            .await;
        assert_eq!(
            r.status(),
            StatusCode::BAD_REQUEST,
            "bad schedule id {bad_id}"
        );
    }
    assert_eq!(fx.call_count(), before);

    // Collections CRUD.
    assert_eq!(
        fx.req("GET", "/ui-api/collections", Some("user-a-key"), None)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "POST",
            "/ui-api/collections",
            Some("user-a-key"),
            Some(json!({"name": "Docs", "docIds": ["doc-1"]})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "PUT",
            "/ui-api/collections/col-1",
            Some("user-a-key"),
            Some(json!({"name": "More"})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "DELETE",
            "/ui-api/collections/col-1",
            Some("user-a-key"),
            None,
        )
        .await
        .status(),
        StatusCode::OK
    );

    // MCP servers, test, tools/list, call.
    assert_eq!(
        fx.req("GET", "/ui-api/mcp/servers", Some("user-a-key"), None)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "POST",
            "/ui-api/mcp/servers",
            Some("user-a-key"),
            Some(json!({"name": "fs", "transport": "stdio", "command": "mcp-fs"})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "PUT",
            "/ui-api/mcp/servers/mcp-1",
            Some("user-a-key"),
            Some(json!({"enabled": true})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "DELETE",
            "/ui-api/mcp/servers/mcp-1",
            Some("user-a-key"),
            None,
        )
        .await
        .status(),
        StatusCode::OK
    );
    // MCP test with empty body and {} body.
    let r = fx
        .router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/mcp/servers/mcp-1/test")
                .header(header::AUTHORIZATION, "Bearer user-a-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["path"], "/api/v1/mcp/servers/mcp-1/test");

    assert_eq!(
        fx.req(
            "POST",
            "/ui-api/mcp/servers/mcp-1/test",
            Some("user-a-key"),
            Some(json!({})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "POST",
            "/ui-api/mcp/tools/list",
            Some("user-a-key"),
            Some(json!({"serverIds": ["mcp-1"]})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    let r = fx
        .req(
            "POST",
            "/ui-api/mcp/call",
            Some("user-a-key"),
            Some(json!({"serverId": "mcp-1", "name": "read_file", "arguments": {"path": "a.txt"}})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["path"], "/api/v1/mcp/call");
    assert_eq!(fx.last_call_body()["arguments"]["path"], "a.txt");

    // Invalid MCP server id rejected.
    let r = fx
        .req(
            "POST",
            "/ui-api/mcp/servers/..%2F..%2Fadmin/test",
            Some("user-a-key"),
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // OpenAPI import, list, delete, call.
    assert_eq!(
        fx.req(
            "POST",
            "/ui-api/tools/openapi/import",
            Some("user-a-key"),
            Some(json!({"spec": {"openapi": "3.0.0", "paths": {}}, "baseUrl": "https://api.example.com"})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req("GET", "/ui-api/tools/openapi", Some("user-a-key"), None)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "DELETE",
            "/ui-api/tools/openapi/get_users",
            Some("user-a-key"),
            None,
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "POST",
            "/ui-api/tools/openapi/call",
            Some("user-a-key"),
            Some(json!({"name": "get_users", "arguments": {"limit": 5}})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "DELETE",
            "/ui-api/tools/openapi/bad%24name",
            Some("user-a-key"),
            None,
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    // run_code body validation and size cap (400 or 413).
    assert_eq!(
        fx.req(
            "POST",
            "/ui-api/tools/run_code",
            Some("user-a-key"),
            Some(json!({"code": "print(1)", "timeoutSecs": 10})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.req(
            "POST",
            "/ui-api/tools/run_code",
            Some("user-a-key"),
            Some(json!({"code": "   "})),
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let r = fx
        .req(
            "POST",
            "/ui-api/tools/run_code",
            Some("user-a-key"),
            Some(json!({"code": "x".repeat(60_000)})),
        )
        .await;
    assert!(r.status() == StatusCode::BAD_REQUEST || r.status() == StatusCode::PAYLOAD_TOO_LARGE);
    let r = fx
        .req(
            "POST",
            "/ui-api/tools/run_code",
            Some("user-a-key"),
            Some(json!({"code": "print(1)", "pad": "x".repeat(300 * 1024)})),
        )
        .await;
    assert!(r.status() == StatusCode::BAD_REQUEST || r.status() == StatusCode::PAYLOAD_TOO_LARGE);

    // Share PUT update + raw passthrough.
    let r = fx
        .req(
            "PUT",
            "/ui-api/shares/share-1",
            Some("user-a-key"),
            Some(json!({"thread": {"title": "T", "messages": [{"role": "user", "content": "hi"}]}, "live": true})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let jv = body_json(r).await;
    assert_eq!(jv["path"], "/api/v1/shares/share-1");
    assert_eq!(jv["received"]["live"], true);
    assert_eq!(
        fx.req(
            "PUT",
            "/ui-api/shares/bad%24id",
            Some("user-a-key"),
            Some(json!({"thread": {}}))
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    // create_share forwards live and threadId untouched.
    let r = fx
        .req(
            "POST",
            "/ui-api/shares",
            Some("user-a-key"),
            Some(json!({
                "thread": {"title": "Live", "messages": [{"role": "user", "content": "hi"}]},
                "live": true,
                "threadId": "thread-1"
            })),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(fx.last_call_body()["live"], true);
    assert_eq!(fx.last_call_body()["threadId"], "thread-1");
}

#[tokio::test]
async fn pack3_audio_sse_web_search_rag_and_upload_proxies() {
    let fx = P3Fixture::new().await;

    // Binary speech proxy passes bytes and content-type.
    let r = fx
        .req(
            "POST",
            "/ui-api/audio/speech",
            Some("user-a-key"),
            Some(json!({"input": "Hello world", "voice": "af_heart", "speed": 1.1})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "audio/wav"
    );
    assert_eq!(
        r.headers()
            .get(header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap(),
        "no-store"
    );
    let bytes = to_bytes(r.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        bytes.as_ref(),
        &[0x52, 0x49, 0x46, 0x46, 0x00, 0xff, 0x01, 0x7f, 0x80]
    );
    assert_eq!(fx.last_call_body()["voice"], "af_heart");

    // Speech non-2xx forwards upstream status with scrubbed error JSON.
    let r = fx
        .req(
            "POST",
            "/ui-api/audio/speech",
            Some("user-a-key"),
            Some(json!({"input": "FAIL_TTS please"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(body_json(r).await["error"]["message"], "tts sidecar failed");

    // Invalid speech fields rejected without upstream calls.
    let before = fx.call_count();
    for bad in [
        json!({"input": ""}),
        json!({"input": "   "}),
        json!({"input": "x".repeat(8001)}),
        json!({"input": "ok", "voice": "bad voice!"}),
        json!({"input": "ok", "voice": "a".repeat(61)}),
        json!({"input": "ok", "speed": 0.1}),
        json!({"input": "ok", "speed": 3.0}),
        json!({"input": "ok", "speed": "fast"}),
    ] {
        let r = fx
            .req(
                "POST",
                "/ui-api/audio/speech",
                Some("user-a-key"),
                Some(bad),
            )
            .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(fx.call_count(), before);

    // Transcriptions validation and JSON passthrough.
    let r = fx
        .req(
            "POST",
            "/ui-api/audio/transcriptions",
            Some("user-a-key"),
            Some(json!({"audioBase64": "UklGRg==", "mimeType": "audio/wav", "language": "en"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["text"], "transcribed hello");
    assert_eq!(
        body_json(
            fx.req(
                "POST",
                "/ui-api/audio/transcriptions",
                Some("user-a-key"),
                Some(json!({"audioBase64": ""}))
            )
            .await
        )
        .await["error"]["code"],
        "invalid_audio"
    );
    assert_eq!(
        fx.req(
            "POST",
            "/ui-api/audio/transcriptions",
            Some("user-a-key"),
            Some(json!({"mimeType": "audio/wav"}))
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    // SSE events proxy streams upstream events with proper headers and Bearer auth.
    let r = fx
        .req("GET", "/ui-api/events", Some("user-a-key"), None)
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "text/event-stream"
    );
    assert_eq!(
        r.headers()
            .get(header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap(),
        "no-cache"
    );
    assert_eq!(
        r.headers()
            .get("x-accel-buffering")
            .unwrap()
            .to_str()
            .unwrap(),
        "no"
    );
    let sse_text =
        String::from_utf8(to_bytes(r.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert!(sse_text.contains("{\"type\":\"hello\"}"));
    assert!(sse_text.contains("chats_changed"));
    assert_eq!(
        fx.req("GET", "/ui-api/events", None, None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fx.req("GET", "/ui-api/events", Some("stream-unauthorized"), None)
            .await
            .status(),
        StatusCode::BAD_GATEWAY
    );

    // Web search depth options forwarded raw when valid; rejected when invalid.
    let ws_body = json!({
        "query": "rust axum",
        "max_results": 5,
        "allowed_domains": ["docs.rs", "github.com"],
        "blocked_domains": ["spam.example"],
        "time_range": "month",
        "fetch_full": true,
        "redact_pii": true
    });
    let r = fx
        .req(
            "POST",
            "/ui-api/tools/web_search",
            Some("user-a-key"),
            Some(ws_body.clone()),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let fwd = body_json(r).await;
    assert_eq!(fwd["path"], "/api/v1/tools/web_search");
    assert_eq!(fwd["received"], ws_body);

    let before = fx.call_count();
    for bad in [
        json!({"query": "q", "allowed_domains": ["bad domain.com"]}),
        json!({"query": "q", "allowed_domains": ["a".repeat(101)]}),
        json!({"query": "q", "blocked_domains": (0..21).map(|i| format!("d{i}.com")).collect::<Vec<_>>()}),
        json!({"query": "q", "time_range": "decade"}),
        json!({"query": "q", "fetch_full": "yes"}),
        json!({"query": "q", "redact_pii": 1}),
        json!({"query": "q", "max_results": 9}),
    ] {
        let r = fx
            .req(
                "POST",
                "/ui-api/tools/web_search",
                Some("user-a-key"),
                Some(bad),
            )
            .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(fx.call_count(), before);

    // RAG collection_ids and use_embeddings validation + raw forwarding.
    let rag_body = json!({
        "query": "find this",
        "top_k": 4,
        "doc_ids": ["doc-1"],
        "collection_ids": ["col-1", "col-2"],
        "use_embeddings": false
    });
    let r = fx
        .req(
            "POST",
            "/ui-api/rag/query",
            Some("user-a-key"),
            Some(rag_body.clone()),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["received"], rag_body);

    let before = fx.call_count();
    for bad in [
        json!({"query": "q", "collection_ids": ["bad.id"]}),
        json!({"query": "q", "collection_ids": (0..21).map(|i| format!("col-{i}")).collect::<Vec<_>>()}),
        json!({"query": "q", "collection_ids": "col-1"}),
        json!({"query": "q", "use_embeddings": "true"}),
    ] {
        let r = fx
            .req("POST", "/ui-api/rag/query", Some("user-a-key"), Some(bad))
            .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(fx.call_count(), before);

    // Upload forwards upstream response including embeddings flag whole.
    let up = Router::new().fallback(|req: Request| async move {
        if req.uri().path() == "/api/v1/files" && req.method() == "POST" {
            return axum::Json(json!({"id": "doc-1", "name": "a.txt", "embeddings": true}))
                .into_response();
        }
        axum::Json(json!({"data": []})).into_response()
    });
    let (base, _task) = spawn_server(up).await;
    let router = build_router(make_cfg(&base));
    let r = router
        .clone()
        .oneshot(
            req_builder("POST", "/ui-api/files")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer user-a-key")
                .body(Body::from(
                    json!({"name": "a.txt", "content_text": "hello"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["embeddings"], true);

    // Upload 2MB body cap enforced.
    let huge =
        json!({"name": "a.txt", "content_text": "ok", "pad": "x".repeat(2 * 1024 * 1024 + 1024)});
    let r = router
        .oneshot(
            req_builder("POST", "/ui-api/files")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer user-a-key")
                .body(Body::from(huge.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(r.status() == StatusCode::BAD_REQUEST || r.status() == StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn pack3_public_comments_rate_limit_validation_and_passthrough() {
    let fx = P3Fixture::new().await;
    let token = "a".repeat(32);

    // Invalid token format returns 404 and never reaches upstream.
    let r = fx
        .req(
            "POST",
            "/ui-api/public-shares/badtoken/comments",
            None,
            Some(json!({"author": "A", "body": "hello"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert_eq!(fx.call_count(), 0);

    // Valid comment without auth cookie/Bearer works; empty author defaults to Guest.
    let r = fx
        .req(
            "POST",
            &format!("/ui-api/public-shares/{token}/comments"),
            None,
            Some(json!({"author": "   ", "body": "  Great thread!  "})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let jv = body_json(r).await;
    assert_eq!(jv["ok"], true);
    assert_eq!(jv["comment"]["author"], "Guest");
    assert_eq!(jv["comment"]["body"], "Great thread!");

    // Upstream receives no Authorization header.
    {
        let guard = fx
            .mock_state
            .calls
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(guard[0].bearer, None);
        assert_eq!(
            guard[0].path,
            format!("/api/v1/shares/public/{token}/comments")
        );
    }

    // Invalid bodies rejected 400.
    for bad in [
        json!({"author": "A", "body": ""}),
        json!({"author": "A"}),
        json!({"author": "x".repeat(61), "body": "hi"}),
        json!({"body": "x".repeat(2001)}),
    ] {
        let r = fx
            .req(
                "POST",
                &format!("/ui-api/public-shares/{token}/comments"),
                None,
                Some(bad),
            )
            .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    // Public share GET proxy passes live and comments untouched.
    let r = fx
        .router
        .clone()
        .oneshot(
            req_builder("GET", &format!("/ui-api/public-shares/{token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let jv = body_json(r).await;
    assert_eq!(jv["live"], true);
    assert_eq!(jv["comments"][0]["author"], "Alice");

    // CSRF protection applies to public comments too.
    let csrf = fx
        .router
        .clone()
        .oneshot(
            req_builder("POST", &format!("/ui-api/public-shares/{token}/comments"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("sec-fetch-site", "cross-site")
                .body(Body::from("{\"body\":\"hi\"}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(csrf.status(), StatusCode::FORBIDDEN);

    // Per-token rate limit: fresh token so only these attempts count.
    let rl_token = "b".repeat(32);
    for i in 0..15 {
        let r = fx
            .req(
                "POST",
                &format!("/ui-api/public-shares/{rl_token}/comments"),
                None,
                Some(json!({"body": format!("comment {i}")})),
            )
            .await;
        assert_eq!(r.status(), StatusCode::CREATED, "comment {i} within limit");
    }
    let r = fx
        .req(
            "POST",
            &format!("/ui-api/public-shares/{rl_token}/comments"),
            None,
            Some(json!({"body": "one too many"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);

    // Upstream 404 for unknown/revoked share token is forwarded as 404.
    let revoked = "c".repeat(32);
    let r = fx
        .req(
            "POST",
            &format!("/ui-api/public-shares/{revoked}/comments"),
            None,
            Some(json!({"body": "hello"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn pack3_shared_page_live_comments_and_xss_safety() {
    let fx = P3Fixture::new().await;
    let token = "a".repeat(32);

    let page = fx
        .router
        .clone()
        .oneshot(
            req_builder("GET", &format!("/shared/{token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(page.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains(&format!("data-share-token=\"{token}\"")));
    assert!(html.contains("data-live=\"true\""));
    assert!(html.contains("id=\"shared-live-badge\""));
    assert!(html.contains("<section class=\"share-messages\" id=\"shared-messages\">"));
    assert!(html.contains("id=\"shared-comments\""));
    assert!(html.contains("id=\"shared-comments-list\""));
    assert!(html.contains("id=\"shared-comment-form\""));
    assert!(html.contains("id=\"shared-comment-author\""));
    assert!(html.contains("id=\"shared-comment-body\""));
    assert!(html.contains("id=\"shared-comment-submit\""));
    assert!(html.contains("id=\"shared-comment-status\""));
    assert!(html.contains("Alice"));
    assert!(html.contains("Nice chat"));
    assert!(html.contains("<script src=\"/shared.js\" defer></script>"));
    assert!(html.contains("© 2026 CowauingaAI"));
    assert!(html.contains("<a class=\"share-open-link\" href=\"/\">Open CowabungaAI</a>"));

    // XSS token page escapes message and comment content in initial server render.
    let xss_token = "d".repeat(32);
    let xpage = fx
        .router
        .clone()
        .oneshot(
            req_builder("GET", &format!("/shared/{xss_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(xpage.status(), StatusCode::OK);
    let xhtml = String::from_utf8(
        to_bytes(xpage.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    for payload in [
        "<script>alert(1)</script>",
        "<script>window.pwned=1</script>",
        "<script>alert(9)</script>",
        "<b>eve</b>",
        "<img src=x onerror=alert(2)>",
    ] {
        assert!(
            !xhtml.contains(payload),
            "raw XSS payload leaked: {payload}"
        );
    }
    assert!(xhtml.contains("&lt;script&gt;window.pwned=1&lt;/script&gt;"));
    assert!(xhtml.contains("&lt;b&gt;eve&lt;/b&gt;"));
    assert!(xhtml.contains("&lt;script&gt;alert(9)&lt;/script&gt;"));
    assert!(xhtml.contains("data-share-token=\""));
}

#[tokio::test]
async fn pack3_pwa_and_static_routes_and_index_head_and_scripts() {
    let fx = P3Fixture::new().await;

    for path in [
        "/pack3_logic.js",
        "/pack3_chat.js",
        "/pack3_admin.js",
        "/shared.js",
    ] {
        let r = fx
            .router
            .clone()
            .oneshot(req_builder("GET", path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "static JS {path}");
        assert_eq!(
            r.headers()
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap(),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(
            r.headers()
                .get(header::CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap(),
            "no-cache"
        );
    }

    let r = fx
        .router
        .clone()
        .oneshot(
            req_builder("GET", "/shared.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let shared_js =
        String::from_utf8(to_bytes(r.into_body(), 1024 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(
        !shared_js.contains("innerHTML"),
        "shared.js must never use innerHTML"
    );
    assert!(!shared_js.contains('\u{2014}'));

    let r = fx
        .router
        .clone()
        .oneshot(
            req_builder("GET", "/manifest.webmanifest")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "application/manifest+json"
    );
    let manifest: Value =
        serde_json::from_slice(&to_bytes(r.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(manifest["name"], "CowabungaAI");
    assert_eq!(manifest["display"], "standalone");
    assert_eq!(manifest["start_url"], "/");
    assert_eq!(manifest["icons"][0]["src"], "/icon.svg");

    let r = fx
        .router
        .clone()
        .oneshot(req_builder("GET", "/icon.svg").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "image/svg+xml"
    );
    let svg = String::from_utf8(to_bytes(r.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert!(svg.contains("viewBox=\"0 0 512 512\""));
    assert!(!svg.contains("<script"));

    let r = fx
        .router
        .clone()
        .oneshot(req_builder("GET", "/sw.js").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "text/javascript; charset=utf-8"
    );
    assert_eq!(
        r.headers()
            .get("service-worker-allowed")
            .unwrap()
            .to_str()
            .unwrap(),
        "/"
    );
    assert_eq!(
        r.headers()
            .get(header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap(),
        "no-cache"
    );
    let sw = String::from_utf8(to_bytes(r.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert!(sw.contains("cowabunga-shell-v3"));
    assert!(sw.contains("'/style.css'"));
    assert!(sw.contains("'/icon.svg'"));
    assert!(sw.contains("'/app.js'"));
    assert!(sw.contains("'/pack3_logic.js'"));
    assert!(sw.contains("'/pack3_chat.js'"));
    assert!(sw.contains("'/pack3_admin.js'"));
    assert!(sw.contains("'/manifest.webmanifest'"));
    assert!(sw.contains("request.method !== 'GET'"));
    assert!(sw.contains("'/ui-api/'"));
    assert!(sw.contains("'/api/'"));
    assert!(sw.contains("text/event-stream"));
    assert!(sw.contains("cache.put('/', clone)"));
    assert!(!sw.contains("cache.put('/ui-api"));
    assert!(!sw.contains('\u{2014}'));

    // Public PWA routes work without session; index requires login and includes head tags and scripts.
    let unauth_index = fx
        .router
        .clone()
        .oneshot(req_builder("GET", "/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth_index.status(), StatusCode::SEE_OTHER);

    let (_, cookie, _) = login_and_cookie(&fx.router, "good-key").await;
    let page = fx
        .router
        .clone()
        .oneshot(
            req_builder("GET", "/")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(page.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    for marker in [
        "<link rel=\"manifest\" href=\"/manifest.webmanifest\"",
        "<meta name=\"theme-color\" content=\"#0f1117\"",
        "<link rel=\"icon\" href=\"/icon.svg\" type=\"image/svg+xml\"",
        "<link rel=\"apple-touch-icon\" href=\"/icon.svg\"",
        "<meta name=\"apple-mobile-web-app-capable\" content=\"yes\"",
        "id=\"incognito-toggle\"",
        "id=\"command-palette-btn\"",
    ] {
        assert!(html.contains(marker), "index missing {marker}");
    }

    let app_pos = html
        .find("<script src=\"/app.js\" type=\"module\"></script>")
        .unwrap();
    let logic_pos = html
        .find("<script src=\"/pack3_logic.js\" type=\"module\"></script>")
        .unwrap();
    let chat_pos = html
        .find("<script src=\"/pack3_chat.js\" type=\"module\"></script>")
        .unwrap();
    let admin_pos = html
        .find("<script src=\"/pack3_admin.js\" type=\"module\"></script>")
        .unwrap();
    let guard_pos = html.find("window.__cbComposerGuard").unwrap();
    assert!(
        guard_pos < app_pos && app_pos < logic_pos && logic_pos < chat_pos && chat_pos < admin_pos
    );

    let css_r = fx
        .router
        .clone()
        .oneshot(
            req_builder("GET", "/style.css")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let css = String::from_utf8(
        to_bytes(css_r.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!css.contains('\u{2014}'));
    assert!(css.contains(".wide-dialog"));
    assert!(css.contains("@media print"));
}

#[test]
fn allowlist_response_format_validation_and_tools_cap() {
    let call =
        |body: Value| build_allowlisted_payload(&body, "m", 100, 32_000, 128_000, 32_768, 4096);
    let base = |rf: Value| json!({"model": "m", "messages": [{"role": "user", "content": "hi"}], "response_format": rf});

    let ok_obj = call(base(json!({"type": "json_object"}))).unwrap();
    assert_eq!(ok_obj["response_format"], json!({"type": "json_object"}));

    let ok_schema = call(base(json!({
        "type": "json_schema",
        "json_schema": {"name": "Schema-1_ok", "schema": {"type": "object", "properties": {"x": {"type": "integer"}}}}
    })))
    .unwrap();
    assert_eq!(
        ok_schema["response_format"]["json_schema"]["name"],
        "Schema-1_ok"
    );

    for bad in [
        json!({"type": "invalid"}),
        json!({"type": "json_schema", "json_schema": {"name": "bad name", "schema": {}}}),
        json!({"type": "json_schema", "json_schema": {"name": "ok", "schema": []}}),
        json!({"type": "json_schema", "json_schema": {"name": "ok", "schema": {"pad": "y".repeat(33_000)}}}),
    ] {
        assert!(call(base(bad)).is_err());
    }

    // tools limit stays at 16.
    let tools_17: Vec<Value> = (0..17)
        .map(|i| json!({"type": "function", "function": {"name": format!("fn_{i}"), "parameters": {"type": "object"}}}))
        .collect();
    assert!(
        call(json!({
            "messages": [{"role": "user", "content": "hi"}],
            "tools": tools_17
        }))
        .is_err()
    );
}
