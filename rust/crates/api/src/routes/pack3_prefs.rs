//! Pack 3 preferences, backup/restore, and whitelisted generic KV endpoints.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Extension, Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cowabunga_db::StorageError;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error, not_found_error};
use crate::routes::webui_chats::{prepare_thread, valid_pack2_id};
use crate::state::AppState;

const PREFS_KIND: &str = "prefs";
const PREFS_ID: &str = "default";
const MAX_PREFS_BYTES: usize = 256 * 1024;
const MAX_KV_ITEM_BYTES: usize = 1_500_000;
const MAX_RESTORE_ITEM_BYTES: usize = 3_500_000;
const MAX_RESTORE_ITEMS: usize = 3000;

const ALLOWED_KV_KINDS: [&str; 4] = ["persona", "routing_rule", "eval_suite", "eval_run"];

const BACKUP_KV_KINDS: [&str; 9] = [
    "persona",
    "routing_rule",
    "collection",
    "schedule",
    "mcp_server",
    "openapi_tool",
    "feedback",
    "eval_suite",
    "eval_run",
];

pub fn valid_kv_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 120
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn strip_dangerous_keys(value: &Value) -> Value {
    let mut out = value.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.remove("__proto__");
        obj.remove("constructor");
        obj.remove("prototype");
    }
    out
}

fn extract_prefs_object(body: &Value) -> Option<Value> {
    let obj = body.as_object()?;
    if obj.len() == 1 {
        if let Some(wrapped) = obj.get("preferences").and_then(Value::as_object) {
            return Some(Value::Object(wrapped.clone()));
        }
    }
    Some(strip_dangerous_keys(body))
}

async fn put_preferences_inner(state: &AppState, user_id: &str, obj: Value) -> Response {
    let clean = strip_dangerous_keys(&obj);
    let serialized = match serde_json::to_string(&clean) {
        Ok(s) => s,
        Err(_) => return invalid_request_error("Preferences could not be serialized"),
    };
    if serialized.len() > MAX_PREFS_BYTES {
        return invalid_request_error("Preferences payload exceeds 256KB limit");
    }
    let ts = now_ms();
    match state
        .storage
        .upsert_webui_kv(user_id, PREFS_KIND, PREFS_ID, &serialized, ts)
        .await
    {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({ "preferences": clean, "updatedAt": ts })),
        )
            .into_response(),
        Err(StorageError::Conflict(msg)) => {
            error_response(StatusCode::CONFLICT, "invalid_request_error", msg, None)
        }
        Err(err) => {
            tracing::warn!(error = %err, "put_preferences storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to save preferences",
                None,
            )
        }
    }
}

pub async fn get_preferences(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state
        .storage
        .get_webui_kv(&auth.user_id, PREFS_KIND, PREFS_ID)
        .await
    {
        Ok(Some(row)) => {
            let prefs: Value = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
            (
                StatusCode::OK,
                Json(json!({ "preferences": prefs, "updatedAt": row.updated_at })),
            )
                .into_response()
        }
        Ok(None) => (
            StatusCode::OK,
            Json(json!({ "preferences": Value::Null, "updatedAt": 0 })),
        )
            .into_response(),
        Err(err) => {
            tracing::warn!(error = %err, "get_preferences storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to load preferences",
                None,
            )
        }
    }
}

pub async fn put_preferences(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    let Some(obj) = extract_prefs_object(&body) else {
        return invalid_request_error("Preferences body must be a JSON object");
    };
    put_preferences_inner(&state, &auth.user_id, obj).await
}

