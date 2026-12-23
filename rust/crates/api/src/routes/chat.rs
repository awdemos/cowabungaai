//! OpenAI-compatible chat completion endpoint.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive};
use axum::{
    Json,
    extract::{Extension, State},
    response::{IntoResponse, Response, Sse},
};
use futures::StreamExt;
use serde_json::{Value, json};

use crate::auth::AuthUser;
use crate::backend::{Backend, OpenAiChunkStream};
use crate::error::{ApiError, error_envelope, error_response};
use crate::otel::{
    CURRENT_TRACEPARENT, RequestTelemetry, TraceContext, estimate_cost_usd, new_span_id,
    now_unix_ms,
};
use crate::routing::{InFlightGuard, QueuePermitGuard, prompt_prefix_hashes};
use crate::run_manager::{RunHandle, is_valid_run_id, run_row_from_handle, stream_run_handle_sse};
use crate::schema_guard::{
    extract_assistant_text, schema_for_response_format, strict_schema_request_enabled,
    strip_json_fences, validate_schema_definition, validate_value_against_schema,
};
use crate::state::AppState;
use crate::types::chat::{ChatCompletionRequest, ChatMessage};

struct CandidateTarget {
    cb_key: String,
    backend_label: String,
    backend: Arc<dyn Backend>,
    base_reason: String,
    base_url: Option<String>,
}

struct StreamOpenOk {
    stream: OpenAiChunkStream,
    model_used: String,
    backend_label: String,
    route_reason: String,
    queue_ms: f64,
    queue_guard: QueuePermitGuard,
    in_flight_guard: InFlightGuard,
    ttft_ms: Option<f64>,
    req_start: Instant,
}

enum StreamOpenErr {
    Api(ApiError),
    QueueTimeout,
}

enum UnaryRunErr {
    Api(ApiError),
    QueueTimeout,
}

fn is_retryable_api_error(e: &ApiError) -> bool {
    let s = e.status_and_body().0.as_u16();
    s == 429 || s >= 500 || s == 0
}

fn is_circuit_failure(e: &ApiError) -> bool {
    let code = e.status_and_body().1.error.code;
    if code.as_ref().and_then(Value::as_str) == Some("invalid_upstream_response") {
        return false;
    }
    is_retryable_api_error(e)
}

fn clean_error_status(e: &ApiError) -> u16 {
    e.status_and_body().0.as_u16()
}

fn traceparent_for(trace_ctx: &TraceContext) -> String {
    TraceContext {
        trace_id: trace_ctx.trace_id.clone(),
        span_id: trace_ctx.span_id.clone(),
        parent_span_id: trace_ctx.parent_span_id.clone(),
    }
    .to_traceparent()
}

fn queue_timeout_response() -> Response {
    let mut resp = error_response(
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limit_error",
        "Model concurrency queue timed out waiting for capacity",
        Some(json!("model_queue_timeout")),
    );
    resp.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
    resp
}

