//! Pack 3 collection CRUD endpoints backed by per-user WebUI KV storage.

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
use crate::routes::webui_chats::valid_pack2_id;
use crate::state::AppState;

const COLLECTION_KIND: &str = "collection";
const MAX_COLLECTIONS_PER_USER: usize = 50;
const MAX_COLLECTION_DOC_IDS: usize = 50;

fn storage_error_response(err: &StorageError, action: &str) -> Response {
    match err {
        StorageError::Conflict(msg) => error_response(
            StatusCode::CONFLICT,
            "invalid_request_error",
            msg.clone(),
            None,
        ),
        other => {
            tracing::warn!(error = %other, action, "collection storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Collection storage operation failed",
                None,
            )
        }
    }
}

fn validate_name(v: &Value) -> Result<String, String> {
    let raw = v
        .as_str()
        .ok_or_else(|| "Field 'name' must be a string".to_string())?;
    let name = raw.trim();
    let count = name.chars().count();
    if !(1..=80).contains(&count) || name.chars().any(char::is_control) {
        return Err("Field 'name' must be 1..80 characters without control characters".to_string());
    }
    Ok(name.to_string())
}

fn validate_doc_ids(v: Option<&Value>) -> Result<Option<Vec<String>>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_COLLECTION_DOC_IDS {
                return Err("Field 'docIds' may contain at most 50 ids".to_string());
            }
            let mut out = Vec::new();
            for item in arr {
                match item.as_str() {
                    Some(s) if valid_pack2_id(s) => {
                        if !out.contains(&s.to_string()) {
                            out.push(s.to_string());
                        }
                    }
                    _ => return Err("Each 'docIds' entry must be a valid id".to_string()),
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err("Field 'docIds' must be an array of strings".to_string()),
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub async fn list_collections(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state
        .storage
        .list_webui_kv(&auth.user_id, COLLECTION_KIND)
        .await
    {
        Ok(rows) => {
            let collections: Vec<Value> = rows
                .iter()
                .filter_map(|r| serde_json::from_str::<Value>(&r.payload_json).ok())
                .filter(Value::is_object)
                .collect();
            (StatusCode::OK, Json(json!({ "collections": collections }))).into_response()
        }
        Err(err) => storage_error_response(&err, "list_collections"),
    }
}

pub async fn create_collection(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object with 'name'");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let name = match body.get("name") {
        Some(v) => match validate_name(v) {
            Ok(n) => n,
            Err(msg) => return invalid_request_error(msg),
        },
        None => return invalid_request_error("Field 'name' is required"),
    };
    let doc_ids = match validate_doc_ids(body.get("docIds")) {
        Ok(d) => d.unwrap_or_default(),
        Err(msg) => return invalid_request_error(msg),
    };

    let id = match body.get("id").filter(|v| !v.is_null()) {
        Some(Value::String(s)) if valid_pack2_id(s) => s.clone(),
        Some(_) => return invalid_request_error("Field 'id' is invalid"),
        None => format!("col-{}", &Uuid::new_v4().simple().to_string()[..20]),
    };

    let existing_rows = match state
        .storage
        .list_webui_kv(&auth.user_id, COLLECTION_KIND)
        .await
    {
        Ok(rows) => rows,
        Err(err) => return storage_error_response(&err, "create_collection"),
    };
    if existing_rows.len() >= MAX_COLLECTIONS_PER_USER {
        return error_response(
            StatusCode::CONFLICT,
            "invalid_request_error",
            "Collection limit of 50 per user exceeded",
            None,
        );
    }
    if existing_rows.iter().any(|r| r.id == id) {
        return error_response(
            StatusCode::CONFLICT,
            "invalid_request_error",
            "Collection id already exists",
            None,
        );
    }

    let ts = now_ms();
    let collection = json!({
        "id": id,
        "name": name,
        "docIds": doc_ids,
        "createdAt": ts,
        "updatedAt": ts,
    });
    let Ok(payload_json) = serde_json::to_string(&collection) else {
        return invalid_request_error("Failed to serialize collection");
    };
    match state
        .storage
        .upsert_webui_kv(&auth.user_id, COLLECTION_KIND, &id, &payload_json, ts)
        .await
    {
        Ok(()) => (
            StatusCode::CREATED,
            Json(json!({ "collection": collection })),
        )
            .into_response(),
        Err(err) => storage_error_response(&err, "create_collection"),
    }
}

pub async fn update_collection(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if !valid_pack2_id(&id) {
        return invalid_request_error("Invalid collection id");
    }
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }

    let existing = match state
        .storage
        .get_webui_kv(&auth.user_id, COLLECTION_KIND, &id)
        .await
    {
        Ok(Some(row)) => serde_json::from_str::<Value>(&row.payload_json)
            .unwrap_or_else(|_| json!({ "id": id, "createdAt": now_ms() })),
        Ok(None) => return not_found_error("Collection was not found"),
        Err(err) => return storage_error_response(&err, "update_collection"),
    };

    let mut obj: Map<String, Value> = existing.as_object().cloned().unwrap_or_default();
    if let Some(v) = body.get("name") {
        match validate_name(v) {
            Ok(n) => {
                obj.insert("name".to_string(), json!(n));
            }
            Err(msg) => return invalid_request_error(msg),
        }
    }
    if body.get("docIds").is_some_and(|v| !v.is_null()) {
        match validate_doc_ids(body.get("docIds")) {
            Ok(Some(ids)) => {
                obj.insert("docIds".to_string(), json!(ids));
            }
            Ok(None) => {}
            Err(msg) => return invalid_request_error(msg),
        }
    } else if body.get("docIds").is_some_and(Value::is_null) {
        obj.insert("docIds".to_string(), json!([]));
    }

    obj.insert("id".to_string(), json!(id));
    if !obj.get("createdAt").is_some_and(Value::is_i64) {
        obj.insert("createdAt".to_string(), json!(now_ms()));
    }
    obj.insert(
        "docIds".to_string(),
        obj.get("docIds").cloned().unwrap_or_else(|| json!([])),
    );
    let ts = now_ms();
    obj.insert("updatedAt".to_string(), json!(ts));
    let updated = Value::Object(obj);
    let Ok(payload_json) = serde_json::to_string(&updated) else {
        return invalid_request_error("Failed to serialize collection");
    };
    match state
        .storage
        .upsert_webui_kv(&auth.user_id, COLLECTION_KIND, &id, &payload_json, ts)
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "collection": updated }))).into_response(),
        Err(err) => storage_error_response(&err, "update_collection"),
    }
}

pub async fn delete_collection(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    if !valid_pack2_id(&id) {
        return invalid_request_error("Invalid collection id");
    }
    match state
        .storage
        .delete_webui_kv(&auth.user_id, COLLECTION_KIND, &id)
        .await
    {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "id": id, "deleted": deleted })),
        )
            .into_response(),
        Err(err) => storage_error_response(&err, "delete_collection"),
    }
}
