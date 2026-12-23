//! OpenAI-compatible chat completion endpoint.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive};
use axum::{
    Json,
    extract::{Extension, State},
    http::HeaderMap,
    response::{IntoResponse, Response, Sse},
};
use futures::StreamExt;
use serde_json::{Value, json};

use crate::auth::AuthUser;
use crate::backend::{Backend, OpenAiChunkStream};
use crate::error::{ApiError, error_envelope, error_response};
use crate::state::AppState;
use crate::types::chat::ChatCompletionRequest;

pub async fn create_chat_completion(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    headers: HeaderMap,
    payload: Result<Json<ChatCompletionRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(body) = payload.map_err(|rejection| ApiError::json_rejection(&rejection))?;
    body.validate()?;
    let trace_ctx = crate::otel::TraceContext::from_traceparent(
        headers.get("traceparent").and_then(|v| v.to_str().ok()),
    );
    let _ = &trace_ctx;

    let model = body.model.clone();
    let model_cfg = state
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

    let backend: Arc<dyn Backend> = state.backend_for_model(&model, &model_cfg.backend);

    if body.stream {
        let est_prompt_tokens = estimate_prompt_tokens(&body);
        match backend.complete_stream_openai(&auth, body).await {
            Ok(stream) => {
                let stream = wrap_stream_with_accounting(
                    stream,
                    Arc::clone(&state),
                    auth.api_key_id.clone(),
                    auth.user_id.clone(),
                    est_prompt_tokens,
                );
                Ok(Sse::new(openai_sse_stream(stream))
                    .keep_alive(
                        KeepAlive::new()
                            .interval(Duration::from_secs(15))
                            .text("keep-alive"),
                    )
                    .into_response())
            }
            Err(e) => {
                let status = e.status_and_body().0.as_u16();
                state.pack3.push_error(&model, status, &e.to_string());
                Err(e)
            }
        }
    } else {
        match backend.complete_openai(&auth, body).await {
            Ok(val) => {
                let pt = val
                    .get("usage")
                    .and_then(|u| u.get("prompt_tokens"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let ct = val
                    .get("usage")
                    .and_then(|u| u.get("completion_tokens"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if let Err(err) = state
                    .storage
                    .record_api_usage_tokens(&auth.api_key_id, &auth.user_id, pt, ct)
                    .await
                {
                    tracing::warn!(error = %err, "failed to record non-streaming API usage tokens");
                }
                Ok(Json(val).into_response())
            }
            Err(e) => {
                let status = e.status_and_body().0.as_u16();
                state.pack3.push_error(&model, status, &e.to_string());
                Err(e)
            }
        }
    }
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

fn wrap_stream_with_accounting(
    mut stream: OpenAiChunkStream,
    state: Arc<AppState>,
    key_id: String,
    user_id: String,
    est_prompt_tokens: i64,
) -> OpenAiChunkStream {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Option<Value>, ApiError>>(32);
    tokio::spawn(async move {
        let mut completion_chars: usize = 0usize;
        let mut last_usage: Option<Value> = None;
        loop {
            let item = tokio::select! {
                biased;
                _ = tx.closed() => break,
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
            }
            if tx.send(item).await.is_err() {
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
    });

    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
    .boxed()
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
