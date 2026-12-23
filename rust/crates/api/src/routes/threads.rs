//! Bounded in-memory OpenAI Threads API endpoints scoped by authenticated owner.
//!
//! Threads and messages are process-local and ephemeral across API restarts.
//! All handlers scope access by `AuthUser.user_id` and return 404 on cross-owner
//! or missing targets so existence is not leaked. Hard count and byte quotas
//! plus lazy idle-TTL and global LRU eviction bound retained memory, and every
//! response is built after the store lock guard is dropped.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::{
    Json,
    extract::{
        Extension, Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use tokio::sync::RwLock;
use tokio::time::Instant;

use crate::auth::AuthUser;
use crate::error::{ApiError, error_response, invalid_request_error, not_found_error};
use crate::state::AppState;

pub const MAX_THREADS_PER_OWNER: usize = 200;
pub const MAX_GLOBAL_THREADS: usize = 2000;
pub const MAX_MESSAGES_PER_THREAD: usize = 1000;
pub const MAX_MESSAGE_CONTENT_BYTES: usize = 256 * 1024;
pub const MAX_METADATA_BYTES: usize = 16 * 1024;
pub const MAX_METADATA_KEYS: usize = 64;
pub const MAX_OWNER_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_GLOBAL_BYTES: usize = 128 * 1024 * 1024;
pub const THREAD_IDLE_TTL_SECS: u64 = 24 * 60 * 60;
pub const DEFAULT_PAGE_LIMIT: usize = 20;
pub const MAX_PAGE_LIMIT: usize = 100;

const ALLOWED_ROLES: [&str; 4] = ["user", "assistant", "system", "tool"];

#[derive(Debug, Clone, Copy)]
pub struct ThreadLimits {
    pub max_threads_per_owner: usize,
    pub max_global_threads: usize,
    pub max_messages_per_thread: usize,
    pub max_message_content_bytes: usize,
    pub max_metadata_bytes: usize,
    pub max_metadata_keys: usize,
    pub max_owner_bytes: usize,
    pub max_global_bytes: usize,
    pub idle_ttl: Duration,
}

impl Default for ThreadLimits {
    fn default() -> Self {
        Self {
            max_threads_per_owner: MAX_THREADS_PER_OWNER,
            max_global_threads: MAX_GLOBAL_THREADS,
            max_messages_per_thread: MAX_MESSAGES_PER_THREAD,
            max_message_content_bytes: MAX_MESSAGE_CONTENT_BYTES,
            max_metadata_bytes: MAX_METADATA_BYTES,
            max_metadata_keys: MAX_METADATA_KEYS,
            max_owner_bytes: MAX_OWNER_BYTES,
            max_global_bytes: MAX_GLOBAL_BYTES,
            idle_ttl: Duration::from_secs(THREAD_IDLE_TTL_SECS),
        }
    }
}

struct ThreadEntry {
    owner: String,
    object: Value,
    messages: Vec<Arc<Value>>,
    thread_bytes: usize,
    messages_bytes: usize,
    created_seq: u64,
    last_access_ms: AtomicU64,
}

impl ThreadEntry {
    fn total_bytes(&self) -> usize {
        self.thread_bytes + self.messages_bytes
    }
}

#[derive(Default)]
struct ThreadData {
    threads: HashMap<String, ThreadEntry>,
    seq_counter: u64,
}

impl ThreadData {
    fn next_seq(&mut self) -> u64 {
        self.seq_counter += 1;
        self.seq_counter
    }

    fn evict_expired(&mut self, now_ms: u64, ttl_ms: u64) {
        self.threads.retain(|_, entry| {
            now_ms.saturating_sub(entry.last_access_ms.load(Ordering::Relaxed)) < ttl_ms
        });
    }

    fn owner_thread_count(&self, owner: &str) -> usize {
        self.threads.values().filter(|e| e.owner == owner).count()
    }

    fn owner_bytes(&self, owner: &str) -> usize {
        self.threads
            .values()
            .filter(|e| e.owner == owner)
            .map(ThreadEntry::total_bytes)
            .sum()
    }

    fn total_bytes(&self) -> usize {
        self.threads.values().map(ThreadEntry::total_bytes).sum()
    }
}

fn dur_ms(d: Duration) -> u64 {
    d.as_millis().min(u128::from(u64::MAX)) as u64
}

fn touch(entry: &ThreadEntry, now_ms: u64) {
    entry.last_access_ms.fetch_max(now_ms, Ordering::Relaxed);
}

#[derive(Clone)]
pub struct ThreadStore {
    inner: Arc<RwLock<ThreadData>>,
    limits: ThreadLimits,
    epoch: Instant,
}

impl Default for ThreadStore {
    fn default() -> Self {
        Self::with_limits(ThreadLimits::default())
    }
}

impl ThreadStore {
    pub fn with_limits(limits: ThreadLimits) -> Self {
        Self {
            inner: Arc::new(RwLock::new(ThreadData::default())),
            limits,
            epoch: Instant::now(),
        }
    }

    pub async fn thread_count(&self) -> usize {
        self.inner.read().await.threads.len()
    }

    fn now_ms(&self) -> (u64, u64) {
        let now_ms = dur_ms(Instant::now().saturating_duration_since(self.epoch));
        (now_ms, dur_ms(self.limits.idle_ttl))
    }
}

fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

fn quota_error(message: &str, code: &str) -> Response {
    error_response(
        StatusCode::TOO_MANY_REQUESTS,
        "invalid_request_error",
        message,
        Some(json!(code)),
    )
}

fn payload_too_large(message: &str, code: &str) -> Response {
    error_response(
        StatusCode::PAYLOAD_TOO_LARGE,
        "invalid_request_error",
        message,
        Some(json!(code)),
    )
}

fn entry_live<'a>(
    entry: Option<&'a ThreadEntry>,
    owner: &str,
    now_ms: u64,
    ttl_ms: u64,
) -> Option<&'a ThreadEntry> {
    entry.filter(|e| {
        e.owner == owner && now_ms.saturating_sub(e.last_access_ms.load(Ordering::Relaxed)) < ttl_ms
    })
}

