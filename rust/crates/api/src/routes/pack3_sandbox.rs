//! Pack 3 code sandbox proxy with per-user rate limiting.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    Json,
    extract::{Extension, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error};
use crate::state::AppState;

const RATE_LIMIT: usize = 30;
const RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_RATE_KEYS: usize = 4096;
const MAX_UPSTREAM_BYTES: usize = 8 * 1024 * 1024;

static SANDBOX_RATE: OnceLock<Mutex<HashMap<String, VecDeque<Instant>>>> = OnceLock::new();

fn check_rate(key: &str) -> bool {
    let store = SANDBOX_RATE.get_or_init(|| Mutex::new(HashMap::new()));
    let now = Instant::now();
    let mut map = store.lock().unwrap_or_else(|e| e.into_inner());
    if !map.contains_key(key) && map.len() >= MAX_RATE_KEYS {
        map.retain(|_, dq| {
            dq.iter()
                .any(|t| now.saturating_duration_since(*t) < RATE_WINDOW)
        });
        if map.len() >= MAX_RATE_KEYS {
            return false;
        }
    }
    let dq = map.entry(key.to_string()).or_default();
    while dq
        .front()
        .is_some_and(|t| now.saturating_duration_since(*t) >= RATE_WINDOW)
    {
        dq.pop_front();
    }
    if dq.len() >= RATE_LIMIT {
        return false;
    }
    dq.push_back(now);
    true
}

fn sandbox_unavailable() -> Response {
    error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "server_error",
        "Code sandbox service is unavailable",
        Some(json!("sandbox_unavailable")),
    )
}

fn truncate_clean(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(max)
        .collect()
}

/// Proxy a code run to the sandbox sidecar, parameterized by base URL for tests.
pub async fn run_code_inner(sandbox_base: &str, code: &str, timeout_secs: u64) -> Response {
    let url = format!("{}/run", sandbox_base.trim_end_matches('/'));
    if reqwest::Url::parse(&url).is_err() {
        return sandbox_unavailable();
    }
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.saturating_add(12)))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(_) => return sandbox_unavailable(),
    };

    let resp = client
        .post(&url)
        .json(&json!({ "code": code, "timeout_secs": timeout_secs }))
        .send()
        .await;
    let Ok(resp) = resp else {
        return sandbox_unavailable();
    };
    let status = resp.status();
    let mut resp = resp;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        match tokio::time::timeout(
            Duration::from_secs(timeout_secs.saturating_add(12)),
            resp.chunk(),
        )
        .await
        {
            Ok(Ok(Some(chunk))) => {
                if buf.len().saturating_add(chunk.len()) > MAX_UPSTREAM_BYTES {
                    break;
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(Ok(None)) => break,
            _ => return sandbox_unavailable(),
        }
    }

    let text = String::from_utf8_lossy(&buf).into_owned();
    if status.is_success() {
        if let Ok(val) = serde_json::from_slice::<Value>(&buf) {
            return (StatusCode::OK, Json(val)).into_response();
        }
        return sandbox_unavailable();
    }

    let upstream_status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let detail = serde_json::from_slice::<Value>(&buf)
        .ok()
        .and_then(|v| {
            v.get("error")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if text.trim().is_empty() {
                format!("Sandbox returned status {}", status.as_u16())
            } else {
                text
            }
        });
    error_response(
        upstream_status,
        "server_error",
        truncate_clean(&detail, 200),
        None,
    )
}

pub async fn run_code(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object with 'code'");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let Some(code) = body.get("code").and_then(Value::as_str) else {
        return invalid_request_error("Field 'code' must be a string");
    };
    let code_len = code.chars().count();
    if !(1..=50_000).contains(&code_len) {
        return invalid_request_error("Field 'code' must be 1..50000 characters");
    }
    let timeout_secs = match body.get("timeoutSecs").filter(|v| !v.is_null()) {
        None => 15u64,
        Some(v) => match v.as_u64() {
            Some(n) if (1..=30).contains(&n) => n,
            _ => {
                return invalid_request_error(
                    "Field 'timeoutSecs' must be an integer from 1 to 30",
                );
            }
        },
    };
    if let Some(lang) = body.get("language").filter(|v| !v.is_null()) {
        if lang.as_str() != Some("python") {
            return invalid_request_error("Field 'language' only supports 'python'");
        }
    }

    if !check_rate(&auth.user_id) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            "Code sandbox rate limit exceeded (30 requests per minute)",
            None,
        );
    }

    run_code_inner(&state.pack3.sidecars.sandbox_base, code, timeout_secs).await
}
