//! Internal session persistence and OIDC session minting endpoints.

use std::sync::Arc;

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use cowabunga_db::StorageError;
use cowabunga_db::storage::WebuiSessionRow;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{error_response, invalid_request_error, not_found_error};
use crate::routes::webui_chats::valid_pack2_id;
use crate::state::AppState;

const MAX_EXPIRY_SECS_MS: i64 = 30 * 86_400_000;
const SESSION_KEY_NAME: &str = "webui-oidc-session";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn server_error(message: &str) -> Response {
    error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        message,
        None,
    )
}

pub(crate) fn verify_internal_secret(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(), Response> {
    let expected = state.pack3.internal_session_secret.as_str();
    if expected.trim().is_empty() {
        return Err(not_found_error("Requested route was not found"));
    }
    let got = headers
        .get("x-cowabunga-internal-secret")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let got_digest = Sha256::digest(got.as_bytes());
    let expected_digest = Sha256::digest(expected.as_bytes());
    let mut diff: u8 = 0;
    for (a, b) in got_digest.iter().zip(expected_digest.iter()) {
        diff |= a ^ b;
    }
    if diff != 0 {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "Invalid internal session secret",
            None,
        ));
    }
    Ok(())
}

pub(crate) fn valid_session_user_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 120
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

pub(crate) fn valid_token_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn json_body(payload: Result<Json<Value>, JsonRejection>) -> Result<Value, Response> {
    match payload {
        Ok(Json(value)) if value.is_object() => Ok(value),
        _ => Err(invalid_request_error("Body must be a JSON object")),
    }
}

pub async fn put_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(resp) = verify_internal_secret(&state, &headers) {
        return resp;
    }
    let body = match json_body(payload) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let Some(token_hash) = body.get("tokenHash").and_then(Value::as_str) else {
        return invalid_request_error("tokenHash must be a 64-character hex string");
    };
    if !valid_token_hash(token_hash) {
        return invalid_request_error("tokenHash must be a 64-character hex string");
    }
    let Some(user_id) = body.get("userId").and_then(Value::as_str) else {
        return invalid_request_error("userId is invalid");
    };
    if !valid_session_user_id(user_id) {
        return invalid_request_error("userId is invalid");
    }
    let Some(api_key) = body.get("apiKey").and_then(Value::as_str) else {
        return invalid_request_error("apiKey must be a string of 1..512 characters");
    };
    if api_key.is_empty() || api_key.chars().count() > 512 || api_key.chars().any(char::is_control)
    {
        return invalid_request_error("apiKey must be a string of 1..512 characters");
    }
    let Some(api_key_id) = body.get("apiKeyId").and_then(Value::as_str) else {
        return invalid_request_error("apiKeyId is invalid");
    };
    if !valid_pack2_id(api_key_id) {
        return invalid_request_error("apiKeyId is invalid");
    }
    let now = now_ms();
    let Some(expires_at) = body.get("expiresAt").and_then(Value::as_i64) else {
        return invalid_request_error("expiresAt must be a valid millisecond timestamp");
    };
    if expires_at <= now || expires_at > now + MAX_EXPIRY_SECS_MS {
        return invalid_request_error("expiresAt must be in the future and within 30 days");
    }
    let revoke_on_logout = body
        .get("revokeOnLogout")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let created_at = body.get("createdAt").and_then(Value::as_i64).unwrap_or(now);

    let row = WebuiSessionRow {
        token_hash: token_hash.to_string(),
        user_id: user_id.to_string(),
        api_key: api_key.to_string(),
        api_key_id: api_key_id.to_string(),
        revoke_on_logout,
        expires_at,
        created_at,
    };
    match state.storage.put_webui_session(row, now).await {
        Ok(()) => (StatusCode::OK, Json(json!({"ok": true}))).into_response(),
        Err(err) => {
            tracing::warn!(error = %err, "put_webui_session storage error");
            server_error("Failed to store session")
        }
    }
}

pub async fn lookup_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(resp) = verify_internal_secret(&state, &headers) {
        return resp;
    }
    let body = match json_body(payload) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let Some(token_hash) = body.get("tokenHash").and_then(Value::as_str) else {
        return invalid_request_error("tokenHash must be a 64-character hex string");
    };
    if !valid_token_hash(token_hash) {
        return invalid_request_error("tokenHash must be a 64-character hex string");
    }
    match state.storage.get_webui_session(token_hash, now_ms()).await {
        Ok(Some(row)) => (
            StatusCode::OK,
            Json(json!({
                "userId": row.user_id,
                "apiKey": row.api_key,
                "apiKeyId": row.api_key_id,
                "revokeOnLogout": row.revoke_on_logout,
                "expiresAt": row.expires_at,
            })),
        )
            .into_response(),
        Ok(None) => not_found_error("Session was not found or has expired"),
        Err(err) => {
            tracing::warn!(error = %err, "get_webui_session storage error");
            server_error("Failed to look up session")
        }
    }
}

