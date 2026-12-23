//! Internal WebAuthn credential persistence endpoints (shared-secret guarded).

use std::sync::Arc;

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use cowabunga_db::StorageError;
use cowabunga_db::storage::WebauthnCredentialRow;
use serde_json::{Value, json};

use crate::error::error_response;
use crate::routes::internal_sessions::verify_internal_secret;
use crate::state::AppState;

fn bad(msg: &str) -> Response {
    error_response(StatusCode::BAD_REQUEST, "invalid_request_error", msg, None)
}

fn server_error(msg: &str) -> Response {
    error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error", msg, None)
}

fn body_obj(
    payload: Result<Json<Value>, JsonRejection>,
) -> Result<serde_json::Map<String, Value>, Response> {
    match payload {
        Ok(Json(v)) => match v.as_object() {
            Some(obj) => Ok(obj.clone()),
            None => Err(bad("Body must be a JSON object")),
        },
        Err(_) => Err(bad("Body must be a JSON object")),
    }
}

fn row_json(r: &WebauthnCredentialRow) -> Value {
    json!({
        "credId": r.cred_id,
        "userId": r.user_id,
        "label": r.label,
        "passkeyJson": r.passkey_json,
        "createdAt": r.created_at,
        "lastUsedAt": r.last_used_at,
    })
}

pub async fn put_passkey(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(resp) = verify_internal_secret(&state, &headers) {
        return resp;
    }
    let obj = match body_obj(payload) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(cred_id) = obj.get("credId").and_then(Value::as_str).map(str::trim) else {
        return bad("credId is required");
    };
    let Some(user_id) = obj.get("userId").and_then(Value::as_str).map(str::trim) else {
        return bad("userId is required");
    };
    if cred_id.is_empty() || user_id.is_empty() {
        return bad("credId and userId must not be empty");
    }
    let label = obj
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("Passkey")
        .trim()
        .to_string();
    let passkey_json = match obj.get("passkeyJson").and_then(Value::as_str) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => match obj.get("passkey").filter(|v| v.is_object()) {
            Some(pv) => serde_json::to_string(pv).unwrap_or_default(),
            None => String::new(),
        },
    };
    if passkey_json.is_empty() {
        return bad("passkeyJson is required");
    }
    let created_at = obj
        .get("createdAt")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());

    let row = WebauthnCredentialRow {
        cred_id: cred_id.to_string(),
        user_id: user_id.to_string(),
        label,
        passkey_json,
        created_at,
        last_used_at: None,
    };
    match state.storage.upsert_webauthn_credential(row).await {
        Ok(()) => (StatusCode::OK, Json(json!({"ok": true}))).into_response(),
        Err(StorageError::Conflict(msg)) => {
            error_response(StatusCode::CONFLICT, "invalid_request_error", msg, None)
        }
        Err(err) => {
            tracing::warn!(error = %err, "upsert_webauthn_credential failed");
            server_error("Failed to store passkey")
        }
    }
}

pub async fn get_passkey(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(resp) = verify_internal_secret(&state, &headers) {
        return resp;
    }
    let obj = match body_obj(payload) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(cred_id) = obj.get("credId").and_then(Value::as_str).map(str::trim) else {
        return bad("credId is required");
    };
    if cred_id.is_empty() {
        return bad("credId must not be empty");
    }
    match state.storage.get_webauthn_credential(cred_id).await {
        Ok(Some(row)) => {
            (StatusCode::OK, Json(json!({"credential": row_json(&row)}))).into_response()
        }
        Ok(None) => (StatusCode::OK, Json(json!({"credential": Value::Null}))).into_response(),
        Err(err) => {
            tracing::warn!(error = %err, "get_webauthn_credential failed");
            server_error("Failed to fetch passkey")
        }
    }
}

pub async fn list_passkeys(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(resp) = verify_internal_secret(&state, &headers) {
        return resp;
    }
    let obj = match body_obj(payload) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(user_id) = obj.get("userId").and_then(Value::as_str).map(str::trim) else {
        return bad("userId is required");
    };
    if user_id.is_empty() {
        return bad("userId must not be empty");
    }
    match state.storage.list_webauthn_credentials(user_id).await {
        Ok(rows) => {
            let items: Vec<Value> = rows.iter().map(row_json).collect();
            (StatusCode::OK, Json(json!({"credentials": items}))).into_response()
        }
        Err(err) => {
            tracing::warn!(error = %err, "list_webauthn_credentials failed");
            server_error("Failed to list passkeys")
        }
    }
}

pub async fn touch_passkey(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(resp) = verify_internal_secret(&state, &headers) {
        return resp;
    }
    let obj = match body_obj(payload) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(cred_id) = obj.get("credId").and_then(Value::as_str).map(str::trim) else {
        return bad("credId is required");
    };
    let Some(passkey_json) = obj.get("passkeyJson").and_then(Value::as_str) else {
        return bad("passkeyJson is required");
    };
    if cred_id.is_empty() || passkey_json.is_empty() {
        return bad("credId and passkeyJson must not be empty");
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    match state
        .storage
        .touch_webauthn_credential(cred_id, passkey_json, now_ms)
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({"ok": true}))).into_response(),
        Err(StorageError::NotFound) => error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "Passkey not found",
            None,
        ),
        Err(err) => {
            tracing::warn!(error = %err, "touch_webauthn_credential failed");
            server_error("Failed to update passkey")
        }
    }
}

pub async fn delete_passkey(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(resp) = verify_internal_secret(&state, &headers) {
        return resp;
    }
    let obj = match body_obj(payload) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(user_id) = obj.get("userId").and_then(Value::as_str).map(str::trim) else {
        return bad("userId is required");
    };
    let Some(cred_id) = obj.get("credId").and_then(Value::as_str).map(str::trim) else {
        return bad("credId is required");
    };
    if user_id.is_empty() || cred_id.is_empty() {
        return bad("userId and credId must not be empty");
    }
    match state
        .storage
        .delete_webauthn_credential(user_id, cred_id)
        .await
    {
        Ok(deleted) => (StatusCode::OK, Json(json!({"deleted": deleted}))).into_response(),
        Err(err) => {
            tracing::warn!(error = %err, "delete_webauthn_credential failed");
            server_error("Failed to delete passkey")
        }
    }
}