pub async fn export_backup(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    let prefs = match state
        .storage
        .get_webui_kv(&auth.user_id, PREFS_KIND, PREFS_ID)
        .await
    {
        Ok(Some(row)) => serde_json::from_str::<Value>(&row.payload_json).unwrap_or(Value::Null),
        _ => Value::Null,
    };

    let mut kv_map = Map::new();
    for kind in BACKUP_KV_KINDS {
        let items: Vec<Value> = match state.storage.list_webui_kv(&auth.user_id, kind).await {
            Ok(rows) => rows
                .into_iter()
                .filter_map(|r| serde_json::from_str::<Value>(&r.payload_json).ok())
                .collect(),
            Err(err) => {
                tracing::warn!(kind, error = %err, "export_backup KV list error");
                Vec::new()
            }
        };
        kv_map.insert(kind.to_string(), Value::Array(items));
    }

    let chats: Vec<Value> = match state
        .storage
        .sync_webui_chats(&auth.user_id, &[], Vec::new())
        .await
    {
        Ok(rows) => rows
            .into_iter()
            .take(500)
            .filter_map(|r| serde_json::from_str::<Value>(&r.payload_json).ok())
            .collect(),
        Err(err) => {
            tracing::warn!(error = %err, "export_backup chats error");
            Vec::new()
        }
    };

    (
        StatusCode::OK,
        Json(json!({
            "version": 3,
            "app": "cowabungaai",
            "exportedAt": now_ms(),
            "preferences": prefs,
            "kv": Value::Object(kv_map),
            "chats": chats,
        })),
    )
        .into_response()
}

pub async fn restore_backup(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }

    let mut kv_items_total: usize = 0;
    for kind in BACKUP_KV_KINDS {
        if let Some(arr) = body
            .get("kv")
            .and_then(|kv| kv.get(kind))
            .and_then(Value::as_array)
        {
            kv_items_total = kv_items_total.saturating_add(arr.len());
        }
    }
    let chat_arr = body.get("chats").and_then(Value::as_array);
    let chat_items_total = chat_arr.map(|a| a.len()).unwrap_or(0);
    let prefs_extra = usize::from(body.get("preferences").and_then(Value::as_object).is_some());
    if kv_items_total
        .saturating_add(chat_items_total)
        .saturating_add(prefs_extra)
        > MAX_RESTORE_ITEMS
    {
        return invalid_request_error("Restore exceeds maximum of 3000 items");
    }

    let mut restored_kv = 0usize;
    for kind in BACKUP_KV_KINDS {
        let Some(arr) = body
            .get("kv")
            .and_then(|kv| kv.get(kind))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for item in arr {
            if !item.is_object() {
                continue;
            }
            let clean = strip_dangerous_keys(item);
            let id = clean
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| valid_kv_id(s))
                .map(str::to_string)
                .unwrap_or_else(|| {
                    let hex = Uuid::new_v4().simple().to_string();
                    format!("item-{}", &hex[..16])
                });
            let Ok(serialized) = serde_json::to_string(&clean) else {
                continue;
            };
            if serialized.len() > MAX_RESTORE_ITEM_BYTES {
                continue;
            }
            match state
                .storage
                .upsert_webui_kv(&auth.user_id, kind, &id, &serialized, now_ms())
                .await
            {
                Ok(()) => restored_kv += 1,
                Err(err) => {
                    tracing::warn!(kind, error = %err, "restore_backup KV upsert failed");
                }
            }
        }
    }

    if let Some(prefs_obj) = body.get("preferences").and_then(Value::as_object) {
        let clean = strip_dangerous_keys(&Value::Object(prefs_obj.clone()));
        if let Ok(serialized) = serde_json::to_string(&clean) {
            if serialized.len() <= MAX_PREFS_BYTES {
                match state
                    .storage
                    .upsert_webui_kv(&auth.user_id, PREFS_KIND, PREFS_ID, &serialized, now_ms())
                    .await
                {
                    Ok(()) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "restore_backup preferences failed");
                    }
                }
            }
        }
    }

    let mut writes = Vec::new();
    if let Some(arr) = chat_arr {
        let now = now_ms();
        for item in arr {
            if writes.len() >= MAX_RESTORE_ITEMS {
                break;
            }
            let mut t = item.clone();
            let Some(obj) = t.as_object_mut() else {
                continue;
            };
            if !obj
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(valid_pack2_id)
            {
                continue;
            }
            let updated_ok = obj
                .get("updatedAt")
                .and_then(Value::as_i64)
                .is_some_and(|n| n > 0);
            if !updated_ok {
                obj.insert("updatedAt".to_string(), json!(now));
            }
            match prepare_thread(&t) {
                Ok(w) => writes.push(w),
                Err(_) => continue,
            }
        }
    }

    let mut restored_chats = 0usize;
    if !writes.is_empty() {
        restored_chats = writes.len();
        if let Err(err) = state
            .storage
            .sync_webui_chats(&auth.user_id, &[], writes)
            .await
        {
            tracing::warn!(error = %err, "restore_backup chats sync failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to restore chats",
                None,
            );
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "restoredKv": restored_kv,
            "restoredChats": restored_chats,
        })),
    )
        .into_response()
}

