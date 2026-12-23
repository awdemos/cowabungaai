//! UI proxies for observability and trace admin endpoints.

use std::sync::Arc;

use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
    response::Response,
};

use crate::server::AppCfg;

pub async fn admin_observability_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let _ = (cfg, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}

pub async fn admin_trace_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(trace_id): Path<String>,
    req: Request,
) -> Response {
    let _ = (cfg, trace_id, req);
    crate::server::json_response(
        StatusCode::NOT_IMPLEMENTED,
        serde_json::json!({"error": "stub"}),
    )
}
