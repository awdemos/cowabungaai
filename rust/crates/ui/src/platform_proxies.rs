//! UI proxies for observability and trace admin endpoints.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
    response::Response,
};

use crate::server::AppCfg;

pub async fn admin_observability_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match crate::server::require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let hours = req.uri().query().and_then(|q| {
        q.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            if k != "hours" {
                return None;
            }
            v.parse::<u64>().ok().filter(|h| (1..=720).contains(h))
        })
    });
    let path = match hours {
        Some(h) => format!("/api/v1/admin/observability?hours={h}"),
        None => "/api/v1/admin/observability".to_string(),
    };
    crate::server::upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        &path,
        Some(&caller.key),
        None,
        Duration::from_secs(20),
    )
    .await
}

pub async fn admin_trace_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(trace_id): Path<String>,
    req: Request,
) -> Response {
    let caller = match crate::server::require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if trace_id.len() != 32 || !trace_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return crate::server::json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "invalid trace_id"}),
        );
    }
    let path = format!("/api/v1/admin/traces/{}", trace_id.to_ascii_lowercase());
    crate::server::upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        &path,
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}
