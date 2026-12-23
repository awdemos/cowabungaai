//! Authenticated API key management endpoints.
//!
//! Keys are bound to the authenticated principal's `user_id` (or a workspace id
//! for workspace-bound keys), stored as SHA-256 hex hashes only, and listed
//! without hash or plaintext material. The raw secret is returned only once.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cowabunga_db::StorageError;
use cowabunga_db::storage::{ApiKeySummary, KeyPolicy};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::{AuthUser, parse_cidr_or_ip};
use crate::error::error_response;
use crate::state::AppState;

pub const MAX_KEY_NAME_CHARS: usize = 64;
pub const VALID_SCOPES: [&str; 5] = [
    "models:read",
    "chat:write",
    "tools:execute",
    "keys:manage",
    "admin:read",
];
const MAX_ALLOWED_MODELS: usize = 32;
const MAX_ALLOWED_CIDRS: usize = 32;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateKeyBody {
    pub name: String,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default, rename = "allowedModels")]
    pub allowed_models: Option<Vec<String>>,
    #[serde(default, rename = "allowedCidrs")]
    pub allowed_cidrs: Option<Vec<String>>,
    #[serde(default, rename = "workspaceId")]
    pub workspace_id: Option<String>,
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

pub(crate) fn summary_json(s: &ApiKeySummary, current_key_id: &str) -> Value {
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

fn bad_req(msg: &str) -> Response {
    error_response(StatusCode::BAD_REQUEST, "invalid_request_error", msg, None)
}

fn forbidden(msg: &str) -> Response {
    error_response(StatusCode::FORBIDDEN, "permission_error", msg, None)
}

fn storage_500(err: &StorageError, action: &str) -> Response {
    tracing::warn!(error = %err, action, "api key storage error");
    error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "Failed to process API key request",
        None,
    )
}

fn valid_ws_id(ws_id: &str) -> bool {
    (1..=64).contains(&ws_id.len())
        && ws_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub(crate) fn parse_scopes_field(
    raw: Option<&Vec<String>>,
    caller_scopes: &[String],
) -> Result<Vec<String>, Response> {
    let Some(items) = raw else {
        return Ok(caller_scopes.to_vec());
    };
    if items.is_empty() {
        return Err(bad_req(
            "scopes must be omitted for an unrestricted key or contain at least one scope",
        ));
    }
    if items.len() > VALID_SCOPES.len() {
        return Err(bad_req("Too many scopes"));
    }
    let mut out: Vec<String> = Vec::with_capacity(items.len());
    for s in items {
        if !VALID_SCOPES.contains(&s.as_str()) {
            return Err(bad_req("Unknown API key scope"));
        }
        if !out.contains(s) {
            out.push(s.clone());
        }
    }
    if !caller_scopes.is_empty() && !out.iter().all(|s| caller_scopes.contains(s)) {
        return Err(forbidden("cannot grant scopes broader than caller key"));
    }
    Ok(out)
}

pub(crate) fn parse_allowed_models_field(
    raw: Option<&Vec<String>>,
    caller_models: &[String],
) -> Result<Vec<String>, Response> {
    let Some(items) = raw else {
        return Ok(caller_models.to_vec());
    };
    if items.len() > MAX_ALLOWED_MODELS {
        return Err(bad_req("Too many allowedModels entries (max 32)"));
    }
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let t = item.trim();
        if t.is_empty() || t.chars().count() > 200 || t.chars().any(char::is_control) {
            return Err(bad_req(
                "Each allowedModels entry must be 1..200 non-control characters",
            ));
        }
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    if !caller_models.is_empty() {
        if out.is_empty() {
            return Ok(caller_models.to_vec());
        }
        if !out.iter().all(|m| caller_models.contains(m)) {
            return Err(forbidden("cannot grant models broader than caller key"));
        }
    }
    Ok(out)
}

pub(crate) fn parse_allowed_cidrs_field(
    raw: Option<&Vec<String>>,
    caller_cidrs: &[String],
) -> Result<Vec<String>, Response> {
    if !caller_cidrs.is_empty() {
        return Ok(caller_cidrs.to_vec());
    }
    let Some(items) = raw else {
        return Ok(Vec::new());
    };
    if items.len() > MAX_ALLOWED_CIDRS {
        return Err(bad_req("Too many allowedCidrs entries (max 32)"));
    }
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let t = item.trim();
        if !(1..=128).contains(&t.len()) {
            return Err(bad_req("invalid CIDR or IP in allowedCidrs"));
        }
        let Some(net) = parse_cidr_or_ip(t) else {
            return Err(bad_req("invalid CIDR or IP in allowedCidrs"));
        };
        let canon = net.trunc().to_string();
        if !out.contains(&canon) {
            out.push(canon);
        }
    }
    Ok(out)
}