fn candidate_list(state: &AppState, model: &str) -> Vec<String> {
    let mut out = vec![model.to_string()];
    for f in state.pack3.router_state.fallbacks_for(model) {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

fn build_candidate_targets(
    state: &AppState,
    cand: &str,
    backend_kind: &str,
    messages: &[ChatMessage],
) -> (Vec<CandidateTarget>, Vec<String>, bool) {
    let rs = &state.pack3.router_state;
    let urls = rs.replica_urls_for(cand, &state.pack3.http_model_targets);
    if !state.model_backends.contains_key(cand) && urls.len() > 1 {
        let hashes = prompt_prefix_hashes(cand, messages);
        let upstream_model = rs.upstream_model_for(cand, &state.pack3.http_model_targets);
        let ordered = rs.order_replicas(cand, &urls, &hashes);
        let mut targets = Vec::new();
        for (url, reason) in ordered {
            let backend = rs.backend_for_replica(&url, &upstream_model);
            targets.push(CandidateTarget {
                cb_key: url.clone(),
                backend_label: url.clone(),
                backend,
                base_reason: reason,
                base_url: Some(url),
            });
        }
        return (targets, hashes, true);
    }

    let backend = state.backend_for_model(cand, backend_kind);
    let cb_key = cand.to_string();
    (
        vec![CandidateTarget {
            cb_key,
            backend_label: backend_kind.to_string(),
            backend,
            base_reason: "direct".to_string(),
            base_url: None,
        }],
        Vec::new(),
        false,
    )
}

fn route_reason_for(is_fallback: bool, from_model: &str, base_reason: &str) -> String {
    if is_fallback {
        format!("fallback:{from_model}")
    } else {
        base_reason.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_attempt_telemetry(
    state: &AppState,
    user_id: &str,
    key_id: &str,
    trace_ctx: &TraceContext,
    model_used: &str,
    backend_label: &str,
    stream: bool,
    status_code: i64,
    ttft_ms: Option<f64>,
    total_ms: f64,
    pt: i64,
    ct: i64,
    queue_ms: Option<f64>,
    route_reason: &str,
) {
    let secs = if stream {
        match ttft_ms {
            Some(t) => ((total_ms - t).max(1.0)) / 1000.0,
            None => total_ms.max(1.0) / 1000.0,
        }
    } else {
        total_ms.max(1.0) / 1000.0
    };
    let tokens_per_sec = if ct > 0 && secs > 0.0 {
        Some((ct as f64) / secs)
    } else {
        None
    };
    let ev = RequestTelemetry {
        trace_id: trace_ctx.trace_id.clone(),
        span_id: new_span_id(),
        parent_span_id: Some(trace_ctx.span_id.clone()),
        user_id: user_id.to_string(),
        key_id: key_id.to_string(),
        model: model_used.chars().take(200).collect(),
        backend: backend_label.chars().take(200).collect(),
        stream,
        status_code,
        ttft_ms,
        total_ms: total_ms.max(0.0),
        prompt_tokens: pt.max(0),
        completion_tokens: ct.max(0),
        tokens_per_sec,
        cost_usd: estimate_cost_usd(model_used, pt.max(0), ct.max(0)),
        queue_ms,
        route_reason: route_reason.to_string(),
        created_at: now_unix_ms(),
    };
    state.pack3.telemetry.record(Arc::clone(&state.storage), ev);
}

#[allow(clippy::too_many_arguments)]
async fn execute_unary_attempt(
    state: &Arc<AppState>,
    auth: &AuthUser,
    body: ChatCompletionRequest,
    trace_ctx: &TraceContext,
    model_used: &str,
    backend_label: &str,
    route_reason: &str,
    queue_ms: f64,
    cb_key: &str,
    backend: Arc<dyn Backend>,
) -> Result<Value, ApiError> {
    let started = Instant::now();
    let est_pt = estimate_prompt_tokens(&body);
    let tp = traceparent_for(trace_ctx);
    let res = CURRENT_TRACEPARENT
        .scope(tp, backend.complete_openai(auth, body))
        .await;
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    let rs = &state.pack3.router_state;
    match res {
        Ok(val) => {
            let pt = val
                .get("usage")
                .and_then(|u| u.get("prompt_tokens"))
                .and_then(Value::as_i64)
                .unwrap_or(est_pt)
                .max(0);
            let ct = val
                .get("usage")
                .and_then(|u| u.get("completion_tokens"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0);
            if let Err(err) = state
                .storage
                .record_api_usage_tokens(&auth.api_key_id, &auth.user_id, pt, ct)
                .await
            {
                tracing::warn!(error = %err, "failed to record non-streaming API usage tokens");
            }
            rs.circuit_success(cb_key);
            emit_attempt_telemetry(
                state,
                &auth.user_id,
                &auth.api_key_id,
                trace_ctx,
                model_used,
                backend_label,
                false,
                200,
                None,
                total_ms,
                pt,
                ct,
                Some(queue_ms),
                route_reason,
            );
            Ok(val)
        }
        Err(e) => {
            let status = clean_error_status(&e);
            if is_circuit_failure(&e) {
                rs.circuit_failure(cb_key, true);
            } else {
                rs.circuit_success(cb_key);
            }
            state.pack3.push_error(model_used, status, &e.to_string());
            emit_attempt_telemetry(
                state,
                &auth.user_id,
                &auth.api_key_id,
                trace_ctx,
                model_used,
                backend_label,
                false,
                status as i64,
                None,
                total_ms,
                0,
                0,
                Some(queue_ms),
                route_reason,
            );
            Err(e)
        }
    }
}

async fn run_unary_routed(
    state: &Arc<AppState>,
    auth: &AuthUser,
    body: &ChatCompletionRequest,
    trace_ctx: &TraceContext,
) -> Result<Value, UnaryRunErr> {
    let rs = Arc::clone(&state.pack3.router_state);
    let candidates = candidate_list(state, &body.model);
    let mut last_error: Option<ApiError> = None;

    for (c_idx, cand) in candidates.iter().enumerate() {
        let backend_kind = state
            .model_registry
            .get(cand)
            .map(|m| m.backend.as_str())
            .unwrap_or("openai-compat")
            .to_string();
        if state.model_registry.get(cand).is_none() && !state.model_backends.contains_key(cand) {
            continue;
        }
        let mut cand_body = body.clone();
        cand_body.model = cand.clone();
        cand_body.stream = false;
        let is_fallback = c_idx > 0;
        let (targets, hashes, is_multi) =
            build_candidate_targets(state, cand, &backend_kind, &cand_body.messages);

        for (t_idx, target) in targets.iter().enumerate() {
            if !rs.circuit_acquire(&target.cb_key) {
                continue;
            }
            let queue_guard = match rs.acquire_queue(cand, None).await {
                Ok(g) => g,
                Err(_) => return Err(UnaryRunErr::QueueTimeout),
            };
            let queue_ms = queue_guard.queue_ms();
            let in_flight = InFlightGuard::new(&rs, cand, &target.cb_key);
            let route_reason = route_reason_for(is_fallback, &body.model, &target.base_reason);
            let res = execute_unary_attempt(
                state,
                auth,
                cand_body.clone(),
                trace_ctx,
                cand,
                &target.backend_label,
                &route_reason,
                queue_ms,
                &target.cb_key,
                Arc::clone(&target.backend),
            )
            .await;
            let has_next = (t_idx + 1) < targets.len() || (c_idx + 1) < candidates.len();
            match res {
                Ok(val) => {
                    if is_multi {
                        if let Some(url) = &target.base_url {
                            rs.record_prefix_hashes(cand, &hashes, url);
                        }
                    }
                    drop(queue_guard);
                    drop(in_flight);
                    return Ok(val);
                }
                Err(e) => {
                    drop(queue_guard);
                    drop(in_flight);
                    let retryable = is_retryable_api_error(&e);
                    if retryable && has_next {
                        last_error = Some(e);
                        continue;
                    }
                    return Err(UnaryRunErr::Api(e));
                }
            }
        }
    }

    Err(UnaryRunErr::Api(
        last_error.unwrap_or_else(ApiError::upstream_transport),
    ))
}

async fn open_stream_routed(
    state: &Arc<AppState>,
    auth: &AuthUser,
    body: &ChatCompletionRequest,
    trace_ctx: &TraceContext,
) -> Result<StreamOpenOk, StreamOpenErr> {
    let rs = Arc::clone(&state.pack3.router_state);
    let candidates = candidate_list(state, &body.model);
    let mut last_error: Option<ApiError> = None;
    let req_start = Instant::now();

    for (c_idx, cand) in candidates.iter().enumerate() {
        let backend_kind = state
            .model_registry
            .get(cand)
            .map(|m| m.backend.as_str())
            .unwrap_or("openai-compat")
            .to_string();
        if state.model_registry.get(cand).is_none() && !state.model_backends.contains_key(cand) {
            continue;
        }
        let mut cand_body = body.clone();
        cand_body.model = cand.clone();
        cand_body.stream = true;
        let is_fallback = c_idx > 0;
        let (targets, hashes, is_multi) =
            build_candidate_targets(state, cand, &backend_kind, &cand_body.messages);

        for (t_idx, target) in targets.iter().enumerate() {
            if !rs.circuit_acquire(&target.cb_key) {
                continue;
            }
            let queue_guard = match rs.acquire_queue(cand, None).await {
                Ok(g) => g,
                Err(_) => return Err(StreamOpenErr::QueueTimeout),
            };
            let queue_ms = queue_guard.queue_ms();
            let in_flight = InFlightGuard::new(&rs, cand, &target.cb_key);
            let route_reason = route_reason_for(is_fallback, &body.model, &target.base_reason);
            let tp = traceparent_for(trace_ctx);
            let attempt_start = Instant::now();
            let open_res = CURRENT_TRACEPARENT
                .scope(
                    tp,
                    target
                        .backend
                        .complete_stream_openai(auth, cand_body.clone()),
                )
                .await;
            let has_next = (t_idx + 1) < targets.len() || (c_idx + 1) < candidates.len();

            match open_res {
                Err(e) => {
                    let status = clean_error_status(&e);
                    let retryable = is_retryable_api_error(&e);
                    if retryable {
                        rs.circuit_failure(&target.cb_key, true);
                    } else {
                        rs.circuit_success(&target.cb_key);
                    }
                    state.pack3.push_error(cand, status, &e.to_string());
                    let total_ms = attempt_start.elapsed().as_secs_f64() * 1000.0;
                    emit_attempt_telemetry(
                        state,
                        &auth.user_id,
                        &auth.api_key_id,
                        trace_ctx,
                        cand,
                        &target.backend_label,
                        true,
                        status as i64,
                        None,
                        total_ms,
                        0,
                        0,
                        Some(queue_ms),
                        &route_reason,
                    );
                    drop(queue_guard);
                    drop(in_flight);
                    last_error = Some(e);
                    if has_next {
                        continue;
                    }
                    return Err(StreamOpenErr::Api(
                        last_error
                            .take()
                            .unwrap_or_else(ApiError::upstream_transport),
                    ));
                }
                Ok(mut stream) => {
                    let first = stream.next().await;
                    match first {
                        Some(Ok(Some(val))) => {
                            rs.circuit_success(&target.cb_key);
                            if is_multi {
                                if let Some(url) = &target.base_url {
                                    rs.record_prefix_hashes(cand, &hashes, url);
                                }
                            }
                            let ttft_ms = req_start.elapsed().as_secs_f64() * 1000.0;
                            let prepended = futures::stream::once(async move { Ok(Some(val)) })
                                .chain(stream)
                                .boxed();
                            return Ok(StreamOpenOk {
                                stream: prepended,
                                model_used: cand.clone(),
                                backend_label: target.backend_label.clone(),
                                route_reason,
                                queue_ms,
                                queue_guard,
                                in_flight_guard: in_flight,
                                ttft_ms: Some(ttft_ms),
                                req_start,
                            });
                        }
                        Some(Ok(None)) => {
                            rs.circuit_success(&target.cb_key);
                            let prepended = futures::stream::once(async { Ok(None) })
                                .chain(stream)
                                .boxed();
                            return Ok(StreamOpenOk {
                                stream: prepended,
                                model_used: cand.clone(),
                                backend_label: target.backend_label.clone(),
                                route_reason,
                                queue_ms,
                                queue_guard,
                                in_flight_guard: in_flight,
                                ttft_ms: Some(req_start.elapsed().as_secs_f64() * 1000.0),
                                req_start,
                            });
                        }
                        None => {
                            rs.circuit_success(&target.cb_key);
                            return Ok(StreamOpenOk {
                                stream,
                                model_used: cand.clone(),
                                backend_label: target.backend_label.clone(),
                                route_reason,
                                queue_ms,
                                queue_guard,
                                in_flight_guard: in_flight,
                                ttft_ms: None,
                                req_start,
                            });
                        }
                        Some(Err(e)) => {
                            let status = clean_error_status(&e);
                            let retryable = is_retryable_api_error(&e);
                            if retryable && has_next {
                                if is_circuit_failure(&e) {
                                    rs.circuit_failure(&target.cb_key, true);
                                } else {
                                    rs.circuit_success(&target.cb_key);
                                }
                                let total_ms = attempt_start.elapsed().as_secs_f64() * 1000.0;
                                emit_attempt_telemetry(
                                    state,
                                    &auth.user_id,
                                    &auth.api_key_id,
                                    trace_ctx,
                                    cand,
                                    &target.backend_label,
                                    true,
                                    status as i64,
                                    None,
                                    total_ms,
                                    0,
                                    0,
                                    Some(queue_ms),
                                    &route_reason,
                                );
                                drop(queue_guard);
                                drop(in_flight);
                                last_error = Some(e);
                                continue;
                            }
                            rs.circuit_success(&target.cb_key);
                            let prepended = futures::stream::once(async move { Err(e) })
                                .chain(stream)
                                .boxed();
                            return Ok(StreamOpenOk {
                                stream: prepended,
                                model_used: cand.clone(),
                                backend_label: target.backend_label.clone(),
                                route_reason,
                                queue_ms,
                                queue_guard,
                                in_flight_guard: in_flight,
                                ttft_ms: None,
                                req_start,
                            });
                        }
                    }
                }
            }
        }
    }

    Err(StreamOpenErr::Api(
        last_error.unwrap_or_else(ApiError::upstream_transport),
    ))
}

struct StreamAccountingMeta {
    model: String,
    backend_label: String,
    route_reason: String,
    queue_ms: f64,
    trace_ctx: TraceContext,
    queue_guard: QueuePermitGuard,
    in_flight_guard: InFlightGuard,
    ttft_ms: Option<f64>,
    req_start: Instant,
}

fn wrap_stream_with_accounting(
    mut stream: OpenAiChunkStream,
    state: Arc<AppState>,
    key_id: String,
    user_id: String,
    est_prompt_tokens: i64,
    meta: StreamAccountingMeta,
) -> OpenAiChunkStream {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Option<Value>, ApiError>>(32);
    tokio::spawn(async move {
        let _q_guard = &meta.queue_guard;
        let _in_flight = &meta.in_flight_guard;
        let mut completion_chars: usize = 0usize;
        let mut last_usage: Option<Value> = None;
        let mut client_aborted = false;
        let mut stream_err_status: Option<u16> = None;
        loop {
            let item = tokio::select! {
                biased;
                _ = tx.closed() => {
                    client_aborted = true;
                    break;
                }
                next = stream.next() => next,
            };
            let Some(item) = item else {
                break;
            };
            let stop_after = !matches!(item, Ok(Some(_)));
            if let Ok(Some(v)) = &item {
                if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                    last_usage = Some(u.clone());
                }
                if let Some(choices) = v.get("choices").and_then(Value::as_array) {
                    for choice in choices {
                        if let Some(s) = choice
                            .get("delta")
                            .and_then(|d| d.get("content"))
                            .and_then(Value::as_str)
                        {
                            completion_chars = completion_chars.saturating_add(s.chars().count());
                        }
                        if let Some(s) = choice
                            .get("delta")
                            .and_then(|d| d.get("reasoning_content"))
                            .and_then(Value::as_str)
                        {
                            completion_chars = completion_chars.saturating_add(s.chars().count());
                        }
                    }
                }
            } else if let Err(ref e) = item {
                stream_err_status = Some(clean_error_status(e));
            }
            if tx.send(item).await.is_err() {
                client_aborted = true;
                break;
            }
            if stop_after {
                break;
            }
        }
        drop(stream);

        let ct_est = if completion_chars == 0 {
            0
        } else {
            ((completion_chars + 3) / 4).max(1) as i64
        };
        let (pt, ct) = match &last_usage {
            Some(u) => (
                u.get("prompt_tokens")
                    .and_then(Value::as_i64)
                    .unwrap_or(est_prompt_tokens)
                    .max(0),
                u.get("completion_tokens")
                    .and_then(Value::as_i64)
                    .unwrap_or(ct_est)
                    .max(0),
            ),
            None => (est_prompt_tokens, ct_est),
        };
        if let Err(err) = state
            .storage
            .record_api_usage_tokens(&key_id, &user_id, pt, ct)
            .await
        {
            tracing::warn!(error = %err, "failed to record streaming API usage tokens");
        }
        let status_code = if client_aborted {
            499
        } else if let Some(s) = stream_err_status {
            s as i64
        } else {
            200
        };
        let total_ms = meta.req_start.elapsed().as_secs_f64() * 1000.0;
        let ttft_ms = meta.ttft_ms.filter(|t| *t >= 0.0);
        emit_attempt_telemetry(
            &state,
            &user_id,
            &key_id,
            &meta.trace_ctx,
            &meta.model,
            &meta.backend_label,
            true,
            status_code,
            ttft_ms,
            total_ms,
            pt,
            ct,
            Some(meta.queue_ms),
            &meta.route_reason,
        );
    });

    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
    .boxed()
}

struct RunStreamSummary {
    model_used: String,
    backend_label: String,
    route_reason: String,
    queue_ms: f64,
    ttft_ms: Option<f64>,
    total_ms: f64,
}

pub(crate) async fn execute_run_producer(
    state: Arc<AppState>,
    auth: AuthUser,
    mut body: ChatCompletionRequest,
    trace_ctx: TraceContext,
    handle: Arc<RunHandle>,
) {
    body.stream = true;
    let started = Instant::now();
    let est_pt = estimate_prompt_tokens(&body);
    let default_summary = || RunStreamSummary {
        model_used: body.model.clone(),
        backend_label: body.model.clone(),
        route_reason: "run".to_string(),
        queue_ms: 0.0,
        ttft_ms: None,
        total_ms: started.elapsed().as_secs_f64() * 1000.0,
    };

    if handle.cancelled.load(Ordering::SeqCst) {
        finalize_run_task(
            &state,
            &auth,
            &handle,
            "cancelled",
            None,
            None,
            est_pt,
            false,
            default_summary(),
            &trace_ctx,
        )
        .await;
        return;
    }

    let opened = open_stream_routed(&state, &auth, &body, &trace_ctx).await;
    let open_ok = match opened {
        Ok(ok) => ok,
        Err(err) => {
            let msg = match err {
                StreamOpenErr::Api(e) => {
                    let status_code = clean_error_status(&e) as i64;
                    emit_attempt_telemetry(
                        &state,
                        &auth.user_id,
                        &auth.api_key_id,
                        &trace_ctx,
                        &body.model,
                        &body.model,
                        true,
                        status_code,
                        None,
                        started.elapsed().as_secs_f64() * 1000.0,
                        0,
                        0,
                        None,
                        "run_open_failed",
                    );
                    e.status_and_body().1.error.message
                }
                StreamOpenErr::QueueTimeout => {
                    emit_attempt_telemetry(
                        &state,
                        &auth.user_id,
                        &auth.api_key_id,
                        &trace_ctx,
                        &body.model,
                        "queue",
                        true,
                        429,
                        None,
                        started.elapsed().as_secs_f64() * 1000.0,
                        0,
                        0,
                        None,
                        "queue_timeout",
                    );
                    "Model concurrency queue timed out waiting for capacity".to_string()
                }
            };
            finalize_run_task(
                &state,
                &auth,
                &handle,
                "error",
                Some(msg),
                Some(502),
                est_pt,
                false,
                default_summary(),
                &trace_ctx,
            )
            .await;
            return;
        }
    };

    if handle.cancelled.load(Ordering::SeqCst) {
        let summary = RunStreamSummary {
            model_used: open_ok.model_used.clone(),
            backend_label: open_ok.backend_label.clone(),
            route_reason: open_ok.route_reason.clone(),
            queue_ms: open_ok.queue_ms,
            ttft_ms: open_ok.ttft_ms,
            total_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        drop(open_ok);
        finalize_run_task(
            &state,
            &auth,
            &handle,
            "cancelled",
            None,
            None,
            est_pt,
            true,
            summary,
            &trace_ctx,
        )
        .await;
        return;
    }

    let StreamOpenOk {
        mut stream,
        model_used,
        backend_label,
        route_reason,
        queue_ms,
        queue_guard,
        in_flight_guard,
        ttft_ms,
        ..
    } = open_ok;
    let _q_guard = queue_guard;
    let _in_flight = in_flight_guard;

    let mut cancel_rx = handle.subscribe_cancel();
    let mut last_err: Option<ApiError> = None;
    let mut appended: usize = 0;

    loop {
        if handle.cancelled.load(Ordering::SeqCst) || *cancel_rx.borrow() {
            handle.cancelled.store(true, Ordering::SeqCst);
            break;
        }
        tokio::select! {
            biased;
            res = cancel_rx.changed() => {
                if res.is_ok() && *cancel_rx.borrow() {
                    handle.cancelled.store(true, Ordering::SeqCst);
                }
            }
            item = stream.next() => {
                match item {
                    Some(Ok(Some(v))) => {
                        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                            *lock_mutex(&handle.usage) = Some(u.clone());
                        }
                        if let Some(choices) = v.get("choices").and_then(Value::as_array) {
                            for choice in choices {
                                let delta = choice.get("delta");
                                if let Some(s) = delta.and_then(|d| d.get("content")).and_then(Value::as_str) {
                                    lock_mutex(&handle.accum_content).push_str(s);
                                }
                                if let Some(s) = delta.and_then(|d| d.get("reasoning_content")).and_then(Value::as_str) {
                                    lock_mutex(&handle.accum_reasoning).push_str(s);
                                }
                                if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
                                    *lock_mutex(&handle.finish_reason) = Some(fr.to_string());
                                }
                            }
                        }
                        let payload = serde_json::to_string(&v).unwrap_or_else(|_| "{}".to_string());
                        handle.push_item(payload, None, false);
                        appended += 1;
                        if appended % 25 == 0 {
                            let row = run_row_from_handle(&handle, "running", true);
                            if let Err(err) = state.storage.upsert_api_run(row).await {
                                tracing::warn!(error = %err, "failed to checkpoint api run row");
                            }
                        }
                    }
                    Some(Ok(None)) | None => break,
                    Some(Err(e)) => {
                        last_err = Some(e);
                        break;
                    }
                }
            }
        }
    }

    let final_status = if handle.cancelled.load(Ordering::SeqCst) {
        "cancelled"
    } else if last_err.is_some() {
        "error"
    } else {
        "completed"
    };
    let error_msg = last_err
        .as_ref()
        .map(|e| e.status_and_body().1.error.message);
    let stream_err_status = last_err.as_ref().map(|e| clean_error_status(e) as i64);
    let summary = RunStreamSummary {
        model_used,
        backend_label,
        route_reason,
        queue_ms,
        ttft_ms,
        total_ms: started.elapsed().as_secs_f64() * 1000.0,
    };
    finalize_run_task(
        &state,
        &auth,
        &handle,
        final_status,
        error_msg,
        stream_err_status,
        est_pt,
        true,
        summary,
        &trace_ctx,
    )
    .await;
}

fn lock_mutex<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[allow(clippy::too_many_arguments)]
async fn finalize_run_task(
    state: &Arc<AppState>,
    auth: &AuthUser,
    handle: &Arc<RunHandle>,
    final_status: &str,
    error_msg: Option<String>,
    stream_err_status: Option<i64>,
    est_prompt_tokens: i64,
    stream_was_opened: bool,
    summary: RunStreamSummary,
    trace_ctx: &TraceContext,
) {
    let effective_model = if summary.model_used.is_empty() {
        handle.model.clone()
    } else {
        summary.model_used.clone()
    };
    *lock_mutex(&handle.model_used) = effective_model.clone();

    if let Some(msg) = &error_msg {
        *lock_mutex(&handle.error_message) = Some(msg.chars().take(2000).collect());
    }

    let content_chars = lock_mutex(&handle.accum_content).chars().count();
    let reasoning_chars = lock_mutex(&handle.accum_reasoning).chars().count();
    let resp = handle.build_accumulated_response();
    *lock_mutex(&handle.response_json) = Some(resp);

    if final_status == "error" {
        let msg = error_msg
            .clone()
            .unwrap_or_else(|| "Run failed".to_string());
        let env = error_envelope(msg.clone(), "server_error", Some(json!("run_error")));
        handle.push_item(env.to_string(), Some("error".to_string()), false);
        let status_u16 = stream_err_status.unwrap_or(502) as u16;
        state.pack3.push_error(&effective_model, status_u16, &msg);
    }

    handle.push_item("[DONE]".to_string(), None, true);
    handle.mark_done(final_status);

    let row = run_row_from_handle(handle, final_status, true);
    if let Err(err) = state.storage.upsert_api_run(row).await {
        tracing::warn!(error = %err, "failed to persist final api run row");
    }

    if stream_was_opened {
        let usage = lock_mutex(&handle.usage).clone();
        let completion_chars = content_chars + reasoning_chars;
        let ct_est = if completion_chars == 0 {
            0
        } else {
            ((completion_chars + 3) / 4).max(1) as i64
        };
        let (pt, ct) = match usage {
            Some(u) => (
                u.get("prompt_tokens")
                    .and_then(Value::as_i64)
                    .unwrap_or(est_prompt_tokens)
                    .max(0),
                u.get("completion_tokens")
                    .and_then(Value::as_i64)
                    .unwrap_or(ct_est)
                    .max(0),
            ),
            None => (est_prompt_tokens, ct_est),
        };
        if let Err(err) = state
            .storage
            .record_api_usage_tokens(&auth.api_key_id, &auth.user_id, pt, ct)
            .await
        {
            tracing::warn!(error = %err, "failed to record run API usage tokens");
        }

        let status_code = match final_status {
            "completed" => 200,
            "cancelled" => 499,
            _ => stream_err_status.unwrap_or(502),
        };
        emit_attempt_telemetry(
            state,
            &auth.user_id,
            &auth.api_key_id,
            trace_ctx,
            &effective_model,
            &summary.backend_label,
            true,
            status_code,
            summary.ttft_ms,
            summary.total_ms,
            pt,
            ct,
            Some(summary.queue_ms),
            &summary.route_reason,
        );
    }

    state.pack3.emit(
        &handle.user_id,
        "run_completed",
        json!({
            "runId": handle.run_id,
            "status": final_status,
            "model": effective_model,
            "threadId": handle.thread_id,
            "error": error_msg.or_else(|| handle.error_text()),
        }),
    );
}

pub async fn create_chat_completion(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    headers: HeaderMap,
    payload: Result<Json<ChatCompletionRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(body) = payload.map_err(|rejection| ApiError::json_rejection(&rejection))?;
    body.validate()?;
    let trace_ctx =
        TraceContext::from_traceparent(headers.get("traceparent").and_then(|v| v.to_str().ok()));

    let model = body.model.clone();
    state
        .model_registry
        .get(&model)
        .ok_or_else(|| ApiError::ModelNotAvailable(model.clone()))?;
    if !auth.allowed_models.is_empty() && !auth.allowed_models.contains(&model) {
        return Ok(error_response(
            StatusCode::FORBIDDEN,
            "permission_error",
            "Model is not allowed for this API key",
            Some(json!("model_not_allowed")),
        ));
    }

    if let Some(rf) = body.extra.get("response_format") {
        if rf.get("type").and_then(Value::as_str) == Some("json_schema") {
            let schema = schema_for_response_format(rf);
            if let Err(msg) = validate_schema_definition(&schema) {
                return Ok(error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    msg,
                    None,
                ));
            }
        }
    }

    if let Some(v) = body.extra.get("runId").filter(|v| !v.is_null()) {
        let ok = v.as_str().is_some_and(is_valid_run_id);
        if !ok {
            return Ok(error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "runId must be 6..80 alphanumeric, '-' or '_' characters",
                Some(json!("invalid_run_id")),
            ));
        }
    }
    for field in ["background", "schemaStrict"] {
        if let Some(v) = body.extra.get(field).filter(|v| !v.is_null()) {
            if !v.is_boolean() {
                return Ok(error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    format!("{field} must be a boolean"),
                    Some(json!("invalid_request")),
                ));
            }
        }
    }

    if let Ok(Some(quota)) = state.storage.get_api_key_quota(&auth.api_key_id).await {
        if quota.daily_requests > 0 || quota.daily_tokens > 0 {
            if let Ok(rows) = state.storage.get_api_usage_today(&auth.user_id).await {
                let (mut req_used, mut tok_used) = (0i64, 0i64);
                for row in rows.into_iter().filter(|r| r.key_id == auth.api_key_id) {
                    req_used = req_used.saturating_add(row.requests);
                    tok_used = tok_used
                        .saturating_add(row.prompt_tokens)
                        .saturating_add(row.completion_tokens);
                }
                let req_exceeded = quota.daily_requests > 0 && req_used >= quota.daily_requests;
                let tok_exceeded = quota.daily_tokens > 0 && tok_used >= quota.daily_tokens;
                if req_exceeded || tok_exceeded {
                    return Ok(error_response(
                        StatusCode::TOO_MANY_REQUESTS,
                        "rate_limit_error",
                        "API key daily quota exceeded",
                        Some(json!("quota_exceeded")),
                    ));
                }
            }
        }
    }

    let run_id_opt = body
        .extra
        .get("runId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let background_flag = body
        .extra
        .get("background")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let thread_id = body
        .extra
        .get("threadId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.chars().count() <= 200 && !s.chars().any(char::is_control))
        .map(str::to_string);

    if background_flag || run_id_opt.is_some() {
        if let Some(existing_id) = &run_id_opt {
            if let Ok(Some(row)) = state.storage.get_api_run(existing_id, &auth.user_id).await {
                if row.status == "completed" {
                    let cached = row
                        .response_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok());
                    if let Some(val) = cached {
                        if background_flag {
                            return Ok((
                                StatusCode::ACCEPTED,
                                Json(json!({
                                    "runId": row.run_id,
                                    "status": "completed",
                                    "model": row.model,
                                })),
                            )
                                .into_response());
                        }
                        if body.stream {
                            return Ok(stream_run_handle_sse_or_stored(
                                &state, &auth, &row, headers,
                            ));
                        }
                        return Ok(Json(val).into_response());
                    }
                }
            }
        }

        let run_id = run_id_opt
            .clone()
            .unwrap_or_else(|| format!("run-{}", uuid::Uuid::new_v4().simple()));
        let handle = state.pack3.runs.start_run(
            Arc::clone(&state),
            auth.clone(),
            body.clone(),
            trace_ctx.clone(),
            run_id.clone(),
            thread_id,
        );

        if background_flag {
            let status = handle.status_str();
            return Ok((
                StatusCode::ACCEPTED,
                Json(json!({"runId": run_id, "status": status, "model": model})),
            )
                .into_response());
        }

        if body.stream {
            let after = headers
                .get("last-event-id")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
                .or_else(|| body.extra.get("after").and_then(Value::as_u64))
                .unwrap_or(0);
            return Ok(stream_run_handle_sse(handle, after));
        }

        let mut done_rx = handle.subscribe_done();
        let _ = tokio::time::timeout(Duration::from_secs(300), async {
            loop {
                if *done_rx.borrow() {
                    break;
                }
                if done_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;
        let st = handle.status_str();
        if st == "completed" || st == "cancelled" {
            return Ok(Json(handle.snapshot_response()).into_response());
        }
        let msg = handle
            .error_text()
            .unwrap_or_else(|| "Run failed".to_string());
        return Ok(error_response(
            StatusCode::BAD_GATEWAY,
            "server_error",
            msg,
            Some(json!("run_failed")),
        ));
    }

    let strict_enabled = !body.stream
        && strict_schema_request_enabled(&body.extra, body.extra.get("response_format"));

    if body.stream {
        let est_prompt_tokens = estimate_prompt_tokens(&body);
        match open_stream_routed(&state, &auth, &body, &trace_ctx).await {
            Ok(open) => {
                let meta = StreamAccountingMeta {
                    model: open.model_used,
                    backend_label: open.backend_label,
                    route_reason: open.route_reason,
                    queue_ms: open.queue_ms,
                    trace_ctx: trace_ctx.clone(),
                    queue_guard: open.queue_guard,
                    in_flight_guard: open.in_flight_guard,
                    ttft_ms: open.ttft_ms,
                    req_start: open.req_start,
                };
                let stream = wrap_stream_with_accounting(
                    open.stream,
                    Arc::clone(&state),
                    auth.api_key_id.clone(),
                    auth.user_id.clone(),
                    est_prompt_tokens,
                    meta,
                );
                Ok(Sse::new(openai_sse_stream(stream))
                    .keep_alive(
                        KeepAlive::new()
                            .interval(Duration::from_secs(15))
                            .text("keep-alive"),
                    )
                    .into_response())
            }
            Err(StreamOpenErr::QueueTimeout) => Ok(queue_timeout_response()),
            Err(StreamOpenErr::Api(e)) => Err(e),
        }
    } else if strict_enabled {
        let rf = body.extra.get("response_format").cloned();
        let schema = rf
            .as_ref()
            .map(schema_for_response_format)
            .unwrap_or_else(|| json!({"type": "object"}));
        let mut val = match run_unary_routed(&state, &auth, &body, &trace_ctx).await {
            Ok(v) => v,
            Err(UnaryRunErr::QueueTimeout) => return Ok(queue_timeout_response()),
            Err(UnaryRunErr::Api(e)) => return Err(e),
        };
        if check_strict_response(&val, &schema).is_ok() {
            val["schema_validated"] = json!(true);
            return Ok(Json(val).into_response());
        }

        let first_text = extract_assistant_text(&val);
        let first_err = check_strict_response(&val, &schema)
            .err()
            .unwrap_or_else(|| "schema validation failed".to_string());
        let short_err: String = first_err.chars().take(400).collect();
        let mut repair_body = body.clone();
        if let Ok(assistant_msg) = serde_json::from_value::<ChatMessage>(json!({
            "role": "assistant",
            "content": first_text,
        })) {
            repair_body.messages.push(assistant_msg);
        }
        let repair_prompt = format!(
            "Your previous answer failed JSON validation ({short_err}). Output ONLY one valid JSON value matching the requested schema. No markdown code fences, no commentary."
        );
        if let Ok(user_msg) = serde_json::from_value::<ChatMessage>(json!({
            "role": "user",
            "content": repair_prompt,
        })) {
            repair_body.messages.push(user_msg);
        }

        match run_unary_routed(&state, &auth, &repair_body, &trace_ctx).await {
            Ok(mut repair_val) => match check_strict_response(&repair_val, &schema) {
                Ok(parsed) => {
                    let compact = serde_json::to_string(&parsed).unwrap_or_default();
                    repair_val["choices"][0]["message"]["content"] = json!(compact);
                    repair_val["schema_validated"] = json!(true);
                    Ok(Json(repair_val).into_response())
                }
                Err(err2) => Ok(error_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_request_error",
                    format!("Response did not match required JSON schema: {err2}"),
                    Some(json!("schema_validation_failed")),
                )),
            },
            Err(UnaryRunErr::QueueTimeout) => Ok(queue_timeout_response()),
            Err(UnaryRunErr::Api(e)) => Err(e),
        }
    } else {
        match run_unary_routed(&state, &auth, &body, &trace_ctx).await {
            Ok(val) => Ok(Json(val).into_response()),
            Err(UnaryRunErr::QueueTimeout) => Ok(queue_timeout_response()),
            Err(UnaryRunErr::Api(e)) => Err(e),
        }
    }
}

fn stream_run_handle_sse_or_stored(
    state: &Arc<AppState>,
    auth: &AuthUser,
    row: &cowabunga_db::storage::ApiRunRow,
    headers: HeaderMap,
) -> Response {
    if let Some(h) = state.pack3.runs.get_handle(&row.run_id, &auth.user_id) {
        let after = headers
            .get("last-event-id")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        return stream_run_handle_sse(h, after);
    }
    let response = row
        .response_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let after = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    crate::run_manager::stored_run_fallback_sse(row, response, after)
}

fn check_strict_response(val: &Value, schema: &Value) -> Result<Value, String> {
    let text = extract_assistant_text(val);
    let stripped = strip_json_fences(&text);
    let parsed: Value =
        serde_json::from_str(stripped).map_err(|e| format!("response was not valid JSON: {e}"))?;
    validate_value_against_schema(&parsed, schema)?;
    Ok(parsed)
}

fn estimate_prompt_tokens(body: &ChatCompletionRequest) -> i64 {
    let chars: usize = body
        .messages
        .iter()
        .map(|m| m.content_as_string().chars().count())
        .sum();
    if chars == 0 {
        0
    } else {
        ((chars + 3) / 4) as i64
    }
}

fn stream_error_event(message: String) -> Event {
    let payload = error_envelope(message, "server_error", Some(json!("stream_interrupted")));
    Event::default().data(payload.to_string())
}

fn openai_sse_stream(
    inner: OpenAiChunkStream,
) -> impl futures::Stream<Item = Result<Event, Infallible>> + Send {
    futures::stream::unfold((inner, false), |(mut stream, finished)| async move {
        if finished {
            return None;
        }
        match stream.next().await {
            Some(Ok(Some(value))) => {
                let event = match Event::default().json_data(&value) {
                    Ok(ev) => ev,
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to serialize SSE chunk");
                        stream_error_event("Failed to encode stream chunk".to_string())
                    }
                };
                Some((Ok(event), (stream, false)))
            }
            Some(Ok(None)) => Some((Ok(Event::default().data("[DONE]")), (stream, true))),
            Some(Err(err)) => {
                let message = match &err {
                    ApiError::StreamInterrupted(m) => m.clone(),
                    _ => "Upstream stream interrupted".to_string(),
                };
                tracing::warn!(error = %err, "upstream stream ended with error");
                Some((Ok(stream_error_event(message)), (stream, true)))
            }
            None => Some((Ok(Event::default().data("[DONE]")), (stream, true))),
        }
    })
}
