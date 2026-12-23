//! UI proxies for server-side resumable and background runs.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};

use crate::server::{AppCfg, error_response, json_response, require_caller, upstream_json_proxy};

fn valid_run_id(run_id: &str) -> bool {
    (6..=80).contains(&run_id.len())
        && run_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_query(q: &str) -> bool {
    q.len() <= 2048 && !q.chars().any(|c| c.is_control() || c == '#' || c == ' ')
}

fn invalid_id_response() -> Response {
    error_response(StatusCode::BAD_REQUEST, "Invalid run id", "invalid_id")
}

pub async fn list_runs_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let mut path = String::from("/api/v1/runs");
    if let Some(q) = req
        .uri()
        .query()
        .filter(|q| !q.is_empty() && valid_query(q))
    {
        path.push('?');
        path.push_str(q);
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        &path,
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

pub async fn get_run_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(run_id): Path<String>,
    req: Request,
) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_run_id(&run_id) {
        return invalid_id_response();
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        &format!("/api/v1/runs/{run_id}"),
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

pub async fn stream_run_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(run_id): Path<String>,
    req: Request,
) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_run_id(&run_id) {
        return invalid_id_response();
    }

    let last_event_id = req
        .headers()
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_string);

    let mut url = format!(
        "{}/api/v1/runs/{}/stream",
        cfg.api_base.trim_end_matches('/'),
        run_id
    );
    if let Some(q) = req
        .uri()
        .query()
        .filter(|q| !q.is_empty() && valid_query(q))
    {
        url.push('?');
        url.push_str(q);
    }

    let mut req_b = cfg
        .client
        .get(&url)
        .bearer_auth(&caller.key)
        .header(header::ACCEPT, "text/event-stream");
    if let Some(leid) = &last_event_id {
        if let Ok(hv) = HeaderValue::from_str(leid) {
            req_b = req_b.header("last-event-id", hv);
        }
    }

    let resp = match tokio::time::timeout(Duration::from_secs(10), req_b.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "run stream proxy upstream transport error");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Run stream unavailable",
                "upstream_unreachable",
            );
        }
        Err(_) => {
            return error_response(
                StatusCode::GATEWAY_TIMEOUT,
                "Run stream timed out before starting",
                "upstream_timeout",
            );
        }
    };

    let status = resp.status();
    let run_id_header = resp
        .headers()
        .get("x-run-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if !status.is_success() {
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/json")
            .to_string();
        let ct = if ct.starts_with("application/json") {
            ct
        } else {
            "application/json".to_string()
        };
        let raw = match tokio::time::timeout(Duration::from_secs(5), resp.bytes()).await {
            Ok(Ok(bytes)) => bytes,
            _ => axum::body::Bytes::new(),
        };
        let slice = &raw[..raw.len().min(16 * 1024)];
        return Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, ct)
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(slice.to_vec()))
            .unwrap_or_else(|_| {
                json_response(
                    StatusCode::BAD_GATEWAY,
                    serde_json::json!({"error": {"message": "Run stream unavailable"}}),
                )
            });
    }

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no");
    if let Some(rid) = run_id_header {
        if let Ok(hv) = HeaderValue::from_str(&rid) {
            builder = builder.header("x-run-id", hv);
        }
    }
    builder
        .body(Body::from_stream(resp.bytes_stream()))
        .unwrap_or_else(|_| {
            error_response(
                StatusCode::BAD_GATEWAY,
                "Run stream unavailable",
                "upstream_unreachable",
            )
        })
}

pub async fn cancel_run_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(run_id): Path<String>,
    req: Request,
) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_run_id(&run_id) {
        return invalid_id_response();
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        &format!("/api/v1/runs/{run_id}/cancel"),
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}
