//! WebUI SearXNG web search tool endpoint.

use std::collections::{HashMap, VecDeque};
use std::env;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Json,
    extract::{Extension, Request, State, rejection::JsonRejection},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error};

pub const DEFAULT_SEARCH_BASE_URL: &str = "http://127.0.0.1:18080";
const SEARCH_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_SEARCH_BODY_BYTES: usize = 512 * 1024;
const WEB_SEARCH_RATE_LIMIT: usize = 30;
const WEB_SEARCH_RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_WEB_SEARCH_KEYS: usize = 4096;

fn search_unavailable() -> Response {
    error_response(
        StatusCode::BAD_GATEWAY,
        "server_error",
        "Web search service is unavailable",
        None,
    )
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Core web search logic parameterized by base URL for deterministic tests.
pub async fn web_search_inner(payload: &Value, search_base: &str) -> Response {
    if !payload.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let Some(query) = payload
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|q| !q.is_empty() && q.chars().count() <= 400 && !q.chars().any(char::is_control))
    else {
        return invalid_request_error(
            "Field 'query' must be 1..400 characters without control characters",
        );
    };
    let max_results = match payload.get("max_results").filter(|v| !v.is_null()) {
        None => 5usize,
        Some(v) => match v.as_i64() {
            Some(n) if (1..=8).contains(&n) => n as usize,
            _ => {
                return invalid_request_error("Field 'max_results' must be an integer from 1 to 8");
            }
        },
    };

    let mut url = match reqwest::Url::parse(search_base) {
        Ok(u) if u.scheme() == "http" || u.scheme() == "https" => u,
        _ => {
            tracing::warn!("invalid COWABUNGA_SEARCH_BASE_URL configuration");
            return search_unavailable();
        }
    };
    if url.path().is_empty() || url.path() == "/" {
        url.set_path("/search");
    }
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("format", "json");

    let client = match reqwest::Client::builder()
        .timeout(SEARCH_TIMEOUT)
        .connect_timeout(Duration::from_secs(4))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(error = %err.without_url(), "failed to build web search HTTP client");
            return search_unavailable();
        }
    };

    let fetch = async {
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        if !resp.status().is_success() {
            return Err(format!("upstream status {}", resp.status().as_u16()));
        }
        let mut buf = Vec::new();
        let mut resp = resp;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| e.without_url().to_string())?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_SEARCH_BODY_BYTES {
                return Err("search response exceeded byte limit".to_string());
            }
            buf.extend_from_slice(&chunk);
        }
        let parsed: Value =
            serde_json::from_slice(&buf).map_err(|e| format!("invalid JSON: {e}"))?;
        Ok::<Value, String>(parsed)
    };

    let parsed = match tokio::time::timeout(SEARCH_TIMEOUT, fetch).await {
        Ok(Ok(v)) => v,
        Ok(Err(msg)) => {
            tracing::warn!(error = %msg, "SearXNG request failed");
            return search_unavailable();
        }
        Err(_) => {
            tracing::warn!("SearXNG request timed out");
            return search_unavailable();
        }
    };

    let mut mapped = Vec::new();
    if let Some(items) = parsed.get("results").and_then(Value::as_array) {
        for item in items {
            let Some(url_str) = item.get("url").and_then(Value::as_str) else {
                continue;
            };
            if !url_str.starts_with("http://") && !url_str.starts_with("https://") {
                continue;
            }
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .map(|s| truncate_chars(s, 200))
                .unwrap_or_default();
            let content = item
                .get("content")
                .and_then(Value::as_str)
                .map(|s| truncate_chars(s, 600))
                .unwrap_or_default();
            mapped.push(json!({
                "title": title,
                "url": truncate_chars(url_str, 2048),
                "content": content,
            }));
            if mapped.len() >= max_results {
                break;
            }
        }
    }

    (
        StatusCode::OK,
        Json(json!({ "results": mapped, "engine": "searxng" })),
    )
        .into_response()
}

pub async fn web_search(
    Extension(_auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    let base = env::var("COWABUNGA_SEARCH_BASE_URL")
        .unwrap_or_else(|_| DEFAULT_SEARCH_BASE_URL.to_string());
    web_search_inner(&body, &base).await
}

#[derive(Clone, Default)]
pub struct WebSearchRateLimiter {
    windows: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}

impl WebSearchRateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check_rate(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if !windows.contains_key(key) && windows.len() >= MAX_WEB_SEARCH_KEYS {
            windows.retain(|_, dq| {
                dq.iter()
                    .any(|t| now.saturating_duration_since(*t) < WEB_SEARCH_RATE_WINDOW)
            });
            if windows.len() >= MAX_WEB_SEARCH_KEYS {
                return false;
            }
        }
        let dq = windows.entry(key.to_string()).or_default();
        while dq
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= WEB_SEARCH_RATE_WINDOW)
        {
            dq.pop_front();
        }
        if dq.len() >= WEB_SEARCH_RATE_LIMIT {
            return false;
        }
        dq.push_back(now);
        true
    }
}

pub async fn web_search_rate_limit_middleware(
    State(limiter): State<WebSearchRateLimiter>,
    request: Request,
    next: Next,
) -> Response {
    let key = request
        .extensions()
        .get::<AuthUser>()
        .map(|u| u.api_key_id.clone())
        .unwrap_or_else(|| "unknown-key".to_string());
    if !limiter.check_rate(&key) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            "Web search rate limit exceeded (30 requests per minute)",
            None,
        );
    }
    next.run(request).await
}
