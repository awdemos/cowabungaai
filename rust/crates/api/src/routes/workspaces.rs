//! Workspace and team management endpoints.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::Response,
};
use serde_json::Value;

use crate::auth::AuthUser;
use crate::error::error_response;
use crate::state::AppState;

#[allow(unused_variables)]
pub async fn list_workspaces(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "list_workspaces not implemented",
        None,
    )
}

#[allow(unused_variables)]
pub async fn create_workspace(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "create_workspace not implemented",
        None,
    )
}

#[allow(unused_variables)]
pub async fn get_workspace(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "get_workspace not implemented",
        None,
    )
}

#[allow(unused_variables)]
pub async fn delete_workspace(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "delete_workspace not implemented",
        None,
    )
}

#[allow(unused_variables)]
pub async fn add_member(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "add_member not implemented",
        None,
    )
}

#[allow(unused_variables)]
pub async fn remove_member(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(params): Path<(String, String)>,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "remove_member not implemented",
        None,
    )
}
