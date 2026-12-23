//! Resumable and background run endpoints.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::{
    Extension,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::auth::AuthUser;
use crate::error::{error_response, not_found_error};
use crate::run_manager::{is_valid_run_id, stored_run_fallback_sse, stream_run_handle_sse};
use crate::state::AppState;

fn run_summary_json(row: &cowabunga_db::storage::ApiRunRow) -> Value {
    let preview = row
        .response_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .map(|v| crate::schema_guard::extract_assistant_text(&v))
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect::<String>();
    json!({
        "runId": row.run_id,
        "userId": row.user_id,
        "threadId": row.thread_id,
        "model": row.model,
        "status": row.status,
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
        "completedAt": row.completed_at,
        "lastSeq": row.last_seq,
        "hasResponse": row.response_json.is_some(),
        "preview": preview,
    })
}

fn detail_from_row(row: &cowabunga_db::storage::ApiRunRow) -> Value {
    let response = row
        .response_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let mut detail = json!({
        "runId": row.run_id,
        "userId": row.user_id,
        "threadId": row.thread_id,
        "model": row.model,
        "status": row.status,
        "response": response,
        "error": row.error,
        "lastSeq": row.last_seq,
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
        "completedAt": row.completed_at,
    });
    if let Some(obj) = detail.as_object_mut() {
        obj.insert("run".to_string(), Value::Object(obj.clone()));
    }
    detail
}

fn detail_from_handle(h: &crate::run_manager::RunHandle) -> Value {
    let status = h.status_str();
    let response = h.snapshot_response();
    let mut detail = json!({
        "runId": h.run_id,
        "userId": h.user_id,
        "threadId": h.thread_id,
        "model": h.model,
        "status": status,
        "response": response,
        "error": h.error_text(),
        "lastSeq": h.last_seq.load(Ordering::SeqCst),
        "createdAt": h.created_ms,
        "updatedAt": crate::otel::now_unix_ms(),
        "completedAt": if h.is_finished() { Some(h.completed_at.load(Ordering::SeqCst)) } else { None },
    });
    if let Some(obj) = detail.as_object_mut() {
        obj.insert("run".to_string(), Value::Object(obj.clone()));
    }
    detail
}

fn parse_after_param(req: &axum::extract::Request) -> u64 {
    if let Some(q) = req.uri().query() {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "after" {
                    if let Ok(n) = v.trim().parse::<u64>() {
                        return n;
                    }
                }
            }
        }
    }
    req.headers()
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

pub async fn list_runs(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state.storage.list_api_runs(&auth.user_id, 50).await {
        Ok(rows) => {
            let data: Vec<Value> = rows.iter().map(run_summary_json).collect();
            (
                StatusCode::OK,
                axum::Json(json!({"object": "list", "data": data})),
            )
                .into_response()
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to list api runs");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to list runs",
                None,
            )
        }
    }
}

pub async fn get_run(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(run_id): Path<String>,
) -> Response {
    if !is_valid_run_id(&run_id) {
        return not_found_error("Run was not found");
    }
    if let Some(h) = state.pack3.runs.get_handle(&run_id, &auth.user_id) {
        return (StatusCode::OK, axum::Json(detail_from_handle(&h))).into_response();
    }
    match state.storage.get_api_run(&run_id, &auth.user_id).await {
        Ok(Some(row)) => (StatusCode::OK, axum::Json(detail_from_row(&row))).into_response(),
        Ok(None) => not_found_error("Run was not found"),
        Err(err) => {
            tracing::warn!(error = %err, "failed to fetch api run");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to fetch run",
                None,
            )
        }
    }
}

pub async fn stream_run(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(run_id): Path<String>,
    req: axum::extract::Request,
) -> Response {
    if !is_valid_run_id(&run_id) {
        return not_found_error("Run was not found");
    }
    let after = parse_after_param(&req);
    if let Some(h) = state.pack3.runs.get_handle(&run_id, &auth.user_id) {
        return stream_run_handle_sse(h, after);
    }
    match state.storage.get_api_run(&run_id, &auth.user_id).await {
        Ok(Some(row)) => {
            let response = row
                .response_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            stored_run_fallback_sse(&row, response, after)
        }
        Ok(None) => not_found_error("Run was not found"),
        Err(err) => {
            tracing::warn!(error = %err, "failed to stream api run");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to open run stream",
                None,
            )
        }
    }
}

pub async fn cancel_run(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(run_id): Path<String>,
) -> Response {
    if !is_valid_run_id(&run_id) {
        return not_found_error("Run was not found");
    }
    if let Some(h) = state.pack3.runs.get_handle(&run_id, &auth.user_id) {
        if h.is_finished() {
            let status = h.status_str();
            return (
                StatusCode::OK,
                axum::Json(json!({"runId": run_id, "status": status, "cancelled": false})),
            )
                .into_response();
        }
        h.cancel();
        for _ in 0..40 {
            if h.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let status = h.status_str();
        return (
            StatusCode::OK,
            axum::Json(json!({"runId": run_id, "status": status, "cancelled": true})),
        )
            .into_response();
    }

    match state.storage.get_api_run(&run_id, &auth.user_id).await {
        Ok(Some(row)) => {
            if row.status != "running" {
                return (
                    StatusCode::OK,
                    axum::Json(json!({"runId": run_id, "status": row.status, "cancelled": false})),
                )
                    .into_response();
            }
            let now_ms = crate::otel::now_unix_ms();
            let mut updated = row.clone();
            updated.status = "cancelled".to_string();
            updated.updated_at = now_ms;
            updated.completed_at = Some(now_ms);
            let _ = state.storage.upsert_api_run(updated).await;
            (
                StatusCode::OK,
                axum::Json(json!({"runId": run_id, "status": "cancelled", "cancelled": true})),
            )
                .into_response()
        }
        Ok(None) => not_found_error("Run was not found"),
        Err(err) => {
            tracing::warn!(error = %err, "failed to cancel api run");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to cancel run",
                None,
            )
        }
    }
}
