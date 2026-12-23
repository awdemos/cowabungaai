//! Axum server, session authentication, and hardened API proxy for the WebUI.

use std::collections::HashMap;
use std::convert::Infallible;
use std::env;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use futures::{StreamExt, stream::unfold};
use leptos::prelude::*;
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

use crate::app::App;

pub const SESSION_COOKIE: &str = "cb_session";
pub const SESSION_TTL_SECS: u64 = 24 * 60 * 60;
const MAX_LOGIN_BODY: usize = 16 * 1024;
const MAX_CHAT_BODY: usize = 256 * 1024;
const MAX_ERROR_BODY: usize = 64 * 1024;
const MAX_MODELS_BODY: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct Session {
    pub api_key: String,
    pub expires_at: Instant,
}

pub struct AppCfg {
    pub api_base: String,
    pub default_model: String,
    pub client: reqwest::Client,
    pub sessions: Mutex<HashMap<String, Session>>,
    pub sems: Mutex<HashMap<String, Arc<Semaphore>>>,
    pub global_sem: Arc<Semaphore>,
    pub per_caller_concurrency: usize,
    pub allowed_hosts: Vec<String>,
    pub rate_buckets: Mutex<HashMap<String, Vec<Instant>>>,
    pub login_rate_limit: usize,
    pub chat_rate_limit: usize,
    pub rate_window: Duration,
    pub login_timeout: Duration,
    pub models_timeout: Duration,
    pub chat_header_timeout: Duration,
    pub stream_idle_timeout: Duration,
    pub stream_max_duration: Duration,
    pub max_messages: usize,
    pub max_message_chars: usize,
    pub max_total_chars: usize,
    pub max_tokens_cap: i64,
    pub default_max_tokens: i64,
}

impl AppCfg {
    pub fn new(api_base: String, default_model: String) -> Self {
        Self {
            api_base: api_base.trim_end_matches('/').to_string(),
            default_model,
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .build()
                .expect("failed to build HTTP client"),
            sessions: Mutex::new(HashMap::new()),
            sems: Mutex::new(HashMap::new()),
            global_sem: Arc::new(Semaphore::new(4)),
            per_caller_concurrency: 2,
            allowed_hosts: default_allowed_hosts("127.0.0.1"),
            rate_buckets: Mutex::new(HashMap::new()),
            login_rate_limit: 15,
            chat_rate_limit: 30,
            rate_window: Duration::from_secs(60),
            login_timeout: Duration::from_secs(10),
            models_timeout: Duration::from_secs(15),
            chat_header_timeout: Duration::from_secs(120),
            stream_idle_timeout: Duration::from_secs(60),
            stream_max_duration: Duration::from_secs(15 * 60),
            max_messages: 100,
            max_message_chars: 32_000,
            max_total_chars: 128_000,
            max_tokens_cap: 32_768,
            default_max_tokens: 4_096,
        }
    }

    pub fn from_env() -> Self {
        let api_base = env::var("COWABUNGA_API_BASE_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
        let default_model = env::var("DEFAULT_MODEL")
            .unwrap_or_else(|_| "ThinkingCap-Qwen4-35B-A3B-Q4_K_M".to_string());
        let bind_addr =
            env::var("COWABUNGA_UI_BIND").unwrap_or_else(|_| "127.0.0.1:3000".to_string());
        let mut cfg = Self::new(api_base, default_model);
        let bind_host = bind_host_name(&bind_addr);
        let mut allowed = default_allowed_hosts(&bind_host);
        if let Ok(extra) = env::var("COWABUNGA_UI_ALLOWED_HOSTS") {
            for item in extra.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let h = strip_host_port(item).to_ascii_lowercase();
                if !h.is_empty() && !allowed.contains(&h) {
                    allowed.push(h);
                }
            }
        }
        cfg.allowed_hosts = allowed;
        cfg
    }
}

fn default_allowed_hosts(bind_host: &str) -> Vec<String> {
    let mut out = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    let bh = bind_host.to_ascii_lowercase();
    if !out.contains(&bh) && bh != "0.0.0.0" {
        out.push(bh);
    }
    out
}

fn bind_host_name(bind_addr: &str) -> String {
    strip_host_port(bind_addr).to_ascii_lowercase()
}

