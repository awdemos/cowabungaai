//! Server-sent events stream for Pack 3 real-time notifications.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Extension,
    extract::State,
    response::sse::{Event, KeepAlive},
    response::{IntoResponse, Response, Sse},
};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::auth::AuthUser;
use crate::state::AppState;

pub async fn stream_events(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    let user_id = auth.user_id.clone();
    let rx = state.pack3.events.subscribe();

    let live = futures::stream::unfold((rx, user_id), |(mut rx, user_id)| async move {
        loop {
            match rx.recv().await {
                Ok(val) => {
                    if val.get("userId").and_then(Value::as_str) == Some(user_id.as_str()) {
                        let ev = Event::default().data(val.to_string());
                        return Some((Ok::<Event, Infallible>(ev), (rx, user_id)));
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::debug!(skipped, "SSE events receiver lagged");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    let initial = futures::stream::iter(vec![
        Ok::<Event, Infallible>(Event::default().event("hello").data("{\"type\":\"hello\"}")),
        Ok::<Event, Infallible>(Event::default().data(json!({ "type": "connected" }).to_string())),
    ]);

    Sse::new(initial.chain(live))
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        )
        .into_response()
}
