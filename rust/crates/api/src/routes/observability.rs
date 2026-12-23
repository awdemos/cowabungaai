//! Observability, tracing, and cost accounting admin endpoints.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::auth::AuthUser;
use crate::error::error_response;
use crate::otel::{RequestTelemetry, now_unix_ms};
use crate::state::AppState;

fn forbid_non_admin(auth: &AuthUser) -> Option<Response> {
    if !auth.is_admin {
        return Some(error_response(
            StatusCode::FORBIDDEN,
            "permission_error",
            "Admin role required",
            Some(json!("admin_required")),
        ));
    }
    None
}

fn parse_hours(uri_query: Option<&str>) -> u64 {
    let mut hours = 24u64;
    if let Some(q) = uri_query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "hours" {
                    if let Ok(n) = v.parse::<u64>() {
                        hours = n;
                    }
                }
            }
        }
    }
    hours.clamp(1, 720)
}

fn round_to(v: f64, decimals: i32) -> f64 {
    let scale = 10_f64.powi(decimals);
    (v * scale).round() / scale
}

fn mean_of(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        None
    } else {
        let sum: f64 = values.iter().sum();
        Some(round_to(sum / values.len() as f64, 3))
    }
}

fn metric_from_row(r: cowabunga_db::storage::ApiRequestMetricRow) -> RequestTelemetry {
    RequestTelemetry {
        trace_id: r.trace_id,
        span_id: r.span_id,
        parent_span_id: None,
        user_id: r.user_id,
        key_id: r.key_id,
        model: r.model,
        backend: r.backend,
        stream: r.stream,
        status_code: r.status_code,
        ttft_ms: r.ttft_ms,
        total_ms: r.total_ms,
        prompt_tokens: r.prompt_tokens,
        completion_tokens: r.completion_tokens,
        tokens_per_sec: r.tokens_per_sec,
        cost_usd: r.cost_usd,
        queue_ms: r.queue_ms,
        route_reason: r.route_reason,
        created_at: r.created_at,
    }
}

fn aggregate_metrics(items: &[RequestTelemetry]) -> Value {
    let n = items.len();
    let errors = items.iter().filter(|m| m.status_code >= 400).count();
    let prompt_tokens: i64 = items.iter().map(|m| m.prompt_tokens).sum();
    let completion_tokens: i64 = items.iter().map(|m| m.completion_tokens).sum();
    let cost: f64 = items.iter().map(|m| m.cost_usd).sum();
    let error_rate = if n == 0 {
        0.0
    } else {
        round_to(errors as f64 / n as f64, 4)
    };

    let mut ttfts: Vec<f64> = items.iter().filter_map(|m| m.ttft_ms).collect();
    ttfts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // Nearest-rank on 0-indexed positions: p50 rounds (n-1)*q, p95 floors (n-1)*q.
    let p50 = if ttfts.is_empty() {
        Value::Null
    } else {
        let idx = (0.50 * (ttfts.len() - 1) as f64).round() as usize;
        json!(round_to(ttfts[idx], 3))
    };
    let p95 = if ttfts.is_empty() {
        Value::Null
    } else {
        let idx = (0.95 * (ttfts.len() - 1) as f64).floor() as usize;
        json!(round_to(ttfts[idx], 3))
    };

    let ttft_vals: Vec<f64> = ttfts;
    let total_vals: Vec<f64> = items.iter().map(|m| m.total_ms).collect();
    let tps_vals: Vec<f64> = items.iter().filter_map(|m| m.tokens_per_sec).collect();

    json!({
        "requests": n,
        "errors": errors,
        "errorRate": error_rate,
        "totalPromptTokens": prompt_tokens,
        "totalCompletionTokens": completion_tokens,
        "totalTokens": prompt_tokens + completion_tokens,
        "totalCostUsd": round_to(cost, 6),
        "avgTtftMs": mean_of(&ttft_vals).map_or(Value::Null, |v| json!(v)),
        "p50TtftMs": p50,
        "p95TtftMs": p95,
        "avgTotalMs": mean_of(&total_vals).map_or(Value::Null, |v| json!(v)),
        "avgTokensPerSec": mean_of(&tps_vals).map_or(Value::Null, |v| json!(v)),
    })
}

struct GroupAgg {
    requests: usize,
    errors: usize,
    prompt_tokens: i64,
    completion_tokens: i64,
    cost: f64,
    ttfts: Vec<f64>,
    totals: Vec<f64>,
    tps: Vec<f64>,
}

impl GroupAgg {
    fn add(&mut self, m: &RequestTelemetry) {
        self.requests += 1;
        if m.status_code >= 400 {
            self.errors += 1;
        }
        self.prompt_tokens += m.prompt_tokens;
        self.completion_tokens += m.completion_tokens;
        self.cost += m.cost_usd;
        if let Some(t) = m.ttft_ms {
            self.ttfts.push(t);
        }
        self.totals.push(m.total_ms);
        if let Some(t) = m.tokens_per_sec {
            self.tps.push(t);
        }
    }

    fn new() -> Self {
        Self {
            requests: 0,
            errors: 0,
            prompt_tokens: 0,
            completion_tokens: 0,
            cost: 0.0,
            ttfts: Vec::new(),
            totals: Vec::new(),
            tps: Vec::new(),
        }
    }
}

