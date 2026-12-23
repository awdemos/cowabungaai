//! Minimal in-memory OpenAI Threads API endpoints used by the legacy WebUI.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::state::AppState;

#[derive(Default)]
struct ThreadData {
    threads: HashMap<String, Value>,
    messages: HashMap<String, Vec<Value>>,
}

#[derive(Default, Clone)]
pub struct ThreadStore {
    inner: Arc<Mutex<ThreadData>>,
}

fn not_found(msg: &str) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "error": msg }))).into_response()
}

fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

pub async fn create_thread(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let mut data = state.threads.inner.lock().await;
    let id = format!("thread_{}", uuid::Uuid::new_v4().simple());
    let metadata = body.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let thread = json!({
        "id": id,
        "object": "thread",
        "created_at": now_ts(),
        "metadata": metadata,
        "tool_resources": {},
    });
    data.threads.insert(id.clone(), thread.clone());
    data.messages.entry(id).or_default();
    Json(thread).into_response()
}

pub async fn get_thread(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let data = state.threads.inner.lock().await;
    match data.threads.get(&id) {
        Some(t) => Json(t.clone()).into_response(),
        None => not_found("thread not found"),
    }
}

pub async fn update_thread(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut data = state.threads.inner.lock().await;
    let Some(thread) = data.threads.get_mut(&id) else {
        return not_found("thread not found");
    };
    if let Some(new_meta) = body.get("metadata").and_then(|m| m.as_object()) {
        let mut merged = thread
            .get("metadata")
            .and_then(|m| m.as_object())
            .cloned()
            .unwrap_or_default();
        for (k, v) in new_meta {
            merged.insert(k.clone(), v.clone());
        }
        thread["metadata"] = Value::Object(merged);
    }
    Json(thread.clone()).into_response()
}

pub async fn delete_thread(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let mut data = state.threads.inner.lock().await;
    data.threads.remove(&id);
    data.messages.remove(&id);
    Json(json!({ "id": id, "object": "thread.deleted", "deleted": true })).into_response()
}

pub async fn list_messages(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let data = state.threads.inner.lock().await;
    let items = data.messages.get(&id).cloned().unwrap_or_default();
    let first = items.first().and_then(|m| m.get("id")).cloned().unwrap_or(Value::Null);
    let last = items.last().and_then(|m| m.get("id")).cloned().unwrap_or(Value::Null);
    Json(json!({
        "object": "list",
        "data": items,
        "first_id": first,
        "last_id": last,
        "has_more": false,
    })).into_response()
}

pub async fn create_message(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut data = state.threads.inner.lock().await;
    if !data.threads.contains_key(&id) {
        data.threads.insert(id.clone(), json!({
            "id": id,
            "object": "thread",
            "created_at": now_ts(),
            "metadata": {},
        }));
    }
    let content = match body.get("content") {
        Some(Value::String(s)) => json!([{ "type": "text", "text": { "value": s, "annotations": [] } }]),
        Some(arr @ Value::Array(_)) => arr.clone(),
        _ => json!([]),
    };
    let role = body.get("role").and_then(|r| r.as_str()).unwrap_or("user");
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
        "metadata": body.get("metadata").cloned().unwrap_or_else(|| json!({})),
    });
    data.messages.entry(id).or_default().push(msg.clone());
    Json(msg).into_response()
}

pub async fn get_message(
    State(state): State<Arc<AppState>>,
    Path((id, mid)): Path<(String, String)>,
) -> Response {
    let data = state.threads.inner.lock().await;
    if let Some(list) = data.messages.get(&id) {
        if let Some(m) = list.iter().find(|m| m.get("id").and_then(|v| v.as_str()) == Some(&mid)) {
            return Json(m.clone()).into_response();
        }
    }
    not_found("message not found")
}

pub async fn delete_message(
    State(state): State<Arc<AppState>>,
    Path((id, mid)): Path<(String, String)>,
) -> Response {
    let mut data = state.threads.inner.lock().await;
    if let Some(list) = data.messages.get_mut(&id) {
        list.retain(|m| m.get("id").and_then(|v| v.as_str()) != Some(&mid));
    }
    Json(json!({ "id": mid, "object": "thread.message.deleted", "deleted": true })).into_response()
}

pub async fn list_assistants() -> Response {
    Json(json!({ "object": "list", "data": [], "has_more": false })).into_response()
}

pub async fn list_files() -> Response {
    Json(json!({ "object": "list", "data": [], "has_more": false })).into_response()
}
