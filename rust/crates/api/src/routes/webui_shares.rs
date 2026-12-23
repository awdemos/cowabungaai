//! WebUI public share link endpoints (hash-only token storage).

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Json,
    extract::{ConnectInfo, Extension, Path, Request, State, rejection::JsonRejection},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error, not_found_error};
use crate::routes::webui_chats::valid_pack2_id;
use crate::state::AppState;

const MAX_SHARE_MESSAGES: usize = 500;
const MAX_SHARE_BYTES: usize = 1_500_000;
const PUBLIC_RATE_LIMIT: usize = 60;
const PUBLIC_RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_PUBLIC_RATE_KEYS: usize = 10_000;

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn share_not_found() -> Response {
    not_found_error("Shared chat was not found or has been revoked")
}

#[derive(Clone, Default)]
pub struct PublicShareRateLimiter {
    windows: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}

impl PublicShareRateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check_rate(&self, key: &str) -> bool {
        self.check_rate_at(key, Instant::now())
    }

    fn check_rate_at(&self, key: &str, now: Instant) -> bool {
        let mut windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if !windows.contains_key(key) && windows.len() >= MAX_PUBLIC_RATE_KEYS {
            windows.retain(|_, dq| {
                dq.iter()
                    .any(|t| now.saturating_duration_since(*t) < PUBLIC_RATE_WINDOW)
            });
            if windows.len() >= MAX_PUBLIC_RATE_KEYS {
                return false;
            }
        }
        let dq = windows.entry(key.to_string()).or_default();
        while dq
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= PUBLIC_RATE_WINDOW)
        {
            dq.pop_front();
        }
        if dq.len() >= PUBLIC_RATE_LIMIT {
            return false;
        }
        dq.push_back(now);
        true
    }
}

pub async fn public_share_rate_limit_middleware(
    State(limiter): State<PublicShareRateLimiter>,
    request: Request,
    next: Next,
) -> Response {
    let key = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
        .or_else(|| {
            request
                .headers()
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.split(',').next())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "unknown".to_string());

    if !limiter.check_rate(&key) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            "Too many public share requests",
            None,
        );
    }
    next.run(request).await
}

pub fn sanitize_share_snapshot(thread: &Value) -> Result<Value, &'static str> {
    let Some(obj) = thread.as_object() else {
        return Err("Body must contain a 'thread' object");
    };
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, 200))
        .unwrap_or_else(|| "Shared chat".to_string());
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .map(|s| truncate_chars(s, 200))
        .unwrap_or_default();
    let system_prompt = obj
        .get("systemPrompt")
        .and_then(Value::as_str)
        .map(|s| truncate_chars(s, 8000))
        .unwrap_or_default();

    let mut messages = Vec::new();
    if let Some(arr) = obj.get("messages").and_then(Value::as_array) {
        for m in arr {
            let Some(mobj) = m.as_object() else {
                continue;
            };
            let Some(role) = mobj.get("role").and_then(Value::as_str) else {
                continue;
            };
            if role != "user" && role != "assistant" {
                continue;
            }
            let Some(content) = mobj.get("content").and_then(Value::as_str) else {
                continue;
            };
            if content.is_empty() {
                continue;
            }
            let mut msg = json!({
                "role": role,
                "content": truncate_chars(content, 20_000),
            });
            if let Some(reasoning) = mobj.get("reasoning").and_then(Value::as_str) {
                if !reasoning.is_empty() {
                    msg["reasoning"] = Value::String(truncate_chars(reasoning, 20_000));
                }
            }
            if let Some(m_model) = mobj.get("model").and_then(Value::as_str) {
                msg["model"] = Value::String(truncate_chars(m_model, 120));
            }
            if let Some(src_arr) = mobj.get("sources").and_then(Value::as_array) {
                let mut sources = Vec::new();
                for s in src_arr {
                    let Some(sobj) = s.as_object() else {
                        continue;
                    };
                    let url = sobj.get("url").and_then(Value::as_str).unwrap_or("");
                    if !(url.starts_with("http://") || url.starts_with("https://")) {
                        continue;
                    }
                    let stitle = sobj.get("title").and_then(Value::as_str).unwrap_or("");
                    sources.push(json!({
                        "title": truncate_chars(stitle, 200),
                        "url": truncate_chars(url, 1000),
                    }));
                    if sources.len() >= 12 {
                        break;
                    }
                }
                if !sources.is_empty() {
                    msg["sources"] = Value::Array(sources);
                }
            }
            messages.push(msg);
            if messages.len() >= MAX_SHARE_MESSAGES {
                break;
            }
        }
    }
    if messages.is_empty() {
        return Err("Shared chat has no messages");
    }

    let snapshot = json!({
        "title": title,
        "model": model,
        "systemPrompt": system_prompt,
        "messages": messages,
    });
    let size = serde_json::to_string(&snapshot)
        .map(|s| s.len())
        .unwrap_or(usize::MAX);
    if size > MAX_SHARE_BYTES {
        return Err("Shared chat snapshot exceeds 1.5 MB limit");
    }
    Ok(snapshot)
}