fn strip_host_port(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return rest[..end].to_string();
        }
        return s.to_string();
    }
    match s.rsplit_once(':') {
        Some((h, port)) if !h.contains(':') && port.chars().all(|c| c.is_ascii_digit()) => {
            h.to_string()
        }
        _ => s.to_string(),
    }
}

pub fn make_env_filter() -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,cowabunga_ui=info".into())
}

pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(make_env_filter())
        .try_init();
}

pub fn build_router(cfg: Arc<AppCfg>) -> Router {
    let api = Router::new()
        .route("/ui-api/models", get(models_proxy))
        .route("/ui-api/chat", post(chat_proxy));

    Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/login", get(login_page).post(login_post))
        .route("/logout", get(logout_handler).post(logout_handler))
        .route("/", get(index_handler))
        .route("/style.css", get(css_handler))
        .route("/app.js", get(js_handler))
        .merge(api)
        .layer(from_fn_with_state(cfg.clone(), security_mw))
        .layer(TraceLayer::new_for_http())
        .with_state(cfg)
}

fn lock_map<K, V>(m: &Mutex<HashMap<K, V>>) -> std::sync::MutexGuard<'_, HashMap<K, V>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

async fn security_mw(State(cfg): State<Arc<AppCfg>>, req: Request, next: Next) -> Response {
    if let Some(host_val) = req.headers().get(header::HOST) {
        let Ok(host_str) = host_val.to_str() else {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Invalid Host header",
                "invalid_host",
            );
        };
        let hostname = strip_host_port(host_str).to_ascii_lowercase();
        if !cfg.allowed_hosts.iter().any(|h| h == &hostname) {
            return error_response(
                StatusCode::FORBIDDEN,
                "Host header not allowed",
                "host_forbidden",
            );
        }
    }

    let method_is_state_change = matches!(
        *req.method(),
        axum::http::Method::POST
            | axum::http::Method::PUT
            | axum::http::Method::PATCH
            | axum::http::Method::DELETE
    );
    if method_is_state_change {
        let cross_site_fetch = req
            .headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.eq_ignore_ascii_case("cross-site"))
            .unwrap_or(false);
        if cross_site_fetch {
            return error_response(
                StatusCode::FORBIDDEN,
                "Cross-site request rejected",
                "csrf_rejected",
            );
        }
        if let Some(origin_val) = req.headers().get(header::ORIGIN) {
            let Ok(origin_str) = origin_val.to_str() else {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Invalid Origin header",
                    "csrf_rejected",
                );
            };
            if !origin_allowed(origin_str, req.headers(), &cfg.allowed_hosts) {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Cross-origin request rejected",
                    "csrf_rejected",
                );
            }
        }
    }

    next.run(req).await
}

fn origin_allowed(origin: &str, headers: &HeaderMap, allowed_hosts: &[String]) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("http://") {
        r
    } else if let Some(r) = lower.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if let Some(host_val) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        return authority == host_val.trim().to_ascii_lowercase();
    }
    let origin_host = strip_host_port(authority).to_ascii_lowercase();
    allowed_hosts.iter().any(|h| h == &origin_host)
}

fn openai_error_body(message: &str, code: &str) -> Value {
    json!({
        "error": {
            "message": message,
            "type": "invalid_request_error",
            "param": Value::Null,
            "code": code,
        }
    })
}

fn json_response(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, axum::Json(body)).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn error_response(status: StatusCode, message: &str, code: &str) -> Response {
    json_response(status, openai_error_body(message, code))
}

fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let p = part.trim();
        if let Some(v) = p.strip_prefix(name) {
            if let Some(val) = v.strip_prefix('=') {
                return Some(val.trim().to_string());
            }
        }
    }
    None
}

fn valid_session_for_key(cfg: &AppCfg, token: &str) -> Option<Session> {
    if token.is_empty() || token.len() > 128 {
        return None;
    }
    let now = Instant::now();
    let mut map = lock_map(&cfg.sessions);
    if map.get(token).is_some_and(|s| s.expires_at <= now) {
        map.remove(token);
        return None;
    }
    map.get(token).cloned()
}

fn find_valid_session(cfg: &AppCfg, headers: &HeaderMap) -> Option<(String, Session)> {
    let token = read_cookie(headers, SESSION_COOKIE)?;
    let sess = valid_session_for_key(cfg, &token)?;
    Some((token, sess))
}

struct CallerIdentity {
    key: String,
    sem_key: String,
}