pub async fn get_observability(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    req: axum::extract::Request,
) -> Response {
    if let Some(resp) = forbid_non_admin(&auth) {
        return resp;
    }

    let hours = parse_hours(req.uri().query());
    let now_ms = now_unix_ms();
    let since_ms = now_ms - (hours as i64) * 3_600_000;

    let db_items: Vec<RequestTelemetry> = match state
        .storage
        .list_api_request_metrics(since_ms, 10_000)
        .await
    {
        Ok(rows) => rows.into_iter().map(metric_from_row).collect(),
        Err(err) => {
            tracing::warn!(error = %err, "failed to list api request metrics from storage");
            Vec::new()
        }
    };

    let mut merged: HashMap<(String, String), RequestTelemetry> = HashMap::new();
    for item in db_items {
        merged.insert((item.trace_id.clone(), item.span_id.clone()), item);
    }
    for item in state.pack3.telemetry.recent_metrics_since(since_ms) {
        merged.insert((item.trace_id.clone(), item.span_id.clone()), item);
    }

    let mut all: Vec<RequestTelemetry> = merged
        .into_values()
        .filter(|m| m.created_at >= since_ms)
        .collect();
    all.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.span_id.cmp(&a.span_id))
    });

    let summary = aggregate_metrics(&all);

    let mut model_groups: HashMap<String, GroupAgg> = HashMap::new();
    let mut key_groups: HashMap<String, GroupAgg> = HashMap::new();
    for m in &all {
        model_groups
            .entry(m.model.clone())
            .or_insert_with(GroupAgg::new)
            .add(m);
        key_groups
            .entry(m.key_id.clone())
            .or_insert_with(GroupAgg::new)
            .add(m);
    }

    let mut by_model: Vec<(String, GroupAgg)> = model_groups.into_iter().collect();
    by_model.sort_by(|a, b| b.1.requests.cmp(&a.1.requests).then_with(|| a.0.cmp(&b.0)));
    let by_model_json: Vec<Value> = by_model
        .into_iter()
        .map(|(model, g)| {
            json!({
                "model": model,
                "requests": g.requests,
                "errors": g.errors,
                "promptTokens": g.prompt_tokens,
                "completionTokens": g.completion_tokens,
                "totalTokens": g.prompt_tokens + g.completion_tokens,
                "costUsd": round_to(g.cost, 6),
                "avgTtftMs": mean_of(&g.ttfts).map_or(Value::Null, |v| json!(v)),
                "avgTotalMs": mean_of(&g.totals).map_or(Value::Null, |v| json!(v)),
                "avgTokensPerSec": mean_of(&g.tps).map_or(Value::Null, |v| json!(v)),
            })
        })
        .collect();

    let mut by_key: Vec<(String, GroupAgg)> = key_groups.into_iter().collect();
    by_key.sort_by(|a, b| {
        b.1.cost
            .partial_cmp(&a.1.cost)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.requests.cmp(&a.1.requests))
            .then_with(|| a.0.cmp(&b.0))
    });
    let by_key_json: Vec<Value> = by_key
        .into_iter()
        .take(50)
        .map(|(key_id, g)| {
            json!({
                "keyId": key_id,
                "requests": g.requests,
                "errors": g.errors,
                "totalTokens": g.prompt_tokens + g.completion_tokens,
                "costUsd": round_to(g.cost, 6),
            })
        })
        .collect();

    let recent_requests: Vec<Value> = all
        .iter()
        .take(50)
        .map(|m| {
            json!({
                "traceId": m.trace_id,
                "spanId": m.span_id,
                "model": m.model,
                "keyId": m.key_id,
                "statusCode": m.status_code,
                "stream": m.stream,
                "ttftMs": m.ttft_ms,
                "totalMs": m.total_ms,
                "promptTokens": m.prompt_tokens,
                "completionTokens": m.completion_tokens,
                "costUsd": m.cost_usd,
                "routeReason": m.route_reason,
                "createdAt": m.created_at,
            })
        })
        .collect();

    let body = json!({
        "hours": hours,
        "sinceMs": since_ms,
        "summary": summary,
        "byModel": by_model_json,
        "byKey": by_key_json,
        "recentRequests": recent_requests,
        "routing": state.pack3.router_state.snapshot_json(),
        "activeRuns": state.pack3.runs.active_count(),
        "otlpEnabled": state.pack3.telemetry.otlp_enabled(),
    });
    (StatusCode::OK, Json(body)).into_response()
}

pub async fn get_trace(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(trace_id): Path<String>,
) -> Response {
    if let Some(resp) = forbid_non_admin(&auth) {
        return resp;
    }
    let trimmed = trace_id.trim();
    if trimmed.len() != 32 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "trace_id must be 32 hex characters",
            None,
        );
    }
    let normalized = trimmed.to_ascii_lowercase();
    let spans = state.pack3.telemetry.spans_for_trace(&normalized);
    (
        StatusCode::OK,
        Json(json!({
            "traceId": normalized,
            "spans": spans,
        })),
    )
        .into_response()
}
