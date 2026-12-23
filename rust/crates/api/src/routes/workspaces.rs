//! Workspace and team management endpoints.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cowabunga_db::StorageError;
use cowabunga_db::storage::{WorkspaceMemberRow, WorkspaceRow};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::{error_response, not_found_error};
use crate::routes::keys::summary_json;
use crate::state::AppState;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn bad(msg: &str) -> Response {
    error_response(StatusCode::BAD_REQUEST, "invalid_request_error", msg, None)
}

fn forbidden(msg: &str) -> Response {
    error_response(StatusCode::FORBIDDEN, "permission_error", msg, None)
}

fn server_err(err: &StorageError, action: &str) -> Response {
    tracing::warn!(error = %err, action, "workspace storage error");
    error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "Workspace storage error",
        None,
    )
}

fn valid_ws_name(name: &str) -> bool {
    let t = name.trim();
    (1..=80).contains(&t.chars().count()) && !name.chars().any(char::is_control)
}

fn valid_ws_id(id: &str) -> bool {
    (3..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_user_id_param(u: &str) -> bool {
    (1..=120).contains(&u.len())
        && u.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn ws_json(ws: &WorkspaceRow) -> Value {
    json!({
        "id": ws.id,
        "name": ws.name,
        "ownerUserId": ws.owner_user_id,
        "createdAt": ws.created_at,
    })
}

fn member_json(m: &WorkspaceMemberRow) -> Value {
    json!({
        "userId": m.user_id,
        "role": m.role,
        "createdAt": m.created_at,
    })
}

async fn is_ws_admin_or_owner(
    state: &AppState,
    ws_id: &str,
    ws_owner: &str,
    auth: &AuthUser,
) -> bool {
    if ws_owner == auth.user_id || auth.is_admin {
        return true;
    }
    state
        .storage
        .list_workspace_members(ws_id)
        .await
        .map(|list| {
            list.iter()
                .any(|m| m.user_id == auth.user_id && m.role == "admin")
        })
        .unwrap_or(false)
}

async fn is_ws_member(state: &AppState, ws_id: &str, ws_owner: &str, auth: &AuthUser) -> bool {
    if ws_owner == auth.user_id || auth.is_admin {
        return true;
    }
    state
        .storage
        .is_workspace_member(ws_id, &auth.user_id)
        .await
        .unwrap_or(false)
}

pub async fn list_workspaces(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state.storage.list_user_workspaces(&auth.user_id).await {
        Ok(list) => {
            let items: Vec<Value> = list.iter().map(ws_json).collect();
            (StatusCode::OK, Json(json!({ "workspaces": items }))).into_response()
        }
        Err(err) => server_err(&err, "list_user_workspaces"),
    }
}

pub async fn create_workspace(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(val)) = payload else {
        return bad("Body must be a JSON object with a 'name' field");
    };
    let Some(obj) = val.as_object() else {
        return bad("Body must be a JSON object with a 'name' field");
    };
    let Some(name_raw) = obj.get("name").and_then(Value::as_str) else {
        return bad("Workspace name is required");
    };
    if !valid_ws_name(name_raw) {
        return bad("Workspace name must be 1..80 non-control characters");
    }
    let name = name_raw.trim().to_string();
    let id = match obj.get("id").filter(|v| !v.is_null()) {
        Some(v) => {
            let Some(s) = v.as_str() else {
                return bad("Workspace id must be a string");
            };
            if !valid_ws_id(s) {
                return bad("Workspace id must match [A-Za-z0-9_-]{3,64}");
            }
            s.to_string()
        }
        None => format!("wsp_{}", Uuid::new_v4().simple()),
    };

    let ts = now_ms();
    match state
        .storage
        .create_workspace(&id, &name, &auth.user_id, ts)
        .await
    {
        Ok(()) => {
            let ws = WorkspaceRow {
                id,
                name,
                owner_user_id: auth.user_id.clone(),
                created_at: ts,
            };
            (
                StatusCode::CREATED,
                Json(json!({ "workspace": ws_json(&ws) })),
            )
                .into_response()
        }
        Err(StorageError::Conflict(msg)) => {
            error_response(StatusCode::CONFLICT, "invalid_request_error", msg, None)
        }
        Err(StorageError::NotFound) => error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "Not found",
            None,
        ),
        Err(err) => server_err(&err, "create_workspace"),
    }
}

pub async fn get_workspace(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    let ws = match state.storage.get_workspace(&id).await {
        Ok(Some(ws)) => ws,
        Ok(None) => return not_found_error("Workspace was not found"),
        Err(err) => return server_err(&err, "get_workspace"),
    };
    if !is_ws_member(&state, &id, &ws.owner_user_id, &auth).await {
        return forbidden("Not a workspace member");
    }
    let members = match state.storage.list_workspace_members(&id).await {
        Ok(m) => m,
        Err(err) => return server_err(&err, "list_workspace_members"),
    };
    let keys = match state.storage.list_api_keys(&ws.id).await {
        Ok(k) => k,
        Err(err) => return server_err(&err, "list_api_keys"),
    };
    let members_json: Vec<Value> = members.iter().map(member_json).collect();
    let keys_json: Vec<Value> = keys.iter().map(|s| summary_json(s, "")).collect();
    (
        StatusCode::OK,
        Json(json!({
            "workspace": ws_json(&ws),
            "members": members_json,
            "keys": keys_json,
        })),
    )
        .into_response()
}

pub async fn delete_workspace(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    let ws = match state.storage.get_workspace(&id).await {
        Ok(Some(ws)) => ws,
        Ok(None) => return not_found_error("Workspace was not found"),
        Err(err) => return server_err(&err, "get_workspace"),
    };
    if ws.owner_user_id != auth.user_id && !auth.is_admin {
        return forbidden("Only workspace owner can delete workspace");
    }
    match state
        .storage
        .delete_workspace(&ws.id, &ws.owner_user_id)
        .await
    {
        Ok(true) => (StatusCode::OK, Json(json!({ "deleted": true }))).into_response(),
        Ok(false) => not_found_error("Workspace was not found"),
        Err(err) => server_err(&err, "delete_workspace"),
    }
}

pub async fn add_member(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let ws = match state.storage.get_workspace(&id).await {
        Ok(Some(ws)) => ws,
        Ok(None) => return not_found_error("Workspace was not found"),
        Err(err) => return server_err(&err, "get_workspace"),
    };
    if !is_ws_admin_or_owner(&state, &ws.id, &ws.owner_user_id, &auth).await {
        return forbidden("Only workspace owner or admin can add members");
    }
    let Ok(Json(val)) = payload else {
        return bad("Body must be a JSON object with userId");
    };
    let Some(user_id) = val.get("userId").and_then(Value::as_str).map(str::trim) else {
        return bad("userId is required");
    };
    if !valid_user_id_param(user_id) {
        return bad("Invalid userId");
    }
    let role = val
        .get("role")
        .filter(|v| !v.is_null())
        .and_then(Value::as_str)
        .unwrap_or("member");
    if role != "member" && role != "admin" {
        return bad("role must be 'member' or 'admin'");
    }
    let target = user_id.to_string();
    match state
        .storage
        .add_workspace_member(&ws.id, &target, role, now_ms())
        .await
    {
        Ok(()) => {
            let _ = state.storage.ensure_user(&target, None, false).await;
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Err(StorageError::NotFound) => not_found_error("Workspace was not found"),
        Err(StorageError::Conflict(msg)) => {
            error_response(StatusCode::CONFLICT, "invalid_request_error", msg, None)
        }
        Err(err) => server_err(&err, "add_workspace_member"),
    }
}

pub async fn remove_member(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(params): Path<(String, String)>,
) -> Response {
    let (id, user_id) = params;
    let ws = match state.storage.get_workspace(&id).await {
        Ok(Some(ws)) => ws,
        Ok(None) => return not_found_error("Workspace was not found"),
        Err(err) => return server_err(&err, "get_workspace"),
    };
    let self_leave = auth.user_id == user_id;
    if !self_leave && !is_ws_admin_or_owner(&state, &ws.id, &ws.owner_user_id, &auth).await {
        return forbidden("Only workspace owner or admin can remove members");
    }

    let members = match state.storage.list_workspace_members(&id).await {
        Ok(m) => m,
        Err(err) => return server_err(&err, "list_workspace_members"),
    };
    let target_member = members.iter().find(|m| m.user_id == user_id);
    if ws.owner_user_id == user_id || target_member.is_some_and(|m| m.role == "owner") {
        return bad("cannot remove workspace owner");
    }
    if target_member.is_none() {
        return not_found_error("Member not found");
    }

    match state.storage.remove_workspace_member(&id, &user_id).await {
        Ok(true) => (StatusCode::OK, Json(json!({ "removed": true }))).into_response(),
        Ok(false) => not_found_error("Member not found"),
        Err(err) => server_err(&err, "remove_workspace_member"),
    }
}