fn caller_identity(cfg: &AppCfg, headers: &HeaderMap) -> Option<CallerIdentity> {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(bearer) = auth.strip_prefix("Bearer ") {
            let token = bearer.trim();
            if !token.is_empty() && token.len() <= 512 {
                return Some(CallerIdentity {
                    key: token.to_string(),
                    sem_key: format!("bearer:{}", &token[..token.len().min(64)]),
                });
            }
        }
    }
    find_valid_session(cfg, headers).map(|(token, sess)| CallerIdentity {
        key: sess.api_key,
        sem_key: format!("session:{}", token),
    })
}

fn caller_semaphore(cfg: &AppCfg, sem_key: &str) -> Arc<Semaphore> {
    let mut map = lock_map(&cfg.sems);
    if map.len() > 512 {
        map.retain(|_, v| Arc::strong_count(v) > 1);
    }
    map.entry(sem_key.to_string())
        .or_insert_with(|| Arc::new(Semaphore::new(cfg.per_caller_concurrency)))
        .clone()
}

fn rate_limited(cfg: &AppCfg, bucket_key: &str, max_hits: usize) -> bool {
    if max_hits == 0 {
        return false;
    }
    let now = Instant::now();
    let window = cfg.rate_window;
    let mut buckets = lock_map(&cfg.rate_buckets);
    if buckets.len() > 4096 {
        buckets.retain(|_, times| times.iter().any(|t| now.duration_since(*t) < window));
    }
    let times = buckets.entry(bucket_key.to_string()).or_default();
    times.retain(|t| now.duration_since(*t) < window);
    if times.len() >= max_hits {
        return true;
    }
    times.push(now);
    false
}

fn client_bucket_id(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() < 64)
        .unwrap_or("local")
        .to_string()
}

async fn healthz_handler() -> Response {
    json_response(StatusCode::OK, json!({ "status": "ok" }))
}

async fn css_handler() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/css; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(CSS))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn js_handler() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(JS))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn index_handler(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    if find_valid_session(&cfg, &headers).is_none() {
        return Redirect::to("/login").into_response();
    }
    let default_model = cfg.default_model.clone();
    let html = view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8"/>
                <meta name="viewport" content="width=device-width, initial-scale=1"/>
                <title>"CowabungaAI"</title>
                <link rel="stylesheet" href="/style.css"/>
            </head>
            <body>
                <App default_model=default_model/>
            </body>
        </html>
    }
    .to_html();
    let mut resp = Html(html).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn login_page() -> Html<&'static str> {
    Html(LOGIN_HTML)
}

fn extract_login_key(content_type: &str, bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    if content_type
        .to_ascii_lowercase()
        .starts_with("application/json")
    {
        let val: Value = serde_json::from_str(text).ok()?;
        return val.get("api_key")?.as_str().map(|s| s.trim().to_string());
    }
    if content_type
        .to_ascii_lowercase()
        .starts_with("application/x-www-form-urlencoded")
    {
        for pair in text.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "api_key" {
                    return Some(url_decode(v));
                }
            }
        }
    }
    None
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

async fn login_post(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let bucket = format!("login:{}", client_bucket_id(req.headers()));
    if rate_limited(&cfg, &bucket, cfg.login_rate_limit) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many login attempts, try again later",
            "rate_limited",
        );
    }
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let is_json = content_type
        .to_ascii_lowercase()
        .starts_with("application/json");
    let body_bytes = match to_bytes(req.into_body(), MAX_LOGIN_BODY).await {
        Ok(b) => b,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Invalid login body",
                "invalid_body",
            );
        }
    };
    let key = extract_login_key(&content_type, &body_bytes)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if key.is_empty() || key.len() > 512 {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "A valid API key is required",
            "invalid_api_key",
        );
    }

    let send_fut = cfg
        .client
        .get(format!("{}/openai/v1/models", cfg.api_base))
        .bearer_auth(&key)
        .send();
    let upstream = tokio::time::timeout(cfg.login_timeout, send_fut).await;
    match upstream {
        Ok(Ok(resp)) if resp.status() == StatusCode::OK => {
            let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let session = Session {
                api_key: key,
                expires_at: Instant::now() + Duration::from_secs(SESSION_TTL_SECS),
            };
            lock_map(&cfg.sessions).insert(token.clone(), session);
            let cookie = format!(
                "{}={}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}",
                SESSION_COOKIE, token, SESSION_TTL_SECS
            );
            if is_json {
                let mut resp = json_response(StatusCode::OK, json!({ "ok": true }));
                if let Ok(hv) = HeaderValue::from_str(&cookie) {
                    resp.headers_mut().insert(header::SET_COOKIE, hv);
                }
                return resp;
            }
            let mut resp = Redirect::to("/").into_response();
            if let Ok(hv) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert(header::SET_COOKIE, hv);
            }
            resp
        }
        Ok(Ok(resp)) => {
            let status = resp.status();
            tracing::warn!(status = %status, "login key validation rejected by upstream");
            error_response(
                StatusCode::UNAUTHORIZED,
                "Invalid API key",
                "invalid_api_key",
            )
        }
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "login key validation transport error");
            error_response(
                StatusCode::BAD_GATEWAY,
                "Could not reach model service to validate API key",
                "upstream_unreachable",
            )
        }
        Err(_) => {
            tracing::warn!("login key validation timed out");
            error_response(
                StatusCode::BAD_GATEWAY,
                "Timed out validating API key against model service",
                "upstream_timeout",
            )
        }
    }
}