fn extract_string_vec_field(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, Response> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                match v.as_str() {
                    Some(s) => out.push(s.to_string()),
                    None => {
                        return Err(bad_req(&format!("{key} must be an array of strings")));
                    }
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(bad_req(&format!("{key} must be an array of strings"))),
    }
}

pub(crate) fn user_can_access_ws(ws_owner: &str, is_member: bool, auth: &AuthUser) -> bool {
    auth.is_admin || auth.user_id == ws_owner || is_member
}

pub async fn list_keys(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    req: axum::extract::Request,
) -> Response {
    let ws_filter = req.uri().query().and_then(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(k, _)| k == "workspaceId")
            .map(|(_, v)| v.into_owned())
    });
    if let Some(ws_id) = ws_filter.filter(|s| !s.trim().is_empty()) {
        let ws = match state.storage.get_workspace(&ws_id).await {
            Ok(Some(ws)) => ws,
            Ok(None) => {
                return error_response(
                    StatusCode::NOT_FOUND,
                    "invalid_request_error",
                    "workspace not found",
                    None,
                );
            }
            Err(err) => return storage_500(&err, "get_workspace"),
        };
        let is_member = state
            .storage
            .is_workspace_member(&ws.id, &auth.user_id)
            .await
            .unwrap_or(false);
        if !user_can_access_ws(&ws.owner_user_id, is_member, &auth) {
            return forbidden("Not a workspace member");
        }
        return match state.storage.list_api_keys(&ws.id).await {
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
            Err(err) => storage_500(&err, "list_api_keys"),
        };
    }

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

    let scopes = match parse_scopes_field(body.scopes.as_ref(), &auth.scopes) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if !auth.scopes.is_empty() && scopes.is_empty() {
        return forbidden("cannot grant scopes broader than caller key");
    }
    let allowed_models =
        match parse_allowed_models_field(body.allowed_models.as_ref(), &auth.allowed_models) {
            Ok(m) => m,
            Err(r) => return r,
        };
    let allowed_cidrs =
        match parse_allowed_cidrs_field(body.allowed_cidrs.as_ref(), &auth.allowed_cidrs) {
            Ok(c) => c,
            Err(r) => return r,
        };

    let mut workspace_id: Option<String> = None;
    let target_user_id = if let Some(raw_ws) = body.workspace_id.as_deref() {
        let ws_id = raw_ws.trim();
        if !valid_ws_id(ws_id) {
            return bad_req("Invalid workspaceId");
        }
        let ws = match state.storage.get_workspace(ws_id).await {
            Ok(Some(w)) => w,
            Ok(None) => {
                return error_response(
                    StatusCode::NOT_FOUND,
                    "invalid_request_error",
                    "workspace not found",
                    None,
                );
            }
            Err(err) => return storage_500(&err, "get_workspace"),
        };
        let is_member = state
            .storage
            .is_workspace_member(&ws.id, &auth.user_id)
            .await
            .unwrap_or(false);
        if !user_can_access_ws(&ws.owner_user_id, is_member, &auth) {
            return forbidden("not a workspace member");
        }
        workspace_id = Some(ws.id.clone());
        ws.id
    } else {
        auth.user_id.clone()
    };

    let policy = KeyPolicy {
        scopes: scopes.clone(),
        allowed_models: allowed_models.clone(),
        allowed_cidrs: allowed_cidrs.clone(),
        workspace_id: workspace_id.clone(),
    };

    let raw_key = format!("cb-{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let key_hash = hex::encode(Sha256::digest(raw_key.as_bytes()));
    let key_id = format!("key-{}", &key_hash[..24]);

    match state
        .storage
        .insert_api_key_with_policy(&target_user_id, &key_id, &key_hash, &name, &policy)
        .await
    {
        Ok(()) => (
            StatusCode::CREATED,
            Json(json!({
                "id": key_id,
                "object": "api_key",
                "name": name,
                "key": raw_key,
                "scopes": scopes,
                "allowedModels": allowed_models,
                "allowedCidrs": allowed_cidrs,
                "workspaceId": workspace_id,
                "userId": target_user_id,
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

async fn find_key_summary(
    state: &AppState,
    auth: &AuthUser,
    key_id: &str,
) -> Result<Option<(String, ApiKeySummary)>, StorageError> {
    for s in state.storage.list_api_keys(&auth.user_id).await? {
        if s.id == key_id {
            return Ok(Some((auth.user_id.clone(), s)));
        }
    }
    let workspaces = state.storage.list_user_workspaces(&auth.user_id).await?;
    for ws in workspaces {
        for s in state.storage.list_api_keys(&ws.id).await? {
            if s.id == key_id {
                let is_member = state
                    .storage
                    .is_workspace_member(&ws.id, &auth.user_id)
                    .await
                    .unwrap_or(false);
                if user_can_access_ws(&ws.owner_user_id, is_member, auth) {
                    return Ok(Some((ws.id.clone(), s)));
                }
            }
        }
    }
    Ok(None)
}

pub async fn update_key_policy(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(key_id): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if key_id.is_empty() || key_id.len() > 80 {
        return bad_req("Invalid API key id");
    }
    let Ok(Json(val)) = payload else {
        return bad_req("Body must be a JSON object");
    };
    let Some(obj) = val.as_object() else {
        return bad_req("Body must be a JSON object");
    };

    let (target_user_id, existing) = match find_key_summary(&state, &auth, &key_id).await {
        Ok(Some(found)) => found,
        Ok(None) => {
            return error_response(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                "API key was not found",
                None,
            );
        }
        Err(err) => return storage_500(&err, "find_key_summary"),
    };

    let scopes_input = match extract_string_vec_field(obj, "scopes") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let models_input = match extract_string_vec_field(obj, "allowedModels") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let cidrs_input = match extract_string_vec_field(obj, "allowedCidrs") {
        Ok(v) => v,
        Err(r) => return r,
    };

    let scopes = if let Some(s) = scopes_input {
        match parse_scopes_field(Some(&s), &auth.scopes) {
            Ok(v) => v,
            Err(r) => return r,
        }
    } else if !auth.scopes.is_empty() && existing.scopes.is_empty() {
        return forbidden("cannot strip scopes on a scoped caller key");
    } else {
        for sc in &existing.scopes {
            if !auth.scopes.is_empty() && !auth.scopes.contains(sc) {
                return forbidden("cannot grant scopes broader than caller key");
            }
        }
        existing.scopes.clone()
    };
    if !auth.scopes.is_empty() && scopes.is_empty() {
        return forbidden("cannot grant scopes broader than caller key");
    }

    let allowed_models = if models_input.is_some() {
        match parse_allowed_models_field(models_input.as_ref(), &auth.allowed_models) {
            Ok(v) => v,
            Err(r) => return r,
        }
    } else {
        if !auth.allowed_models.is_empty()
            && (existing.allowed_models.is_empty()
                || !existing
                    .allowed_models
                    .iter()
                    .all(|m| auth.allowed_models.contains(m)))
        {
            return forbidden("cannot grant models broader than caller key");
        }
        existing.allowed_models.clone()
    };

    let allowed_cidrs = if !auth.allowed_cidrs.is_empty() {
        auth.allowed_cidrs.clone()
    } else if let Some(c) = cidrs_input {
        match parse_allowed_cidrs_field(Some(&c), &[]) {
            Ok(v) => v,
            Err(r) => return r,
        }
    } else {
        existing.allowed_cidrs.clone()
    };

    let policy = KeyPolicy {
        scopes: scopes.clone(),
        allowed_models: allowed_models.clone(),
        allowed_cidrs: allowed_cidrs.clone(),
        workspace_id: existing.workspace_id.clone(),
    };

    match state
        .storage
        .update_api_key_policy(&target_user_id, &key_id, &policy)
        .await
    {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "id": key_id,
                "scopes": scopes,
                "allowedModels": allowed_models,
                "allowedCidrs": allowed_cidrs,
            })),
        )
            .into_response(),
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "API key was not found",
            None,
        ),
        Err(StorageError::Conflict(msg)) => {
            error_response(StatusCode::BAD_REQUEST, "invalid_request_error", msg, None)
        }
        Err(err) => storage_500(&err, "update_api_key_policy"),
    }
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
        Ok(()) => {
            return (
                StatusCode::OK,
                Json(json!({ "id": key_id, "object": "api_key.deleted", "deleted": true })),
            )
                .into_response();
        }
        Err(StorageError::NotFound) => {}
        Err(err) => {
            tracing::warn!(error = %err, "revoke_api_key storage error");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to revoke API key",
                None,
            );
        }
    }

    if let Ok(workspaces) = state.storage.list_user_workspaces(&auth.user_id).await {
        for ws in workspaces {
            if let Ok(keys) = state.storage.list_api_keys(&ws.id).await {
                let found_active = keys.iter().any(|k| k.id == key_id && k.is_active);
                if found_active
                    && matches!(
                        state.storage.revoke_api_key(&ws.id, &key_id).await,
                        Ok(()) | Err(StorageError::NotFound)
                    )
                {
                    return (
                        StatusCode::OK,
                        Json(json!({ "id": key_id, "object": "api_key.deleted", "deleted": true })),
                    )
                        .into_response();
                }
            }
        }
    }

    error_response(
        StatusCode::NOT_FOUND,
        "invalid_request_error",
        "API key not found",
        None,
    )
}