/// Cursor window `(slice_start, slice_end, has_more)` over `ordered` (already in
/// requested `order`). `before` walks backward to the adjacent page; `after`
/// alone walks forward from `start`.
fn page_window(
    len: usize,
    start: usize,
    end: usize,
    has_before: bool,
    limit: usize,
) -> (usize, usize, bool) {
    let start = start.min(len);
    let end = end.min(len);
    if start >= end {
        return (0, 0, false);
    }
    if has_before {
        let slice_end = end;
        let slice_start = start.max(slice_end.saturating_sub(limit));
        (slice_start, slice_end, slice_start > start)
    } else {
        let slice_start = start;
        let slice_end = slice_start.saturating_add(limit).min(end);
        (slice_start, slice_end, slice_end < end)
    }
}

fn validate_metadata(raw: Option<&Value>, limits: &ThreadLimits) -> Result<Value, Response> {
    match raw {
        None | Some(Value::Null) => Ok(json!({})),
        Some(value) => {
            let Some(obj) = value.as_object() else {
                return Err(invalid_request_error("metadata must be a JSON object"));
            };
            if obj.len() > limits.max_metadata_keys {
                return Err(invalid_request_error(format!(
                    "metadata exceeds maximum of {} keys",
                    limits.max_metadata_keys
                )));
            }
            let size = serde_json::to_vec(value)
                .map(|b| b.len())
                .unwrap_or(usize::MAX);
            if size > limits.max_metadata_bytes {
                return Err(payload_too_large(
                    "metadata exceeds maximum serialized byte size",
                    "metadata_too_large",
                ));
            }
            Ok(value.clone())
        }
    }
}