async fn logout_handler(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    if let Some(token) = read_cookie(&headers, SESSION_COOKIE) {
        lock_map(&cfg.sessions).remove(&token);
    }
    let cookie = format!(
        "{}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0",
        SESSION_COOKIE
    );
    let mut resp = json_response(StatusCode::OK, json!({ "ok": true }));
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

fn scrub_text(text: &str, api_base: &str, max_chars: usize) -> String {
    let mut s = if !api_base.is_empty() {
        text.replace(api_base, "upstream service")
    } else {
        text.to_string()
    };
    if s.contains("http://") || s.contains("https://") {
        // Strip any remaining absolute URLs from upstream error strings.
        let mut out = String::with_capacity(s.len());
        for word in s.split_inclusive(char::is_whitespace) {
            let trimmed = word.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                if let Some(idx) = word.find("http") {
                    out.push_str(&word[..idx]);
                }
                out.push_str("[redacted-url]");
                if word.chars().last().is_some_and(char::is_whitespace) {
                    out.push(' ');
                }
            } else {
                out.push_str(word);
            }
        }
        s = out;
    }
    let filtered: String = s
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(max_chars)
        .collect();
    filtered.trim().to_string()
}

fn sanitize_error_body(status: StatusCode, raw: &[u8], api_base: &str) -> Value {
    let fallback_code = status.as_u16();
    if let Ok(val) = serde_json::from_slice::<Value>(raw) {
        let err_obj = val.get("error");
        let msg_opt = err_obj
            .and_then(|e| e.get("message").and_then(Value::as_str))
            .or_else(|| err_obj.and_then(Value::as_str))
            .or_else(|| val.get("message").and_then(Value::as_str));
        if let Some(msg) = msg_opt {
            let clean = scrub_text(msg, api_base, 600);
            if !clean.is_empty() {
                let err_type = err_obj
                    .and_then(|e| e.get("type").and_then(Value::as_str))
                    .filter(|t| !t.is_empty() && t.len() < 64)
                    .unwrap_or("upstream_error");
                let param = err_obj
                    .and_then(|e| e.get("param").cloned())
                    .filter(|p| p.is_null() || p.is_string())
                    .unwrap_or(Value::Null);
                let code = err_obj
                    .and_then(|e| e.get("code").cloned())
                    .filter(|c| c.is_string() || c.is_i64() || c.is_u64() || c.is_null())
                    .unwrap_or(Value::from(fallback_code));
                return json!({
                    "error": {
                        "message": clean,
                        "type": err_type,
                        "param": param,
                        "code": code,
                    }
                });
            }
        }
    }
    json!({
        "error": {
            "message": format!("Upstream request failed (HTTP {})", fallback_code),
            "type": "upstream_error",
            "param": Value::Null,
            "code": fallback_code,
        }
    })
}

