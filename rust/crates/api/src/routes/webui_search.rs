//! WebUI SearXNG web search tool endpoint with domain, time, PII and full-fetch options.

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
use crate::ssrf::{fetch_text_bounded, html_to_text};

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

fn valid_domain_entry(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 100
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

fn parse_domain_list(payload: &Value, key: &str) -> Result<Vec<String>, String> {
    match payload.get(key).filter(|v| !v.is_null()) {
        None => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            if arr.len() > 20 {
                return Err(format!("Field '{key}' may contain at most 20 domains"));
            }
            let mut out = Vec::new();
            for item in arr {
                match item.as_str() {
                    Some(s) if valid_domain_entry(s) => out.push(s.trim().to_ascii_lowercase()),
                    _ => return Err(format!("Field '{key}' contains an invalid domain")),
                }
            }
            Ok(out)
        }
        Some(_) => Err(format!("Field '{key}' must be an array of domains")),
    }
}

fn host_matches_domains(url_str: &str, domains: &[String]) -> bool {
    if domains.is_empty() {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(url_str) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    domains.iter().any(|d| {
        let d = d.trim_start_matches('.');
        !d.is_empty() && (host == d || host.ends_with(&format!(".{d}")))
    })
}

fn is_email_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-' | '@')
}

fn looks_like_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

/// Redact email addresses, 10-11 digit phone numbers and 9-digit SSN patterns.
fn redact_pii_text(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < n {
        let c = chars[i];
        let prev_email = i > 0 && is_email_char(chars[i - 1]);
        if is_email_char(c) && !prev_email {
            let mut end = i;
            while end < n && is_email_char(chars[end]) {
                end += 1;
            }
            let token: String = chars[i..end].iter().collect();
            if looks_like_email(&token) {
                out.push_str("[email]");
                i = end;
                continue;
            }
        }
        if c.is_ascii_digit() {
            let mut end = i;
            let mut digits = 0usize;
            while end < n {
                let ch = chars[end];
                if ch.is_ascii_digit() {
                    digits += 1;
                    end += 1;
                } else if matches!(ch, '-' | '.' | ' ' | '(' | ')') {
                    let mut probe = end;
                    while probe < n && matches!(chars[probe], '-' | '.' | ' ' | '(' | ')') {
                        probe += 1;
                    }
                    if probe < n && chars[probe].is_ascii_digit() && probe - end <= 3 {
                        end = probe;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            if digits == 10 || digits == 11 {
                out.push_str("[phone]");
                i = end;
                continue;
            }
            if digits == 9 {
                let slice: String = chars[i..end].iter().collect();
                let hyphen_ssn = slice.len() == 11
                    && slice.as_bytes().get(3) == Some(&b'-')
                    && slice.as_bytes().get(6) == Some(&b'-');
                if slice.len() == 9 || hyphen_ssn {
                    out.push_str("[ssn]");
                    i = end;
                    continue;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

async fn fetch_full_texts(urls: Vec<String>) -> Vec<Option<String>> {
    let futs = urls.into_iter().map(|u| async move {
        match fetch_text_bounded(&u, false, 600_000, Duration::from_secs(5)).await {
            Ok((status, raw)) if (200..300).contains(&status) => {
                let text = html_to_text(&raw, 3500);
                if text.chars().count() >= 120 {
                    Some(text)
                } else {
                    None
                }
            }
            _ => None,
        }
    });
    futures::future::join_all(futs).await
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

    let allowed_domains = match parse_domain_list(payload, "allowed_domains") {
        Ok(d) => d,
        Err(msg) => return invalid_request_error(msg),
    };
    let blocked_domains = match parse_domain_list(payload, "blocked_domains") {
        Ok(d) => d,
        Err(msg) => return invalid_request_error(msg),
    };
    let time_range = match payload.get("time_range").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::String(s)) if matches!(s.as_str(), "day" | "week" | "month" | "year") => {
            Some(s.as_str())
        }
        Some(_) => {
            return invalid_request_error("Field 'time_range' must be day, week, month, or year");
        }
    };
    let redact_pii = match payload.get("redact_pii").filter(|v| !v.is_null()) {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return invalid_request_error("Field 'redact_pii' must be a boolean"),
    };
    let fetch_full = match payload.get("fetch_full").filter(|v| !v.is_null()) {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return invalid_request_error("Field 'fetch_full' must be a boolean"),
    };

    let effective_query = if redact_pii {
        redact_pii_text(query)
    } else {
        query.to_string()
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
        .append_pair("q", &effective_query)
        .append_pair("format", "json");
    if let Some(tr) = time_range {
        url.query_pairs_mut().append_pair("time_range", tr);
    }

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
            if mapped.len() >= 40 {
                break;
            }
        }
    }

    mapped.retain(|item| {
        let u = item.get("url").and_then(Value::as_str).unwrap_or("");
        if !allowed_domains.is_empty() && !host_matches_domains(u, &allowed_domains) {
            return false;
        }
        if host_matches_domains(u, &blocked_domains) {
            return false;
        }
        true
    });
    mapped.truncate(max_results);

    if fetch_full {
        let count = mapped.len().min(3).min(max_results);
        let urls: Vec<String> = mapped
            .iter()
            .take(count)
            .filter_map(|m| m.get("url").and_then(Value::as_str).map(str::to_string))
            .collect();
        let texts = fetch_full_texts(urls).await;
        for (item, full) in mapped.iter_mut().take(count).zip(texts) {
            if let Some(text) = full {
                item["fullText"] = json!(text);
            }
        }
    }

    (
        StatusCode::OK,
        Json(json!({ "results": mapped, "engine": "searxng", "query": effective_query })),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pii_redaction_covers_email_phone_ssn() {
        let input = "Email bob.smith+dev@example.co.uk, call 415-555-0199 or (212) 555 0143, ssn 123-45-6789 or 987654321.";
        let redacted = redact_pii_text(input);
        assert!(!redacted.contains("example.co.uk"), "{redacted}");
        assert!(!redacted.contains("555"), "{redacted}");
        assert!(!redacted.contains("123-45-6789"), "{redacted}");
        assert!(!redacted.contains("987654321"), "{redacted}");
        assert!(redacted.contains("[email]"));
        assert!(redacted.contains("[phone]"));
        assert!(redacted.contains("[ssn]"));
        assert_eq!(
            redact_pii_text("order 12345 on 2024-06-01"),
            "order 12345 on 2024-06-01"
        );
    }

    #[test]
    fn domain_matching_respects_subdomains_only() {
        let domains = vec!["example.com".to_string()];
        assert!(host_matches_domains("https://example.com/a", &domains));
        assert!(host_matches_domains("https://docs.example.com/a", &domains));
        assert!(!host_matches_domains("https://notexample.com/a", &domains));
        assert!(!host_matches_domains(
            "https://evil-example.com/a",
            &domains
        ));
    }
}