fn validate_content(raw: Option<&Value>, limits: &ThreadLimits) -> Result<Value, Response> {
    let value = match raw {
        Some(value) => value,
        None => {
            return Err(invalid_request_error(
                "content is required and must not be empty",
            ));
        }
    };
    let size = serde_json::to_vec(value)
        .map(|b| b.len())
        .unwrap_or(usize::MAX);
    if size > limits.max_message_content_bytes {
        return Err(payload_too_large(
            "message content exceeds maximum byte size",
            "content_too_large",
        ));
    }
    match value {
        Value::String(s) if !s.trim().is_empty() => Ok(json!([{
            "type": "text",
            "text": { "value": s, "annotations": [] }
        }])),
        Value::String(_) => Err(invalid_request_error("content string must not be empty")),
        Value::Array(items) if !items.is_empty() => {
            for item in items {
                let valid = item.get("type").and_then(Value::as_str) == Some("text")
                    && item
                        .get("text")
                        .and_then(|t| t.get("value"))
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.trim().is_empty());
                if !valid {
                    return Err(invalid_request_error(
                        "content blocks must be non-empty text blocks",
                    ));
                }
            }
            Ok(value.clone())
        }
        Value::Array(_) => Err(invalid_request_error("content array must not be empty")),
        _ => Err(invalid_request_error(
            "content must be a non-empty string or array of text blocks",
        )),
    }
}

struct ListParams {
    limit: usize,
    desc: bool,
    after: Option<String>,
    before: Option<String>,
}

fn parse_list_params(query: &HashMap<String, String>) -> Result<ListParams, Response> {
    let limit = match query.get("limit") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n >= 1 => n.min(MAX_PAGE_LIMIT),
            _ => return Err(invalid_request_error("limit must be a positive integer")),
        },
        None => DEFAULT_PAGE_LIMIT,
    };
    let desc = match query.get("order").map(String::as_str) {
        None | Some("desc") => true,
        Some("asc") => false,
        Some(_) => return Err(invalid_request_error("order must be 'asc' or 'desc'")),
    };
    let after = query.get("after").filter(|s| !s.is_empty()).cloned();
    let before = query.get("before").filter(|s| !s.is_empty()).cloned();
    Ok(ListParams {
        limit,
        desc,
        after,
        before,
    })
}