async fn read_body_bounded(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, reqwest::Error> {
    let mut out: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(item) = stream.next().await {
        let chunk = item?;
        let remaining = max_bytes.saturating_sub(out.len());
        if chunk.len() > remaining {
            out.extend_from_slice(&chunk[..remaining]);
            break;
        }
        out.extend_from_slice(&chunk);
        if out.len() >= max_bytes {
            break;
        }
    }
    Ok(out)
}

async fn models_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let Some(caller) = caller_identity(&cfg, &headers) else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Authentication required",
            "unauthorized",
        );
    };
    let fut = cfg
        .client
        .get(format!("{}/openai/v1/models", cfg.api_base))
        .bearer_auth(&caller.key)
        .send();
    let resp = match tokio::time::timeout(cfg.models_timeout, fut).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "models proxy upstream transport error");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Model service unavailable",
                "upstream_unreachable",
            );
        }
        Err(_) => {
            tracing::warn!("models proxy upstream header timeout");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Model service timed out",
                "upstream_timeout",
            );
        }
    };

    let status = resp.status();
    let read_fut = read_body_bounded(resp, MAX_MODELS_BODY);
    let raw = match tokio::time::timeout(cfg.models_timeout, read_fut).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "models proxy failed reading upstream body");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Failed reading model service response",
                "upstream_error",
            );
        }
        Err(_) => {
            tracing::warn!("models proxy upstream body read timed out");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Timed out reading model service response",
                "upstream_timeout",
            );
        }
    };

    if !status.is_success() {
        tracing::warn!(status = %status, "models proxy upstream non-success status");
        let body = sanitize_error_body(status, &raw, &cfg.api_base);
        return json_response(status, body);
    }

    match serde_json::from_slice::<Value>(&raw) {
        Ok(val) => json_response(StatusCode::OK, val),
        Err(err) => {
            tracing::warn!(error = %err, "models proxy upstream returned invalid JSON");
            error_response(
                StatusCode::BAD_GATEWAY,
                "Model service returned an invalid response",
                "upstream_invalid_json",
            )
        }
    }
}

pub fn build_allowlisted_payload(
    body: &Value,
    default_model: &str,
    max_messages: usize,
    max_message_chars: usize,
    max_total_chars: usize,
    max_tokens_cap: i64,
    default_max_tokens: i64,
) -> Result<Value, String> {
    let obj = body
        .as_object()
        .ok_or_else(|| "request body must be a JSON object".to_string())?;
    let mut clean = Map::new();

    match obj.get("model") {
        None | Some(Value::Null) => {
            clean.insert("model".into(), Value::String(default_model.to_string()));
        }
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                clean.insert("model".into(), Value::String(default_model.to_string()));
            } else if s.len() > 200 || s.chars().any(char::is_control) {
                return Err("model is invalid".to_string());
            } else {
                clean.insert("model".into(), Value::String(s.clone()));
            }
        }
        _ => return Err("model must be a string".to_string()),
    }

    let msgs = obj
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| "messages must be an array".to_string())?;
    if msgs.is_empty() {
        return Err("messages must not be empty".to_string());
    }
    if msgs.len() > max_messages {
        return Err(format!("messages count exceeds limit of {}", max_messages));
    }
    let mut total_chars = 0usize;
    let mut clean_msgs = Vec::with_capacity(msgs.len());
    for m in msgs {
        let mo = m
            .as_object()
            .ok_or_else(|| "each message must be an object".to_string())?;
        let role = mo
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| "message role must be a string".to_string())?;
        if !matches!(role, "system" | "user" | "assistant" | "developer") {
            return Err("message role is not allowed".to_string());
        }
        let content = mo
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| "message content must be a string".to_string())?;
        let chars = content.chars().count();
        if chars > max_message_chars {
            return Err(format!(
                "message exceeds maximum length of {} characters",
                max_message_chars
            ));
        }
        total_chars += chars;
        if total_chars > max_total_chars {
            return Err("total prompt size exceeds limit".to_string());
        }
        clean_msgs.push(json!({ "role": role, "content": content }));
    }
    clean.insert("messages".into(), Value::Array(clean_msgs));

    let max_tokens = match obj.get("max_tokens") {
        None | Some(Value::Null) => default_max_tokens,
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| "max_tokens must be an integer".to_string())?;
            if n < 1 {
                return Err("max_tokens must be >= 1".to_string());
            }
            n.min(max_tokens_cap)
        }
    };
    clean.insert("max_tokens".into(), Value::from(max_tokens));

    if let Some(v) = obj.get("temperature").filter(|v| !v.is_null()) {
        let f = v
            .as_f64()
            .filter(|f| f.is_finite() && (0.0..=2.0).contains(f))
            .ok_or_else(|| "temperature must be a number between 0 and 2".to_string())?;
        clean.insert("temperature".into(), Value::from(f));
    }
    if let Some(v) = obj.get("top_p").filter(|v| !v.is_null()) {
        let f = v
            .as_f64()
            .filter(|f| f.is_finite() && (0.0..=1.0).contains(f))
            .ok_or_else(|| "top_p must be a number between 0 and 1".to_string())?;
        clean.insert("top_p".into(), Value::from(f));
    }
    if let Some(v) = obj.get("reasoning_effort").filter(|v| !v.is_null()) {
        let s = v
            .as_str()
            .filter(|s| matches!(*s, "low" | "high" | "xhigh" | "off" | "none"))
            .ok_or_else(|| {
                "reasoning_effort must be one of low, high, xhigh, off, none".to_string()
            })?;
        clean.insert("reasoning_effort".into(), Value::String(s.to_string()));
    }
    if let Some(v) = obj.get("stream") {
        if !v.is_boolean() {
            return Err("stream must be a boolean".to_string());
        }
    }
    clean.insert("stream".into(), Value::Bool(true));
    Ok(Value::Object(clean))
}

