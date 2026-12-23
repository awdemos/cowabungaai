//! Internal WebAuthn credential persistence endpoints (shared-secret guarded).

use std::sync::Arc;

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::state::AppState;

#[allow(unused_variables)]
pub async fn put_passkey(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({"error": "put_passkey not implemented"})),
    )
        .into_response()
}

#[allow(unused_variables)]
pub async fn get_passkey(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({"error": "get_passkey not implemented"})),
    )
        .into_response()
}

#[allow(unused_variables)]
pub async fn list_passkeys(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({"error": "list_passkeys not implemented"})),
    )
        .into_response()
}

#[allow(unused_variables)]
pub async fn touch_passkey(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({"error": "touch_passkey not implemented"})),
    )
        .into_response()
}

#[allow(unused_variables)]
pub async fn delete_passkey(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({"error": "delete_passkey not implemented"})),
    )
        .into_response()
}
