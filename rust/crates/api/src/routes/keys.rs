//! Authenticated API key management endpoints.
//!
//! Keys are bound to the authenticated principal's `user_id`, stored as
//! SHA-256 hex hashes only, and listed without hash or plaintext material.
//! The raw secret is returned only once in the creation response.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Extension, Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::error_response;
use crate::state::AppState;

pub const MAX_KEY_NAME_CHARS: usize = 64;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateKeyBody {
    pub name: String,
}

pub fn validate_key_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Key name must not be empty");
    }
    if trimmed.chars().count() > MAX_KEY_NAME_CHARS {
        return Err("Key name must be 64 characters or fewer");
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Key name must not contain control characters");
    }
    Ok(trimmed.to_string())
}

fn summary_json(s: &cowabunga_db::storage::ApiKeySummary, current_key_id: &str) -> Value {
    json!({
        "id": s.id,
        "object": "api_key",
        "name": s.name,
        "created_at": s.created_at,
        "last_used_at": s.last_used_at,
        "is_active": s.is_active,
        "current": s.id == current_key_id,
        "scopes": s.scopes,
        "allowedModels": s.allowed_models,
        "allowedCidrs": s.allowed_cidrs,
        "workspaceId": s.workspace_id,
    })
}

pub async fn list_keys(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state.storage.list_api_keys(&auth.user_id).await {
        Ok(items) => {
            let data: Vec<Value> = items
                .iter()
                .map(|s| summary_json(s, &auth.api_key_id))
                .collect();
            (
                StatusCode::OK,
                Json(json!({ "object": "list", "data": data })),
            )
                .into_response()
        }
        Err(err) => {
            tracing::warn!(error = %err, "list_api_keys storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to list API keys",
                None,
            )
        }
    }
}

pub async fn create_key(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<CreateKeyBody>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "Body must be JSON with a string 'name' field",
            None,
        );
    };
    let name = match validate_key_name(&body.name) {
        Ok(n) => n,
        Err(msg) => {
            return error_response(StatusCode::BAD_REQUEST, "invalid_request_error", msg, None);
        }
    };

    let raw_key = format!("cb-{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let key_hash = hex::encode(Sha256::digest(raw_key.as_bytes()));
    let key_id = format!("key-{}", &key_hash[..24]);

    match state
        .storage
        .insert_api_key(&auth.user_id, &key_id, &key_hash, &name)
        .await
    {
        Ok(()) => (
            StatusCode::CREATED,
            Json(json!({
                "id": key_id,
                "object": "api_key",
                "name": name,
                "key": raw_key,
            })),
        )
            .into_response(),
        Err(cowabunga_db::StorageError::Conflict(msg)) => {
            error_response(StatusCode::CONFLICT, "invalid_request_error", msg, None)
        }
        Err(err) => {
            tracing::warn!(error = %err, "insert_api_key storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to create API key",
                None,
            )
        }
    }
}

pub async fn update_key_policy(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(key_id): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let _ = (state, auth, key_id, payload);
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "update_key_policy not implemented",
        None,
    )
}

pub async fn revoke_key(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(key_id): Path<String>,
) -> Response {
    if key_id.is_empty()
        || key_id.len() > 80
        || !key_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "Invalid API key id",
            None,
        );
    }
    if key_id == auth.api_key_id {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "Cannot revoke the API key used for this request. Use a different key to revoke it.",
            None,
        );
    }

    match state.storage.revoke_api_key(&auth.user_id, &key_id).await {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({ "id": key_id, "object": "api_key.deleted", "deleted": true })),
        )
            .into_response(),
        Err(cowabunga_db::StorageError::NotFound) => error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "API key not found",
            None,
        ),
        Err(err) => {
            tracing::warn!(error = %err, "revoke_api_key storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to revoke API key",
                None,
            )
        }
    }
}