fn sse_error_bytes(message: &str) -> Bytes {
    let payload = json!({
        "error": {
            "message": message,
            "type": "upstream_error",
            "param": Value::Null,
            "code": "stream_interrupted",
        }
    })
    .to_string();
    Bytes::from(format!("data: {}\n\n", payload))
}

struct StreamState {
    stream: futures::stream::BoxStream<'static, Result<Bytes, reqwest::Error>>,
    idle_timeout: Duration,
    deadline: Instant,
    finished: bool,
    _global_permit: tokio::sync::OwnedSemaphorePermit,
    _caller_permit: tokio::sync::OwnedSemaphorePermit,
}

async fn chat_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let Some(caller) = caller_identity(&cfg, req.headers()) else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Authentication required",
            "unauthorized",
        );
    };
    let rate_key = format!("chat:{}", caller.sem_key);
    if rate_limited(&cfg, &rate_key, cfg.chat_rate_limit) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Request rate limit exceeded, try again shortly",
            "rate_limited",
        );
    }

    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !content_type.starts_with("application/json") {
        return error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
            "unsupported_media_type",
        );
    }

    let global_permit = match cfg.global_sem.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            return error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "Server is at maximum concurrent generations, try again shortly",
                "concurrency_limit",
            );
        }
    };
    let caller_sem = caller_semaphore(&cfg, &caller.sem_key);
    let caller_permit = match caller_sem.try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            return error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many concurrent generations for this user, try again shortly",
                "concurrency_limit",
            );
        }
    };

    let body_bytes = match to_bytes(req.into_body(), MAX_CHAT_BODY).await {
        Ok(b) => b,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Request body is too large or invalid",
                "body_too_large",
            );
        }
    };
    let parsed: Value = match serde_json::from_slice(&body_bytes) {
        Ok(v) => v,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Request body must be valid JSON",
                "invalid_json",
            );
        }
    };
    let payload = match build_allowlisted_payload(
        &parsed,
        &cfg.default_model,
        cfg.max_messages,
        cfg.max_message_chars,
        cfg.max_total_chars,
        cfg.max_tokens_cap,
        cfg.default_max_tokens,
    ) {
        Ok(p) => p,
        Err(msg) => return error_response(StatusCode::BAD_REQUEST, &msg, "invalid_request"),
    };

    let fut = cfg
        .client
        .post(format!("{}/openai/v1/chat/completions", cfg.api_base))
        .bearer_auth(&caller.key)
        .json(&payload)
        .send();
    let resp = match tokio::time::timeout(cfg.chat_header_timeout, fut).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "chat proxy upstream transport error");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Model service unavailable",
                "upstream_unreachable",
            );
        }
        Err(_) => {
            tracing::warn!("chat proxy upstream header acquisition timed out");
            return error_response(
                StatusCode::GATEWAY_TIMEOUT,
                "Model service timed out before starting response",
                "upstream_timeout",
            );
        }
    };

    let status = resp.status();
    if !status.is_success() {
        tracing::warn!(status = %status, "chat proxy upstream non-success status");
        let read_fut = read_body_bounded(resp, MAX_ERROR_BODY);
        let raw = tokio::time::timeout(Duration::from_secs(5), read_fut)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let body = sanitize_error_body(status, &raw, &cfg.api_base);
        return json_response(status, body);
    }

    let stream_state = StreamState {
        stream: resp.bytes_stream().boxed(),
        idle_timeout: cfg.stream_idle_timeout,
        deadline: Instant::now() + cfg.stream_max_duration,
        finished: false,
        _global_permit: global_permit,
        _caller_permit: caller_permit,
    };

    let out_stream = unfold(stream_state, |mut st| async move {
        if st.finished {
            return None;
        }
        let now = Instant::now();
        if now >= st.deadline {
            st.finished = true;
            return Some((
                Ok::<Bytes, Infallible>(sse_error_bytes("Response deadline exceeded")),
                st,
            ));
        }
        let remaining = st.deadline.saturating_duration_since(now);
        let wait = st.idle_timeout.min(remaining);
        match tokio::time::timeout(wait, st.stream.next()).await {
            Ok(Some(Ok(chunk))) => Some((Ok(chunk), st)),
            Ok(Some(Err(err))) => {
                tracing::warn!(error = %err, "chat proxy upstream stream read error");
                st.finished = true;
                Some((
                    Ok(sse_error_bytes(
                        "Upstream stream interrupted before completion",
                    )),
                    st,
                ))
            }
            Ok(None) => {
                st.finished = true;
                None
            }
            Err(_) => {
                st.finished = true;
                if remaining <= st.idle_timeout {
                    tracing::warn!("chat proxy stream exceeded overall deadline");
                    Some((Ok(sse_error_bytes("Response deadline exceeded")), st))
                } else {
                    tracing::warn!("chat proxy stream idle timeout");
                    Some((
                        Ok(sse_error_bytes("Upstream stream stalled (idle timeout)")),
                        st,
                    ))
                }
            }
        }
    });

    let mut resp_out = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(out_stream))
        .unwrap_or_else(|_| {
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to start response stream",
                "internal_error",
            )
        });
    resp_out.headers_mut().remove("content-length");
    resp_out
}