fn check_kv_kind(kind: &str) -> Result<(), Response> {
    if ALLOWED_KV_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(invalid_request_error("kind is not allowed"))
    }
}

fn kv_storage_error(err: &StorageError, action: &str) -> Response {
    tracing::warn!(error = %err, action, "kv storage error");
    error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "Failed to access stored item",
        None,
    )
}

pub async fn list_kv_items(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(kind): Path<String>,
) -> Response {
    if let Err(resp) = check_kv_kind(&kind) {
        return resp;
    }
    match state.storage.list_webui_kv(&auth.user_id, &kind).await {
        Ok(rows) => {
            let items: Vec<Value> = rows
                .into_iter()
                .filter_map(|r| serde_json::from_str::<Value>(&r.payload_json).ok())
                .collect();
            (StatusCode::OK, Json(json!({ "items": items }))).into_response()
        }
        Err(err) => kv_storage_error(&err, "list_kv_items"),
    }
}

pub async fn get_kv_item(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path((kind, id)): Path<(String, String)>,
) -> Response {
    if let Err(resp) = check_kv_kind(&kind) {
        return resp;
    }
    if !valid_kv_id(&id) {
        return invalid_request_error("Invalid item id");
    }
    match state.storage.get_webui_kv(&auth.user_id, &kind, &id).await {
        Ok(Some(row)) => {
            let item: Value = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
            (StatusCode::OK, Json(json!({ "item": item }))).into_response()
        }
        Ok(None) => not_found_error("Item was not found"),
        Err(err) => kv_storage_error(&err, "get_kv_item"),
    }
}

pub async fn put_kv_item(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path((kind, id)): Path<(String, String)>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(resp) = check_kv_kind(&kind) {
        return resp;
    }
    if !valid_kv_id(&id) {
        return invalid_request_error("Invalid item id");
    }
    let Ok(Json(value)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    if !value.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let mut clean = strip_dangerous_keys(&value);
    if let Some(obj) = clean.as_object_mut() {
        obj.insert("id".to_string(), Value::String(id.clone()));
    }
    let Ok(serialized) = serde_json::to_string(&clean) else {
        return invalid_request_error("Item could not be serialized");
    };
    if serialized.len() > MAX_KV_ITEM_BYTES {
        return invalid_request_error("Item exceeds maximum size of 1500000 bytes");
    }
    match state
        .storage
        .upsert_webui_kv(&auth.user_id, &kind, &id, &serialized, now_ms())
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "item": clean }))).into_response(),
        Err(StorageError::Conflict(msg)) => {
            let message = if msg.trim().is_empty() {
                "KV item limit exceeded".to_string()
            } else {
                msg
            };
            error_response(StatusCode::CONFLICT, "invalid_request_error", message, None)
        }
        Err(err) => kv_storage_error(&err, "put_kv_item"),
    }
}

pub async fn delete_kv_item(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path((kind, id)): Path<(String, String)>,
) -> Response {
    if let Err(resp) = check_kv_kind(&kind) {
        return resp;
    }
    if !valid_kv_id(&id) {
        return invalid_request_error("Invalid item id");
    }
    match state
        .storage
        .delete_webui_kv(&auth.user_id, &kind, &id)
        .await
    {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "id": id, "deleted": deleted })),
        )
            .into_response(),
        Err(err) => kv_storage_error(&err, "delete_kv_item"),
    }
}
