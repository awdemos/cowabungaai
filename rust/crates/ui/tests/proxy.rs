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
        "tools": [{"type": "function"}],
        "stream": false
    });
    let out = build_allowlisted_payload(&base, "def", 100, 32000, 128000, 32768, 4096).unwrap();
    let obj = out.as_object().unwrap();
    assert_eq!(obj.get("max_tokens").unwrap(), 32768);
    assert_eq!(obj.get("stream").unwrap(), &Value::Bool(true));
    assert!(obj.get("tools").is_none());
    assert!(obj.get("user").is_none());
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
