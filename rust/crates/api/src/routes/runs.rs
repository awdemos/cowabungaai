//! Resumable and background run endpoints.

use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};

use crate::auth::AuthUser;
use crate::error::error_response;
use crate::state::AppState;

#[allow(unused_variables)]
pub async fn list_runs(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "list_runs not implemented",
        None,
    )
}

#[allow(unused_variables)]
pub async fn get_run(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(run_id): Path<String>,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "get_run not implemented",
        None,
    )
}

#[allow(unused_variables)]
pub async fn stream_run(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(run_id): Path<String>,
    req: axum::extract::Request,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "stream_run not implemented",
        None,
    )
}

#[allow(unused_variables)]
pub async fn cancel_run(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(run_id): Path<String>,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "cancel_run not implemented",
        None,
    )
}