pub async fn delete_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(resp) = verify_internal_secret(&state, &headers) {
        return resp;
    }
    let body = match json_body(payload) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let Some(token_hash) = body.get("tokenHash").and_then(Value::as_str) else {
        return invalid_request_error("tokenHash must be a 64-character hex string");
    };
    if !valid_token_hash(token_hash) {
        return invalid_request_error("tokenHash must be a 64-character hex string");
    }
    match state.storage.delete_webui_session(token_hash).await {
        Ok(Some(row)) => {
            if row.revoke_on_logout {
                match state
                    .storage
                    .revoke_api_key(&row.user_id, &row.api_key_id)
                    .await
                {
                    Ok(()) | Err(StorageError::NotFound) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "revoke_api_key failed on session delete");
                    }
                }
            }
            (StatusCode::OK, Json(json!({"deleted": true}))).into_response()
        }
        Ok(None) => (StatusCode::OK, Json(json!({"deleted": false}))).into_response(),
        Err(err) => {
            tracing::warn!(error = %err, "delete_webui_session storage error");
            server_error("Failed to delete session")
        }
    }
}

pub async fn oidc_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(resp) = verify_internal_secret(&state, &headers) {
        return resp;
    }
    let body = match json_body(payload) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let Some(user_id) = body.get("userId").and_then(Value::as_str) else {
        return invalid_request_error("userId is invalid");
    };
    if !valid_session_user_id(user_id) {
        return invalid_request_error("userId is invalid");
    }
    let email = body
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 254 && !s.chars().any(char::is_control))
        .map(str::to_string);
    let session_key_name = match body.get("keyName").and_then(Value::as_str) {
        Some("webui-passkey-session") => "webui-passkey-session",
        _ => SESSION_KEY_NAME,
    };
    let is_admin_hint = body
        .get("isAdmin")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Err(err) = state
        .storage
        .ensure_user(user_id, email.as_deref(), is_admin_hint)
        .await
    {
        tracing::warn!(error = %err, "ensure_user failed during oidc session provisioning");
        return server_error("Failed to provision user");
    }

    match state.storage.list_api_keys(user_id).await {
        Ok(keys) => {
            let mut session_keys: Vec<_> = keys
                .into_iter()
                .filter(|s| s.name == session_key_name && s.is_active)
                .collect();
            if session_keys.len() >= 8 {
                session_keys.sort_by(|a, b| {
                    a.created_at
                        .cmp(&b.created_at)
                        .then_with(|| a.id.cmp(&b.id))
                });
                let revoke_count = session_keys.len() - 7;
                for s in session_keys.iter().take(revoke_count) {
                    match state.storage.revoke_api_key(user_id, &s.id).await {
                        Ok(()) | Err(StorageError::NotFound) => {}
                        Err(err) => {
                            tracing::warn!(error = %err, "revoke_api_key failed during session key pruning");
                        }
                    }
                }
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "list_api_keys failed during session key pruning");
        }
    }

    let raw_key = format!("cb-{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let key_id = format!("key-{}", &Uuid::new_v4().simple().to_string()[..24]);
    let key_hash = hex::encode(Sha256::digest(raw_key.as_bytes()));

    match state
        .storage
        .insert_api_key(user_id, &key_id, &key_hash, session_key_name)
        .await
    {
        Ok(()) => {
            let is_admin = state.storage.is_admin_user(user_id).await.unwrap_or(false);
            (
                StatusCode::OK,
                Json(json!({
                    "apiKey": raw_key,
                    "apiKeyId": key_id,
                    "userId": user_id,
                    "isAdmin": is_admin,
                })),
            )
                .into_response()
        }
        Err(StorageError::Conflict(msg)) => {
            error_response(StatusCode::CONFLICT, "invalid_request_error", msg, None)
        }
        Err(err) => {
            tracing::warn!(error = %err, "insert_api_key failed during oidc session mint");
            server_error("Failed to create session API key")
        }
    }
}