pub async fn create_share(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be JSON containing a 'thread' object");
    };
    let Some(thread) = body.get("thread") else {
        return invalid_request_error("Body must contain a 'thread' object");
    };
    let snapshot = match sanitize_share_snapshot(thread) {
        Ok(s) => s,
        Err(msg) => return invalid_request_error(msg),
    };
    let payload_json = match serde_json::to_string(&snapshot) {
        Ok(s) => s,
        Err(_) => return invalid_request_error("Failed to serialize share snapshot"),
    };
    let title = snapshot
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Shared chat")
        .to_string();

    let live = body.get("live").and_then(Value::as_bool).unwrap_or(false);
    let thread_id = match body.get("threadId") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_str().filter(|s| valid_pack2_id(s)) {
            Some(s) => Some(s.to_string()),
            None => return invalid_request_error("threadId must match [A-Za-z0-9_-]{1,80}"),
        },
    };

    let token = Uuid::new_v4().simple().to_string();
    let id = format!("share-{}", &Uuid::new_v4().simple().to_string()[..16]);
    let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
    let created_at = chrono::Utc::now().timestamp_millis();

    match state
        .storage
        .insert_share_full(
            &auth.user_id,
            &id,
            &token_hash,
            &title,
            &payload_json,
            created_at,
            live,
            thread_id.clone(),
        )
        .await
    {
        Ok(()) => (
            StatusCode::CREATED,
            Json(json!({
                "id": id,
                "token": token,
                "path": format!("/shared/{token}"),
                "title": title,
                "created_at": created_at,
                "live": live,
                "threadId": thread_id,
            })),
        )
            .into_response(),
        Err(err) => {
            tracing::warn!(error = %err, "insert_share storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to create share link",
                None,
            )
        }
    }
}

pub async fn list_shares(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state.storage.list_shares(&auth.user_id).await {
        Ok(rows) => {
            let shares: Vec<Value> = rows
                .into_iter()
                .map(|r| {
                    json!({
                        "id": r.id,
                        "title": r.title,
                        "created_at": r.created_at,
                        "is_active": r.is_active,
                        "live": r.live,
                        "thread_id": r.thread_id,
                    })
                })
                .collect();
            (StatusCode::OK, Json(json!({ "shares": shares }))).into_response()
        }
        Err(err) => {
            tracing::warn!(error = %err, "list_shares storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to list shares",
                None,
            )
        }
    }
}

pub async fn revoke_share(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    if !valid_pack2_id(&id) {
        return invalid_request_error("Invalid share id");
    }
    match state.storage.revoke_share(&auth.user_id, &id).await {
        Ok(true) => (StatusCode::OK, Json(json!({ "id": id, "deleted": true }))).into_response(),
        Ok(false) => not_found_error("Share was not found"),
        Err(err) => {
            tracing::warn!(error = %err, "revoke_share storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to revoke share",
                None,
            )
        }
    }
}

