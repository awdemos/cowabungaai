//! API-key authentication extractor.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{FromRequestParts, Request},
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::error::error_response;
use crate::state::AppState;

/// Authenticated request principal.
#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user_id: String,
    pub api_key_id: String,
    pub api_key_name: String,
    pub is_admin: bool,
    pub scopes: Vec<String>,
    pub allowed_models: Vec<String>,
    pub allowed_cidrs: Vec<String>,
    pub workspace_id: Option<String>,
    pub client_ip: String,
}

/// Extract an Authorization header of the form `Bearer <api-key>` and validate
/// it against the configured storage backend.
impl FromRequestParts<Arc<AppState>> for AuthUser {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .ok_or(AuthError::Missing)?;

        let token = header
            .strip_prefix("Bearer ")
            .or_else(|| header.strip_prefix("bearer "))
            .ok_or(AuthError::Malformed)?;

        match state.storage.get_api_key(token).await {
            Ok(record) => {
                let _ = state.storage.record_api_key_usage(&record.id).await;
                let is_admin = state
                    .storage
                    .is_admin_user(&record.user_id)
                    .await
                    .unwrap_or(false);
                let client_ip = parts
                    .extensions
                    .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                    .map(|c| c.0.ip().to_string())
                    .unwrap_or_else(|| "127.0.0.1".to_string());
                Ok(AuthUser {
                    user_id: record.user_id,
                    api_key_id: record.id,
                    api_key_name: record.name,
                    is_admin,
                    scopes: record.scopes,
                    allowed_models: record.allowed_models,
                    allowed_cidrs: record.allowed_cidrs,
                    workspace_id: record.workspace_id,
                    client_ip,
                })
            }
            Err(cowabunga_db::StorageError::NotFound) => Err(AuthError::Invalid),
            Err(_) => Err(AuthError::Storage),
        }
    }
}

/// Authentication failure variants.
#[derive(Debug, Clone, Copy)]
pub enum AuthError {
    Missing,
    Malformed,
    Invalid,
    Storage,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, message, kind) = match self {
            AuthError::Missing => (
                StatusCode::UNAUTHORIZED,
                "Missing Authorization header",
                "authentication_error",
            ),
            AuthError::Malformed => (
                StatusCode::UNAUTHORIZED,
                "Malformed Authorization header",
                "authentication_error",
            ),
            AuthError::Invalid => (
                StatusCode::UNAUTHORIZED,
                "Invalid API key",
                "authentication_error",
            ),
            AuthError::Storage => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Auth storage error",
                "server_error",
            ),
        };
        error_response(status, kind, message, None)
    }
}

/// Middleware that validates auth and injects `AuthUser` into extensions.
pub async fn auth_middleware(
    state: axum::extract::State<Arc<AppState>>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    match AuthUser::from_request_parts(&mut parts, &state.0).await {
        Ok(user) => {
            parts.extensions.insert(user);
        }
        Err(err) => return err.into_response(),
    };
    let request = Request::from_parts(parts, body);
    next.run(request).await
}

pub async fn me(Extension(auth): Extension<AuthUser>) -> Json<Value> {
    Json(json!({
        "userId": auth.user_id,
        "keyId": auth.api_key_id,
        "keyName": auth.api_key_name,
        "isAdmin": auth.is_admin,
        "scopes": auth.scopes,
        "allowedModels": auth.allowed_models,
        "allowedCidrs": auth.allowed_cidrs,
        "workspaceId": auth.workspace_id,
    }))
}
