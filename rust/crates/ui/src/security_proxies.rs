//! UI proxies for workspace and team management.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
    response::Response,
};

use crate::server::{
    AppCfg, error_response, json_response, read_json_object_body, require_caller,
    upstream_json_proxy,
};

const PROXY_TIMEOUT_SECS: u64 = 15;

fn valid_ws_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_user_id(u: &str) -> bool {
    (1..=120).contains(&u.len())
        && u.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

pub async fn workspaces_list_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let path = match req.uri().query().filter(|q| !q.is_empty()) {
        Some(q) => format!("/api/v1/workspaces?{q}"),
        None => "/api/v1/workspaces".to_string(),
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        &path,
        Some(&caller.key),
        None,
        Duration::from_secs(PROXY_TIMEOUT_SECS),
    )
    .await
}

pub async fn workspaces_create_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/workspaces",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(PROXY_TIMEOUT_SECS),
    )
    .await
}

pub async fn workspace_get_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    if !valid_ws_id(&id) {
        return json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "Invalid workspace id"}),
        );
    }
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        &format!("/api/v1/workspaces/{id}"),
        Some(&caller.key),
        None,
        Duration::from_secs(PROXY_TIMEOUT_SECS),
    )
    .await
}

pub async fn workspace_delete_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    if !valid_ws_id(&id) {
        return json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "Invalid workspace id"}),
        );
    }
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/api/v1/workspaces/{id}"),
        Some(&caller.key),
        None,
        Duration::from_secs(PROXY_TIMEOUT_SECS),
    )
    .await
}

pub async fn workspace_add_member_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    if !valid_ws_id(&id) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Invalid workspace id",
            "invalid_id",
        );
    }
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        &format!("/api/v1/workspaces/{id}/members"),
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(PROXY_TIMEOUT_SECS),
    )
    .await
}

pub async fn workspace_remove_member_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(params): Path<(String, String)>,
    req: Request,
) -> Response {
    let (id, user_id) = params;
    if !valid_ws_id(&id) || !valid_user_id(&user_id) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Invalid workspace or member id",
            "invalid_id",
        );
    }
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/api/v1/workspaces/{id}/members/{user_id}"),
        Some(&caller.key),
        None,
        Duration::from_secs(PROXY_TIMEOUT_SECS),
    )
    .await
}