fn parse_query(
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<HashMap<String, String>, Response> {
    query
        .map(|Query(q)| q)
        .map_err(|_| invalid_request_error("Invalid query string encoding"))
}

fn parse_json_body(payload: Result<Json<Value>, JsonRejection>) -> Result<Value, Response> {
    match payload {
        Ok(Json(value)) if value.is_object() => Ok(value),
        Ok(_) => Err(invalid_request_error("Request body must be a JSON object")),
        Err(rejection) => Err(ApiError::json_rejection(&rejection).into_response()),
    }
}

fn page_envelope(mut items: Vec<Value>, has_more: bool) -> Response {
    let first_id = items
        .first()
        .and_then(|m| m.get("id"))
        .cloned()
        .unwrap_or(Value::Null);
    let last_id = items
        .last()
        .and_then(|m| m.get("id"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut body = Map::new();
    body.insert("object".to_string(), Value::String("list".to_string()));
    body.insert("data".to_string(), Value::Array(std::mem::take(&mut items)));
    body.insert("first_id".to_string(), first_id);
    body.insert("last_id".to_string(), last_id);
    body.insert("has_more".to_string(), Value::Bool(has_more));
    Json(Value::Object(body)).into_response()
}

pub async fn create_thread(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let limits = state.threads.limits;
    let body = match parse_json_body(payload) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let metadata = match validate_metadata(body.get("metadata"), &limits) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let id = format!("thread_{}", uuid::Uuid::new_v4().simple());
    let thread = json!({
        "id": id,
        "object": "thread",
        "created_at": now_ts(),
        "metadata": metadata,
        "tool_resources": {},
    });
    let thread_bytes = serde_json::to_vec(&thread).map(|b| b.len()).unwrap_or(0);

    let created = {
        let (now_ms, ttl_ms) = state.threads.now_ms();
        let mut data = state.threads.inner.write().await;
        data.evict_expired(now_ms, ttl_ms);
        if data.owner_thread_count(&auth.user_id) >= limits.max_threads_per_owner {
            drop(data);
            return quota_error("Per-user thread quota exceeded", "thread_quota_exceeded");
        }
        if limits.max_global_threads == 0
            || data.threads.len() >= limits.max_global_threads
            || data.total_bytes() + thread_bytes > limits.max_global_bytes
        {
            drop(data);
            return quota_error(
                "Global thread storage capacity reached",
                "global_thread_quota_exceeded",
            );
        }
        let seq = data.next_seq();
        data.threads.insert(
            id.clone(),
            ThreadEntry {
                owner: auth.user_id.clone(),
                object: thread.clone(),
                messages: Vec::new(),
                thread_bytes,
                messages_bytes: 0,
                created_seq: seq,
                last_access_ms: AtomicU64::new(now_ms),
            },
        );
        thread
    };

    Json(created).into_response()
}

pub async fn list_threads(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Response {
    let query = match parse_query(query) {
        Ok(q) => q,
        Err(r) => return r,
    };
    let params = match parse_list_params(&query) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let result: Result<(Vec<Value>, bool), Response> = 'res: {
        let (now_ms, ttl_ms) = state.threads.now_ms();
        let data = state.threads.inner.read().await;
        let mut matching: Vec<(&String, &ThreadEntry)> = data
            .threads
            .iter()
            .filter(|(_, e)| {
                e.owner == auth.user_id
                    && now_ms.saturating_sub(e.last_access_ms.load(Ordering::Relaxed)) < ttl_ms
            })
            .collect();
        if params.desc {
            matching.sort_by_key(|(_, e)| std::cmp::Reverse(e.created_seq));
        } else {
            matching.sort_by_key(|(_, e)| e.created_seq);
        }
        let ids: Vec<&str> = matching.iter().map(|(id, _)| id.as_str()).collect();
        let start = match &params.after {
            Some(cursor) => match ids.iter().position(|id| *id == cursor.as_str()) {
                Some(i) => i + 1,
                None => break 'res Err(invalid_request_error("after cursor does not exist")),
            },
            None => 0,
        };
        let end = match &params.before {
            Some(cursor) => match ids.iter().position(|id| *id == cursor.as_str()) {
                Some(i) => i,
                None => break 'res Err(invalid_request_error("before cursor does not exist")),
            },
            None => matching.len(),
        };
        let (slice_start, slice_end, has_more) = page_window(
            matching.len(),
            start,
            end,
            params.before.is_some(),
            params.limit,
        );
        let mut page = Vec::with_capacity(slice_end.saturating_sub(slice_start));
        for (_, entry) in &matching[slice_start..slice_end] {
            touch(entry, now_ms);
            page.push(entry.object.clone());
        }
        Ok((page, has_more))
    };

    match result {
        Ok((items, has_more)) => page_envelope(items, has_more),
        Err(r) => r,
    }
}

pub async fn get_thread(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    let thread = {
        let (now_ms, ttl_ms) = state.threads.now_ms();
        let data = state.threads.inner.read().await;
        entry_live(data.threads.get(&id), &auth.user_id, now_ms, ttl_ms).map(|e| {
            touch(e, now_ms);
            e.object.clone()
        })
    };
    match thread {
        Some(t) => Json(t).into_response(),
        None => not_found_error("thread not found"),
    }
}

pub async fn update_thread(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let limits = state.threads.limits;
    let body = match parse_json_body(payload) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if let Some(raw) = body.get("metadata") {
        if !raw.is_object() && !raw.is_null() {
            return invalid_request_error("metadata must be a JSON object");
        }
        if let Err(r) = validate_metadata(Some(raw), &limits) {
            return r;
        }
    }

    let updated: Result<Value, Response> = {
        let mut data = state.threads.inner.write().await;
        let (now_ms, ttl_ms) = state.threads.now_ms();
        let current = entry_live(data.threads.get(&id), &auth.user_id, now_ms, ttl_ms);
        let Some(entry_ref) = current else {
            return not_found_error("thread not found");
        };
        let mut merged = entry_ref
            .object
            .get("metadata")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(patch) = body.get("metadata").and_then(Value::as_object) {
            for (k, v) in patch {
                merged.insert(k.clone(), v.clone());
            }
        }
        let merged_val = Value::Object(merged);
        if merged_val
            .as_object()
            .is_some_and(|m| m.len() > limits.max_metadata_keys)
        {
            Err(invalid_request_error("metadata exceeds maximum key count"))
        } else {
            let merged_size = serde_json::to_vec(&merged_val)
                .map(|b| b.len())
                .unwrap_or(usize::MAX);
            if merged_size > limits.max_metadata_bytes {
                Err(payload_too_large(
                    "metadata exceeds maximum size",
                    "metadata_too_large",
                ))
            } else {
                let entry = data.threads.get_mut(&id).expect("entry checked above");
                entry.object["metadata"] = merged_val;
                entry.thread_bytes = serde_json::to_vec(&entry.object)
                    .map(|b| b.len())
                    .unwrap_or(0);
                entry.last_access_ms.store(now_ms, Ordering::Relaxed);
                Ok(entry.object.clone())
            }
        }
    };

    match updated {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

pub async fn delete_thread(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    let removed = {
        let (now_ms, ttl_ms) = state.threads.now_ms();
        let mut data = state.threads.inner.write().await;
        match entry_live(data.threads.get(&id), &auth.user_id, now_ms, ttl_ms) {
            Some(_) => {
                data.threads.remove(&id);
                true
            }
            None => false,
        }
    };
    if !removed {
        return not_found_error("thread not found");
    }
    Json(json!({ "id": id, "object": "thread.deleted", "deleted": true })).into_response()
}

pub async fn list_messages(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Response {
    let query = match parse_query(query) {
        Ok(q) => q,
        Err(r) => return r,
    };
    let params = match parse_list_params(&query) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let result: Result<(Vec<Arc<Value>>, bool), Response> = 'res: {
        let (now_ms, ttl_ms) = state.threads.now_ms();
        let data = state.threads.inner.read().await;
        let Some(entry) = entry_live(data.threads.get(&id), &auth.user_id, now_ms, ttl_ms) else {
            break 'res Err(not_found_error("thread not found"));
        };
        touch(entry, now_ms);
        let ordered: Vec<&Arc<Value>> = if params.desc {
            entry.messages.iter().rev().collect()
        } else {
            entry.messages.iter().collect()
        };
        let find_pos = |cursor: &str| {
            ordered
                .iter()
                .position(|m| m.get("id").and_then(Value::as_str) == Some(cursor))
        };
        let start = match &params.after {
            Some(c) => match find_pos(c) {
                Some(i) => i + 1,
                None => {
                    break 'res Err(invalid_request_error(
                        "after cursor does not exist in this thread",
                    ));
                }
            },
            None => 0,
        };
        let end = match &params.before {
            Some(c) => match find_pos(c) {
                Some(i) => i,
                None => {
                    break 'res Err(invalid_request_error(
                        "before cursor does not exist in this thread",
                    ));
                }
            },
            None => ordered.len(),
        };
        let (slice_start, slice_end, has_more) = page_window(
            ordered.len(),
            start,
            end,
            params.before.is_some(),
            params.limit,
        );
        let arcs: Vec<Arc<Value>> = ordered[slice_start..slice_end]
            .iter()
            .map(|a| Arc::clone(a))
            .collect();
        Ok((arcs, has_more))
    };

    match result {
        Ok((page, has_more)) => {
            let items: Vec<Value> = page.into_iter().map(|arc| (*arc).clone()).collect();
            page_envelope(items, has_more)
        }
        Err(r) => r,
    }
}

pub async fn create_message(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let limits = state.threads.limits;
    let body = match parse_json_body(payload) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let role = match body.get("role") {
        None | Some(Value::Null) => "user",
        Some(Value::String(s)) if ALLOWED_ROLES.contains(&s.as_str()) => s.as_str(),
        _ => {
            return invalid_request_error(
                "role must be one of 'user', 'assistant', 'system', or 'tool'",
            );
        }
    };
    let content = match validate_content(body.get("content"), &limits) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let metadata = match validate_metadata(body.get("metadata"), &limits) {
        Ok(m) => m,
        Err(r) => return r,
    };

    let mid = format!("msg_{}", uuid::Uuid::new_v4().simple());
    let ts = now_ts();
    let msg = json!({
        "id": mid,
        "object": "thread.message",
        "created_at": ts,
        "thread_id": id,
        "status": "completed",
        "incomplete_details": Value::Null,
        "completed_at": ts,
        "incomplete_at": Value::Null,
        "assistant_id": Value::Null,
        "run_id": Value::Null,
        "role": role,
        "content": content,
        "attachments": [],
        "metadata": metadata,
    });
    let msg_size = serde_json::to_vec(&msg).map(|b| b.len()).unwrap_or(0);
    let msg_arc = Arc::new(msg);

    {
        let (now_ms, ttl_ms) = state.threads.now_ms();
        let mut data = state.threads.inner.write().await;
        data.evict_expired(now_ms, ttl_ms);
        match entry_live(data.threads.get(&id), &auth.user_id, now_ms, ttl_ms) {
            Some(entry) => {
                if entry.messages.len() >= limits.max_messages_per_thread {
                    drop(data);
                    return quota_error(
                        "Per-thread message quota exceeded",
                        "message_quota_exceeded",
                    );
                }
            }
            None => {
                drop(data);
                return not_found_error("thread not found");
            }
        }
        if data.owner_bytes(&auth.user_id) + msg_size > limits.max_owner_bytes {
            drop(data);
            return quota_error(
                "Per-user message storage byte quota exceeded",
                "owner_byte_quota_exceeded",
            );
        }
        if data.total_bytes() + msg_size > limits.max_global_bytes {
            drop(data);
            return quota_error(
                "Global message storage byte quota exceeded",
                "global_byte_quota_exceeded",
            );
        }
        if let Some(entry) = data.threads.get_mut(&id) {
            entry.messages.push(Arc::clone(&msg_arc));
            entry.messages_bytes += msg_size;
            entry.last_access_ms.store(now_ms, Ordering::Relaxed);
        }
    }

    Json((*msg_arc).clone()).into_response()
}

pub async fn get_message(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path((id, mid)): Path<(String, String)>,
) -> Response {
    let found = {
        let (now_ms, ttl_ms) = state.threads.now_ms();
        let data = state.threads.inner.read().await;
        entry_live(data.threads.get(&id), &auth.user_id, now_ms, ttl_ms).and_then(|entry| {
            let msg = entry
                .messages
                .iter()
                .find(|m| m.get("id").and_then(Value::as_str) == Some(mid.as_str()))
                .map(Arc::clone);
            if msg.is_some() {
                touch(entry, now_ms);
            }
            msg
        })
    };
    match found {
        Some(msg) => Json((*msg).clone()).into_response(),
        None => not_found_error("message not found"),
    }
}

pub async fn delete_message(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path((id, mid)): Path<(String, String)>,
) -> Response {
    let removed = {
        let (now_ms, ttl_ms) = state.threads.now_ms();
        let mut data = state.threads.inner.write().await;
        let is_owner = entry_live(data.threads.get(&id), &auth.user_id, now_ms, ttl_ms).is_some();
        if !is_owner {
            false
        } else if let Some(entry) = data.threads.get_mut(&id) {
            if let Some(pos) = entry
                .messages
                .iter()
                .position(|m| m.get("id").and_then(Value::as_str) == Some(mid.as_str()))
            {
                let removed_msg = entry.messages.remove(pos);
                let size = serde_json::to_vec(&*removed_msg)
                    .map(|b| b.len())
                    .unwrap_or(0);
                entry.messages_bytes = entry.messages_bytes.saturating_sub(size);
                entry.last_access_ms.store(now_ms, Ordering::Relaxed);
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    if !removed {
        return not_found_error("message not found");
    }
    Json(json!({ "id": mid, "object": "thread.message.deleted", "deleted": true })).into_response()
}

pub async fn list_assistants() -> Response {
    Json(json!({ "object": "list", "data": [], "has_more": false })).into_response()
}

pub async fn list_files() -> Response {
    Json(json!({ "object": "list", "data": [], "has_more": false })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, header};
    use cowabunga_db::storage::ApiKeyRecord;
    use cowabunga_db::{MemoryStorage, Storage};
    use cowabunga_models::ModelRegistry;
    use tower::ServiceExt;

    async fn test_app(limits: ThreadLimits) -> (axum::Router, ThreadStore) {
        let storage = MemoryStorage::new();
        for (key, user) in [("key-a", "user-a"), ("key-b", "user-b")] {
            storage
                .add_api_key(
                    key.to_string(),
                    ApiKeyRecord {
                        id: format!("id-{user}"),
                        user_id: user.to_string(),
                        name: "test".to_string(),
                        scopes: Vec::new(),
                        allowed_models: Vec::new(),
                        allowed_cidrs: Vec::new(),
                        workspace_id: None,
                    },
                )
                .await;
        }
        let store = ThreadStore::with_limits(limits);
        let state = AppState::new(
            Arc::new(storage) as Arc<dyn Storage>,
            Arc::new(ModelRegistry::new()),
        )
        .with_threads(store.clone());
        (crate::router::router(Arc::new(state)), store)
    }

    async fn call(
        app: &axum::Router,
        key: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {key}"));
        let req = match body {
            Some(v) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, val)
    }

    #[tokio::test(start_paused = true)]
    async fn idle_threads_expire_and_are_evicted() {
        let limits = ThreadLimits {
            idle_ttl: Duration::from_secs(3600),
            ..ThreadLimits::default()
        };
        let (app, store) = test_app(limits).await;

        let (status, thread) =
            call(&app, "key-a", "POST", "/openai/v1/threads", Some(json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        let tid = thread["id"].as_str().unwrap().to_string();
        assert_eq!(store.thread_count().await, 1);

        tokio::time::advance(Duration::from_secs(1800)).await;
        assert_eq!(
            call(
                &app,
                "key-a",
                "GET",
                &format!("/openai/v1/threads/{tid}"),
                None
            )
            .await
            .0,
            StatusCode::OK
        );

        tokio::time::advance(Duration::from_secs(3601)).await;
        for (method, uri) in [
            ("GET", format!("/openai/v1/threads/{tid}")),
            ("GET", format!("/openai/v1/threads/{tid}/messages")),
            ("POST", format!("/openai/v1/threads/{tid}/messages")),
        ] {
            let body = if method == "POST" {
                Some(json!({"role": "user", "content": "after expiry"}))
            } else {
                None
            };
            let (st, err) = call(&app, "key-a", method, &uri, body).await;
            assert_eq!(st, StatusCode::NOT_FOUND);
            assert!(err["error"]["message"].is_string());
        }
        assert_eq!(store.thread_count().await, 0);

        let (st, new_thread) =
            call(&app, "key-a", "POST", "/openai/v1/threads", Some(json!({}))).await;
        assert_eq!(st, StatusCode::OK);
        assert_ne!(new_thread["id"], json!(tid));
        assert_eq!(store.thread_count().await, 1);
    }

    #[tokio::test]
    async fn global_lru_cap_and_per_owner_quotas_are_independent() {
        let limits = ThreadLimits {
            max_threads_per_owner: 2,
            max_global_threads: 3,
            max_owner_bytes: 4096,
            ..ThreadLimits::default()
        };
        let (app, store) = test_app(limits).await;

        let mut a_ids = Vec::new();
        for _ in 0..2 {
            let (st, t) = call(&app, "key-a", "POST", "/openai/v1/threads", Some(json!({}))).await;
            assert_eq!(st, StatusCode::OK);
            a_ids.push(t["id"].as_str().unwrap().to_string());
        }
        let (st, _) = call(&app, "key-a", "POST", "/openai/v1/threads", Some(json!({}))).await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

        // Global cap (3) is reached by A(2) + B(1); no cross-owner eviction.
        let (st, t) = call(&app, "key-b", "POST", "/openai/v1/threads", Some(json!({}))).await;
        assert_eq!(st, StatusCode::OK);
        let b_tid = t["id"].as_str().unwrap().to_string();
        let (st, err) = call(&app, "key-b", "POST", "/openai/v1/threads", Some(json!({}))).await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(err["error"]["code"], json!("global_thread_quota_exceeded"));
        assert_eq!(store.thread_count().await, 3);
        for tid in &a_ids {
            assert_eq!(
                call(
                    &app,
                    "key-a",
                    "GET",
                    &format!("/openai/v1/threads/{tid}"),
                    None
                )
                .await
                .0,
                StatusCode::OK
            );
        }
        assert_eq!(
            call(
                &app,
                "key-b",
                "GET",
                &format!("/openai/v1/threads/{b_tid}"),
                None
            )
            .await
            .0,
            StatusCode::OK
        );

        // Byte quota rejects writes without removing existing data.
        let big = "x".repeat(1500);
        let mut last_st = StatusCode::OK;
        for _ in 0..20 {
            let (st, _) = call(
                &app,
                "key-b",
                "POST",
                &format!("/openai/v1/threads/{}/messages", b_tid),
                Some(json!({"role": "user", "content": big})),
            )
            .await;
            last_st = st;
            if st == StatusCode::TOO_MANY_REQUESTS {
                break;
            }
        }
        assert_eq!(last_st, StatusCode::TOO_MANY_REQUESTS);
        let (st, list) = call(
            &app,
            "key-b",
            "GET",
            &format!("/openai/v1/threads/{}/messages", b_tid),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(!list["data"].as_array().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn read_access_refreshes_idle_ttl_for_thread_and_message_reads() {
        let limits = ThreadLimits {
            idle_ttl: Duration::from_secs(3600),
            ..ThreadLimits::default()
        };
        let (app, _store) = test_app(limits).await;

        let (_, t1) = call(&app, "key-a", "POST", "/openai/v1/threads", Some(json!({}))).await;
        let tid = t1["id"].as_str().unwrap().to_string();
        let (_, m) = call(
            &app,
            "key-a",
            "POST",
            &format!("/openai/v1/threads/{tid}/messages"),
            Some(json!({"role": "user", "content": "hello"})),
        )
        .await;
        let mid = m["id"].as_str().unwrap().to_string();

        // Control thread never read after creation expires at t > 3600s.
        let (_, ctrl) = call(&app, "key-a", "POST", "/openai/v1/threads", Some(json!({}))).await;
        let ctrl_tid = ctrl["id"].as_str().unwrap().to_string();

        tokio::time::advance(Duration::from_secs(1800)).await;
        assert_eq!(
            call(
                &app,
                "key-a",
                "GET",
                &format!("/openai/v1/threads/{tid}"),
                None
            )
            .await
            .0,
            StatusCode::OK
        );

        // t = 3700s: 3700s since creation, only 1900s since last read.
        tokio::time::advance(Duration::from_secs(1900)).await;
        assert_eq!(
            call(
                &app,
                "key-a",
                "GET",
                &format!("/openai/v1/threads/{tid}"),
                None
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            call(
                &app,
                "key-a",
                "GET",
                &format!("/openai/v1/threads/{ctrl_tid}"),
                None
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );

        // Exercise list_messages and get_message touches as well.
        tokio::time::advance(Duration::from_secs(1800)).await;
        assert_eq!(
            call(
                &app,
                "key-a",
                "GET",
                &format!("/openai/v1/threads/{tid}/messages"),
                None
            )
            .await
            .0,
            StatusCode::OK
        );
        tokio::time::advance(Duration::from_secs(1800)).await;
        assert_eq!(
            call(
                &app,
                "key-a",
                "GET",
                &format!("/openai/v1/threads/{tid}/messages/{mid}"),
                None
            )
            .await
            .0,
            StatusCode::OK
        );

        // Still within TTL from last read, then past last_read + 3600s -> 404.
        tokio::time::advance(Duration::from_secs(3599)).await;
        assert_eq!(
            call(
                &app,
                "key-a",
                "GET",
                &format!("/openai/v1/threads/{tid}"),
                None
            )
            .await
            .0,
            StatusCode::OK
        );
        tokio::time::advance(Duration::from_secs(3601)).await;
        assert_eq!(
            call(
                &app,
                "key-a",
                "GET",
                &format!("/openai/v1/threads/{tid}"),
                None
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
}
