//! UI proxies for workspace and team management.

use std::sync::Arc;

use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
    response::Response,
};

use crate::server::AppCfg;

pub async fn workspaces_list_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let _ = (cfg, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn workspaces_create_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let _ = (cfg, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn workspace_get_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let _ = (cfg, id, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn workspace_delete_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let _ = (cfg, id, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn workspace_add_member_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let _ = (cfg, id, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn workspace_remove_member_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(params): Path<(String, String)>,
    req: Request,
) -> Response {
    let _ = (cfg, params, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}
