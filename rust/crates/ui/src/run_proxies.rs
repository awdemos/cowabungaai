//! UI proxies for server-side resumable and background runs.

use std::sync::Arc;

use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
    response::Response,
};

use crate::server::AppCfg;

pub async fn list_runs_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let _ = (cfg, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn get_run_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(run_id): Path<String>,
    req: Request,
) -> Response {
    let _ = (cfg, run_id, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn stream_run_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(run_id): Path<String>,
    req: Request,
) -> Response {
    let _ = (cfg, run_id, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn cancel_run_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(run_id): Path<String>,
    req: Request,
) -> Response {
    let _ = (cfg, run_id, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}
