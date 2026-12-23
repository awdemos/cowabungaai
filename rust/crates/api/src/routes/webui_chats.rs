//! WebUI chat sync and server-side chat history endpoints.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Extension, Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cowabunga_db::storage::WebuiChatWrite;
use serde_json::{Value, json};

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error, not_found_error};
use crate::state::AppState;

pub const MAX_SYNC_THREADS: usize = 20;
pub const MAX_DELETED_IDS: usize = 200;
pub const MAX_THREAD_PAYLOAD_BYTES: usize = 2_000_000;
pub const MAX_MESSAGES_PER_SYNC_THREAD: usize = 2000;

pub fn valid_pack2_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn bad(msg: &str) -> Response {
    invalid_request_error(msg)
}

fn storage_error_response(err: &cowabunga_db::StorageError, action: &str) -> Response {
    tracing::warn!(error = %err, action, "webui chat storage error");
    error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "Failed to persist chats",
        None,
    )
}

fn thread_to_value(rows: Vec<cowabunga_db::storage::WebuiChatRow>) -> Vec<Value> {
    let mut out: Vec<Value> = rows
        .into_iter()
        .filter_map(|r| serde_json::from_str::<Value>(&r.payload_json).ok())
        .filter(|v| v.is_object())
        .collect();
    out.sort_by(|a, b| {
        let ta = a.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
        let tb = b.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
        tb.cmp(&ta)
    });
    out
}

pub(crate) fn prepare_thread(value: &Value) -> Result<WebuiChatWrite, Response> {
    let Some(obj) = value.as_object() else {
        return Err(bad("Each thread in 'threads' must be an object"));
    };
    let Some(id) = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| valid_pack2_id(s))
    else {
        return Err(bad(
            "Each thread must have an 'id' matching [A-Za-z0-9_-]{1,80}",
        ));
    };
    let Some(updated_at) = obj
        .get("updatedAt")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
    else {
        return Err(bad("Each thread must have integer 'updatedAt' > 0"));
    };
    if let Some(title_val) = obj.get("title").filter(|v| !v.is_null()) {
        if title_val.as_str().is_none() {
            return Err(bad("Thread 'title' must be a string if present"));
        }
    }
    if let Some(messages_val) = obj.get("messages").filter(|v| !v.is_null()) {
        let Some(arr) = messages_val.as_array() else {
            return Err(bad("Thread 'messages' must be an array if present"));
        };
        if arr.len() > MAX_MESSAGES_PER_SYNC_THREAD {
            return Err(bad("Thread 'messages' exceeds maximum of 2000 entries"));
        }
    }

    let mut clean = value.clone();
    if let Some(obj) = clean.as_object_mut() {
        if let Some(title) = obj.get("title").and_then(Value::as_str) {
            if title.chars().count() > 200 {
                let truncated: String = title.chars().take(200).collect();
                obj.insert("title".to_string(), Value::String(truncated));
            }
        }
    }
    let payload_json =
        serde_json::to_string(&clean).map_err(|_| bad("Thread payload could not be serialized"))?;
    if payload_json.len() > MAX_THREAD_PAYLOAD_BYTES {
        return Err(bad("Serialized thread payload exceeds 2000000 bytes"));
    }
    Ok(WebuiChatWrite {
        id: id.to_string(),
        updated_at,
        payload_json,
    })
}

pub async fn list_chats(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state
        .storage
        .sync_webui_chats(&auth.user_id, &[], Vec::new())
        .await
    {
        Ok(rows) => (
            StatusCode::OK,
            Json(json!({ "threads": thread_to_value(rows) })),
        )
            .into_response(),
        Err(err) => storage_error_response(&err, "list_chats"),
    }
}

pub async fn sync_chats(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return bad("Body must be a JSON object");
    };
    if !body.is_object() {
        return bad("Body must be a JSON object");
    }

    let threads_raw: Vec<Value> = match body.get("threads") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_SYNC_THREADS {
                return bad("At most 20 threads may be synced per request");
            }
            arr.clone()
        }
        _ => return bad("'threads' must be an array if present"),
    };
    let deleted_ids: Vec<String> = match body.get("deletedIds") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_DELETED_IDS {
                return bad("At most 200 deletedIds may be synced per request");
            }
            let mut ids = Vec::with_capacity(arr.len());
            for v in arr {
                match v.as_str() {
                    Some(s) if valid_pack2_id(s) => ids.push(s.to_string()),
                    _ => {
                        return bad("Each entry in 'deletedIds' must match [A-Za-z0-9_-]{1,80}");
                    }
                }
            }
            ids
        }
        _ => return bad("'deletedIds' must be an array if present"),
    };

    let mut items = Vec::with_capacity(threads_raw.len());
    for t in &threads_raw {
        match prepare_thread(t) {
            Ok(item) => items.push(item),
            Err(resp) => return resp,
        }
    }

    match state
        .storage
        .sync_webui_chats(&auth.user_id, &deleted_ids, items)
        .await
    {
        Ok(rows) => {
            state
                .pack3
                .emit(&auth.user_id, "chats_changed", json!({ "origin": "sync" }));
            (
                StatusCode::OK,
                Json(json!({ "threads": thread_to_value(rows) })),
            )
                .into_response()
        }
        Err(err) => storage_error_response(&err, "sync_chats"),
    }
}

pub async fn delete_chat(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    if !valid_pack2_id(&id) {
        return bad("Invalid chat id");
    }
    match state.storage.delete_webui_chat(&auth.user_id, &id).await {
        Ok(true) => {
            state.pack3.emit(
                &auth.user_id,
                "chats_changed",
                json!({ "origin": "delete" }),
            );
            (StatusCode::OK, Json(json!({ "id": id, "deleted": true }))).into_response()
        }
        Ok(false) => not_found_error("Chat was not found"),
        Err(err) => storage_error_response(&err, "delete_chat"),
    }
}