pub fn default_bind_addr(raw: Option<String>) -> String {
    raw.unwrap_or_else(|| "127.0.0.1:3000".to_string())
}

pub async fn serve_from_env() {
    init_tracing();
    let cfg = Arc::new(AppCfg::from_env());
    let bind_addr = default_bind_addr(env::var("COWABUNGA_UI_BIND").ok());
    let app = build_router(cfg);
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .expect("failed to bind UI listener");
    let local = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| bind_addr.clone());
    tracing::info!("CowabungaAI Rust WebUI listening on {}", local);
    axum::serve(listener, app).await.expect("UI server error");
}

const CSS: &str = include_str!("style.css");
const JS: &str = include_str!("app.js");

const LOGIN_HTML: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8"/>
  <meta name="viewport" content="width=device-width, initial-scale=1"/>
  <title>Sign in - CowabungaAI</title>
  <link rel="stylesheet" href="/style.css"/>
</head>
<body class="login-body">
  <main class="login-card">
    <h1>CowabungaAI</h1>
    <p class="sub">Sign in with your CowabungaAI API key to start chatting.</p>
    <form id="login-form" method="post" action="/login">
      <label for="api-key">API key</label>
      <input id="api-key" name="api_key" type="password" autocomplete="current-password" required minlength="1" maxlength="512" placeholder="cb-... or your API key"/>
      <button id="login-submit" type="submit">Sign in</button>
    </form>
    <p id="login-error" class="login-error" role="alert" hidden></p>
    <p class="hint">Your key is verified with the CowabungaAI API and stored only in server memory for this session.</p>
  </main>
  <script>
    (function () {
      const form = document.getElementById('login-form');
      const input = document.getElementById('api-key');
      const errEl = document.getElementById('login-error');
      form.addEventListener('submit', async function (e) {
        e.preventDefault();
        errEl.hidden = true;
        try {
          const r = await fetch('/login', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ api_key: input.value.trim() })
          });
          if (r.ok) {
            window.location.assign('/');
            return;
          }
          const data = await r.json().catch(function () { return null; });
          errEl.textContent = (data && data.error && data.error.message) || ('Sign in failed (HTTP ' + r.status + ')');
          errEl.hidden = false;
        } catch (err) {
          errEl.textContent = 'Could not reach the server. Try again.';
          errEl.hidden = false;
        }
      });
    })();
  </script>
</body>
</html>"##;
