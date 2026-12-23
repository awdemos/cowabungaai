//! Observability, tracing, and cost accounting admin endpoints.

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
pub async fn get_observability(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    req: axum::extract::Request,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "get_observability not implemented",
        None,
    )
}

#[allow(unused_variables)]
pub async fn get_trace(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(trace_id): Path<String>,
) -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "server_error",
        "get_trace not implemented",
        None,
    )
}
