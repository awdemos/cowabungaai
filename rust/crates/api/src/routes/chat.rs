//! OpenAI-compatible chat completion endpoint.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::response::sse::{Event, KeepAlive};
use axum::{
    Json,
    extract::{Extension, State},
    response::{IntoResponse, Response, Sse},
};
use futures::stream::StreamExt;
use serde_json::json;

use crate::auth::AuthUser;
use crate::backend::{Backend, OpenAiChunkStream};
use crate::error::{ApiError, error_envelope};
use crate::state::AppState;
use crate::types::chat::ChatCompletionRequest;

pub async fn create_chat_completion(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<ChatCompletionRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(body) = payload.map_err(|rejection| ApiError::json_rejection(&rejection))?;
    body.validate()?;

    let model = body.model.clone();
    let model_cfg = state
        .model_registry
        .get(&model)
        .ok_or_else(|| ApiError::ModelNotAvailable(model.clone()))?;

    let backend: Arc<dyn Backend> = state.backend_for_model(&model, &model_cfg.backend);

    if body.stream {
        let stream = backend.complete_stream_openai(&auth, body).await?;
        Ok(Sse::new(openai_sse_stream(stream))
            .keep_alive(
                KeepAlive::new()
                    .interval(Duration::from_secs(15))
                    .text("keep-alive"),
            )
            .into_response())
    } else {
        let val = backend.complete_openai(&auth, body).await?;
        Ok(Json(val).into_response())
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