pub async fn get_public_share(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Response {
    if token.len() < 16 || token.len() > 64 || !token.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return share_not_found();
    }
    let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
    match state
        .storage
        .get_active_share_by_token_hash(&token_hash)
        .await
    {
        Ok(Some(row)) if row.is_active => {
            let payload: Value = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
            let title = payload
                .get("title")
                .cloned()
                .unwrap_or_else(|| json!("Shared chat"));
            let model = payload.get("model").cloned().unwrap_or_else(|| json!(""));
            let system_prompt = payload
                .get("systemPrompt")
                .cloned()
                .unwrap_or_else(|| json!(""));
            let messages = payload
                .get("messages")
                .cloned()
                .unwrap_or_else(|| json!([]));
            let comments: Vec<Value> = match state.storage.list_webui_comments(&row.id).await {
                Ok(rows) => rows
                    .into_iter()
                    .map(|c| {
                        json!({
                            "author": c.author,
                            "body": c.body,
                            "created_at": c.created_at,
                        })
                    })
                    .collect(),
                Err(_) => Vec::new(),
            };
            (
                StatusCode::OK,
                Json(json!({
                    "title": title,
                    "model": model,
                    "systemPrompt": system_prompt,
                    "messages": messages,
                    "created_at": row.created_at,
                    "shared": true,
                    "live": row.live,
                    "comments": comments,
                })),
            )
                .into_response()
        }
        Ok(_) => share_not_found(),
        Err(err) => {
            tracing::warn!(error = %err, "get_public_share storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to load shared chat",
                None,
            )
        }
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn public_rate_limiter_bounds_keys_and_enforces_60_per_window() {
        let limiter = PublicShareRateLimiter::new();
        for _ in 0..60 {
            assert!(limiter.check_rate("1.2.3.4"));
        }
        assert!(!limiter.check_rate("1.2.3.4"));
        assert!(limiter.check_rate("5.6.7.8"));

        let future = Instant::now() + Duration::from_secs(61);
        assert!(limiter.check_rate_at("1.2.3.4", future));

        let bounder = PublicShareRateLimiter::new();
        for i in 0..MAX_PUBLIC_RATE_KEYS {
            assert!(bounder.check_rate(&format!("ip-{i}")));
        }
        assert!(!bounder.check_rate("ip-overflow"));
    }

    #[test]
    fn snapshot_sanitizer_filters_and_truncates() {
        let long_content = "é".repeat(20_005);
        let snapshot = sanitize_share_snapshot(&json!({
            "title": "t".repeat(300),
            "model": "m",
            "systemPrompt": "sys",
            "messages": [
                {"role": "system", "content": "secret"},
                {"role": "user", "content": ""},
                {"role": "user", "content": long_content},
                {"role": "assistant", "content": "ok", "reasoning": "why", "tool_calls": [1]}
            ]
        }))
        .unwrap();
        assert_eq!(snapshot["title"].as_str().unwrap().chars().count(), 200);
        let msgs = snapshot["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["content"].as_str().unwrap().chars().count(), 20_000);
        assert_eq!(msgs[1]["reasoning"], "why");
        assert!(msgs[1].get("tool_calls").is_none());
        assert_eq!(
            snapshot["messages"].as_array().unwrap()[0]["content"],
            long_content[..long_content.len() - "é".repeat(5).len()]
        );

        assert!(sanitize_share_snapshot(&json!({"title": "x", "messages": []})).is_err());
    }
}

pub async fn update_share(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if !valid_pack2_id(&id) {
        return invalid_request_error("Invalid share id");
    }
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be JSON containing a 'thread' object");
    };
    if let Some(t) = body.get("title").filter(|v| !v.is_null()) {
        if t.as_str().is_none() {
            return invalid_request_error("title must be a string if present");
        }
    }
    let Some(thread) = body.get("thread") else {
        return invalid_request_error("Body must contain a 'thread' object");
    };
    let mut snapshot = match sanitize_share_snapshot(thread) {
        Ok(s) => s,
        Err(msg) => return invalid_request_error(msg),
    };
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, 200))
        .or_else(|| {
            snapshot
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "Shared chat".to_string());
    if let Some(obj) = snapshot.as_object_mut() {
        obj.insert("title".to_string(), Value::String(title.clone()));
    }
    let payload_json = match serde_json::to_string(&snapshot) {
        Ok(s) => s,
        Err(_) => return invalid_request_error("Failed to serialize share snapshot"),
    };

    match state
        .storage
        .update_share_payload(&auth.user_id, &id, &title, &payload_json)
        .await
    {
        Ok(true) => (StatusCode::OK, Json(json!({ "id": id, "updated": true }))).into_response(),
        Ok(false) => not_found_error("Share was not found"),
        Err(err) => {
            tracing::warn!(error = %err, "update_share storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to update share",
                None,
            )
        }
    }
}

pub async fn post_public_share_comment(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if token.len() < 16 || token.len() > 64 || !token.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return share_not_found();
    }
    let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
    let row = match state
        .storage
        .get_active_share_by_token_hash(&token_hash)
        .await
    {
        Ok(Some(r)) if r.is_active => r,
        Ok(_) => return share_not_found(),
        Err(err) => {
            tracing::warn!(error = %err, "comment share lookup error");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to load shared chat",
                None,
            );
        }
    };

    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }

    let author_raw = match body.get("author") {
        None | Some(Value::Null) => "",
        Some(v) => match v.as_str() {
            Some(s) => s.trim(),
            None => return invalid_request_error("author must be a string"),
        },
    };
    let author = if author_raw.is_empty() {
        "Guest".to_string()
    } else {
        if author_raw.chars().count() > 60 || author_raw.chars().any(char::is_control) {
            return invalid_request_error(
                "author must be 1..60 characters without control characters",
            );
        }
        author_raw.to_string()
    };

    let Some(body_raw) = body.get("body").and_then(Value::as_str) else {
        return invalid_request_error("body must be a string");
    };
    let comment_body = body_raw.trim();
    if comment_body.is_empty()
        || comment_body.chars().count() > 2000
        || comment_body
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return invalid_request_error("body must be 1..2000 characters without control characters");
    }

    let created_at = chrono::Utc::now().timestamp_millis();
    let uuid_hex = Uuid::new_v4().simple().to_string();
    let comment_id = format!("cmt-{}", &uuid_hex[..20]);
    let comment_row = cowabunga_db::storage::WebuiCommentRow {
        id: comment_id,
        share_id: row.id.clone(),
        author: author.clone(),
        body: comment_body.to_string(),
        created_at,
    };
    match state.storage.insert_webui_comment(comment_row).await {
        Ok(()) => (
            StatusCode::CREATED,
            Json(json!({
                "ok": true,
                "comment": {
                    "author": author,
                    "body": comment_body,
                    "created_at": created_at,
                }
            })),
        )
            .into_response(),
        Err(cowabunga_db::StorageError::Conflict(msg)) => error_response(
            StatusCode::CONFLICT,
            "invalid_request_error",
            if msg.is_empty() {
                "Comment limit reached for this share".to_string()
            } else {
                msg
            },
            None,
        ),
        Err(err) => {
            tracing::warn!(error = %err, "insert_webui_comment error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to post comment",
                None,
            )
        }
    }
}
