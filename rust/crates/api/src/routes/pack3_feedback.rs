//! Pack 3 per-message feedback endpoints stored in webui KV.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Extension, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cowabunga_db::StorageError;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error};
use crate::routes::pack3_prefs::valid_kv_id;
use crate::state::AppState;

const KIND: &str = "feedback";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn kv_feedback_id(client_id: &str) -> String {
    if valid_kv_id(client_id) {
        client_id.to_string()
    } else {
        let digest = hex::encode(Sha256::digest(client_id.as_bytes()));
        format!("fb-{}", &digest[..32])
    }
}

fn storage_error(err: &StorageError, action: &str) -> Response {
    tracing::warn!(error = %err, action, "feedback storage error");
    match err {
        StorageError::Conflict(msg) => {
            error_response(StatusCode::CONFLICT, "invalid_request_error", msg, None)
        }
        _ => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "Failed to persist feedback",
            None,
        ),
    }
}

pub async fn get_feedback(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state.storage.list_webui_kv(&auth.user_id, KIND).await {
        Ok(rows) => {
            let mut map = Map::new();
            let mut list = Vec::new();
            for row in rows {
                if let Ok(payload @ Value::Object(_)) =
                    serde_json::from_str::<Value>(&row.payload_json)
                {
                    let key = payload
                        .get("key")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or(row.id);
                    map.insert(key, payload.clone());
                    list.push(payload);
                }
            }
            (
                StatusCode::OK,
                Json(json!({ "items": Value::Object(map), "list": list })),
            )
                .into_response()
        }
        Err(err) => storage_error(&err, "get_feedback"),
    }
}

fn opt_bounded_string(
    body: &Value,
    field: &str,
    max_chars: usize,
) -> Result<Option<(String, Value)>, Response> {
    match body.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_str() {
            Some(s) if s.chars().count() <= max_chars => {
                Ok(Some((field.to_string(), Value::String(s.to_string()))))
            }
            _ => Err(invalid_request_error(format!(
                "{field} must be a string of at most {max_chars} characters"
            ))),
        },
    }
}

pub async fn put_feedback(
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
    let Some(id) = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.chars().count() <= 300)
    else {
        return invalid_request_error("id must be a string of 1..300 characters");
    };

    let rating = match body.get("rating") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(s)) if s == "up" || s == "down" => Value::String(s.clone()),
        _ => {
            return invalid_request_error("rating must be \"up\", \"down\", or null");
        }
    };

    let mut tags_val: Option<Value> = None;
    if let Some(t) = body.get("tags") {
        if !t.is_null() {
            let Some(arr) = t.as_array() else {
                return invalid_request_error("tags must be an array of up to 10 strings");
            };
            if arr.len() > 10 {
                return invalid_request_error("tags may contain at most 10 entries");
            }
            let mut clean_tags = Vec::with_capacity(arr.len());
            for item in arr {
                match item.as_str() {
                    Some(s) if s.chars().count() <= 32 => {
                        clean_tags.push(Value::String(s.to_string()));
                    }
                    _ => {
                        return invalid_request_error(
                            "each tag must be a string of at most 32 characters",
                        );
                    }
                }
            }
            tags_val = Some(Value::Array(clean_tags));
        }
    }

    let mut clean = Map::new();
    clean.insert("id".to_string(), Value::String(id.to_string()));
    clean.insert("key".to_string(), Value::String(id.to_string()));
    clean.insert("rating".to_string(), rating);
    clean.insert("updatedAt".to_string(), json!(now_ms()));
    if let Some(t) = tags_val {
        clean.insert("tags".to_string(), t);
    }

    for (field, max) in [
        ("note", 1000usize),
        ("model", 120),
        ("prompt", 4000),
        ("response", 12000),
        ("threadId", 80),
    ] {
        match opt_bounded_string(&body, field, max) {
            Ok(Some((k, v))) => {
                clean.insert(k, v);
            }
            Ok(None) => {}
            Err(resp) => return resp,
        }
    }

    let kv_id = kv_feedback_id(id);
    let payload_obj = Value::Object(clean);
    let Ok(serialized) = serde_json::to_string(&payload_obj) else {
        return invalid_request_error("Feedback could not be serialized");
    };
    let ts = now_ms();
    match state
        .storage
        .upsert_webui_kv(&auth.user_id, KIND, &kv_id, &serialized, ts)
        .await
    {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "key": id, "item": payload_obj })),
        )
            .into_response(),
        Err(err) => storage_error(&err, "put_feedback"),
    }
}

pub async fn export_feedback(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state.storage.list_webui_kv(&auth.user_id, KIND).await {
        Ok(rows) => {
            let items: Vec<Value> = rows
                .into_iter()
                .filter_map(|r| serde_json::from_str::<Value>(&r.payload_json).ok())
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "exportedAt": now_ms(),
                    "count": items.len(),
                    "items": items,
                })),
            )
                .into_response()
        }
        Err(err) => storage_error(&err, "export_feedback"),
    }
}
