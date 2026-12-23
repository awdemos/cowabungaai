//! Passkey (WebAuthn) login and registration handlers plus security UI asset.

use std::sync::Arc;

use axum::{
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};

use crate::server::AppCfg;

pub fn decorate_login_html(_cfg: &AppCfg, html: String, _headers: &HeaderMap) -> String {
    html
}

pub async fn security_ui_js() -> Response {
    crate::server::serve_static_js("// security ui stub\n")
}

pub async fn auth_start(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let _ = (cfg, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn auth_finish(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let _ = (cfg, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn register_start(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let _ = (cfg, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn register_finish(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let _ = (cfg, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn list_passkeys(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let _ = (cfg, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn delete_passkey(
    State(cfg): State<Arc<AppCfg>>,
    Path(cred_id): Path<String>,
    req: Request,
) -> Response {
    let _ = (cfg, cred_id, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}
