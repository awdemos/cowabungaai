//! Server-side resumable and background run manager.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{StatusCode, header};
use axum::response::Response;
use cowabunga_db::storage::ApiRunRow;
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};

use crate::auth::AuthUser;
use crate::otel::TraceContext;
use crate::state::AppState;
use crate::types::chat::ChatCompletionRequest;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone)]
pub struct RunEventItem {
    pub seq: u64,
    pub payload: String,
    pub event_name: Option<String>,
    pub is_done: bool,
}

pub fn render_sse(item: &RunEventItem) -> String {
    if item.is_done {
        format!("id: {}\ndata: [DONE]\n\n", item.seq)
    } else if let Some(name) = &item.event_name {
        format!(
            "id: {}\nevent: {}\ndata: {}\n\n",
            item.seq, name, item.payload
        )
    } else {
        format!("id: {}\ndata: {}\n\n", item.seq, item.payload)
    }
}

pub struct RunHandle {
    pub run_id: String,
    pub user_id: String,
    pub thread_id: Option<String>,
    pub model: String,
    pub created_at: i64,
    pub created_ms: i64,
    pub events: Mutex<Vec<RunEventItem>>,
    next_seq: AtomicU64,
    pub last_seq: AtomicU64,
    pub tx: broadcast::Sender<u64>,
    status: Mutex<String>,
    pub cancelled: AtomicBool,
    cancel_tx: watch::Sender<bool>,
    pub finished: AtomicBool,
    done_tx: watch::Sender<bool>,
    pub response_json: Mutex<Option<Value>>,
    pub error_message: Mutex<Option<String>>,
    pub accum_content: Mutex<String>,
    pub accum_reasoning: Mutex<String>,
    pub finish_reason: Mutex<Option<String>>,
    pub usage: Mutex<Option<Value>>,
    pub model_used: Mutex<String>,
    pub completed_at: AtomicI64,
}

impl RunHandle {
    fn new(run_id: String, user_id: String, thread_id: Option<String>, model: String) -> Self {
        let (tx, _rx) = broadcast::channel(1024);
        let (cancel_tx, _crx) = watch::channel(false);
        let (done_tx, _drx) = watch::channel(false);
        Self {
            run_id,
            user_id,
            thread_id,
            model: model.clone(),
            created_at: chrono::Utc::now().timestamp(),
            created_ms: crate::otel::now_unix_ms(),
            events: Mutex::new(Vec::new()),
            next_seq: AtomicU64::new(1),
            last_seq: AtomicU64::new(0),
            tx,
            status: Mutex::new("running".to_string()),
            cancelled: AtomicBool::new(false),
            cancel_tx,
            finished: AtomicBool::new(false),
            done_tx,
            response_json: Mutex::new(None),
            error_message: Mutex::new(None),
            accum_content: Mutex::new(String::new()),
            accum_reasoning: Mutex::new(String::new()),
            finish_reason: Mutex::new(None),
            usage: Mutex::new(None),
            model_used: Mutex::new(model),
            completed_at: AtomicI64::new(0),
        }
    }

    pub fn push_item(&self, payload: String, event_name: Option<String>, is_done: bool) -> u64 {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        {
            let mut events = lock(&self.events);
            events.push(RunEventItem {
                seq,
                payload,
                event_name,
                is_done,
            });
        }
        self.last_seq.store(seq, Ordering::SeqCst);
        let _ = self.tx.send(seq);
        seq
    }

    pub fn status_str(&self) -> String {
        lock(&self.status).clone()
    }

    pub fn set_status(&self, s: &str) {
        *lock(&self.status) = s.to_string();
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let _ = self.cancel_tx.send(true);
    }

    pub fn subscribe_cancel(&self) -> watch::Receiver<bool> {
        self.cancel_tx.subscribe()
    }

    pub fn subscribe_done(&self) -> watch::Receiver<bool> {
        self.done_tx.subscribe()
    }

    pub fn mark_done(&self, status: &str) {
        self.set_status(status);
        let now_ms = crate::otel::now_unix_ms();
        self.completed_at.store(now_ms, Ordering::SeqCst);
        self.finished.store(true, Ordering::SeqCst);
        let _ = self.done_tx.send(true);
    }

    pub fn build_accumulated_response(&self) -> Value {
        let content = lock(&self.accum_content).clone();
        let reasoning = lock(&self.accum_reasoning).clone();
        let finish = lock(&self.finish_reason).clone();
        let usage = lock(&self.usage).clone();
        let model_used = lock(&self.model_used).clone();
        let prompt_est = ((content.chars().count() + 8) / 4).max(1) as i64;
        let ct_est = if content.is_empty() {
            0
        } else {
            ((content.chars().count() + 3) / 4).max(1) as i64
        };
        let usage_val = usage.unwrap_or_else(|| {
            json!({
                "prompt_tokens": prompt_est,
                "completion_tokens": ct_est,
                "total_tokens": prompt_est + ct_est,
            })
        });
        let mut message = json!({"role": "assistant", "content": content});
        if !reasoning.is_empty() {
            message["reasoning_content"] = json!(reasoning);
        }
        json!({
            "id": format!("chatcmpl-{}", self.run_id),
            "object": "chat.completion",
            "created": self.created_at,
            "model": model_used,
            "choices": [{
                "index": 0,
                "message": message,
                "finish_reason": finish.unwrap_or_else(|| "stop".to_string()),
            }],
            "usage": usage_val,
        })
    }

    pub fn snapshot_response(&self) -> Value {
        if let Some(v) = lock(&self.response_json).clone() {
            return v;
        }
        self.build_accumulated_response()
    }

    pub fn error_text(&self) -> Option<String> {
        lock(&self.error_message).clone()
    }
}

pub fn run_row_from_handle(h: &RunHandle, status: &str, include_response: bool) -> ApiRunRow {
    let now_ms = crate::otel::now_unix_ms();
    let completed_at = if status == "running" {
        None
    } else {
        let ts = h.completed_at.load(Ordering::SeqCst);
        Some(if ts > 0 { ts } else { now_ms })
    };
    let response = if include_response {
        Some(h.snapshot_response().to_string())
    } else {
        None
    };
    ApiRunRow {
        run_id: h.run_id.clone(),
        user_id: h.user_id.clone(),
        thread_id: h.thread_id.clone(),
        model: lock(&h.model_used).clone(),
        status: status.to_string(),
        response_json: response,
        error: h.error_text().map(|e| e.chars().take(2000).collect()),
        last_seq: h.last_seq.load(Ordering::SeqCst) as i64,
        created_at: h.created_ms,
        updated_at: now_ms,
        completed_at,
    }
}

pub fn is_valid_run_id(run_id: &str) -> bool {
    (6..=80).contains(&run_id.len())
        && run_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub struct RunManager {
    runs: Mutex<HashMap<(String, String), Arc<RunHandle>>>,
}

impl Default for RunManager {
    fn default() -> Self {
        Self {
            runs: Mutex::new(HashMap::new()),
        }
    }
}

impl RunManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_count(&self) -> usize {
        lock(&self.runs)
            .values()
            .filter(|h| !h.is_finished())
            .count()
    }

    pub fn get_handle(&self, run_id: &str, user_id: &str) -> Option<Arc<RunHandle>> {
        let map = lock(&self.runs);
        map.get(&(user_id.to_string(), run_id.to_string()))
            .filter(|h| h.user_id == user_id)
            .cloned()
    }

    pub fn start_run(
        self: &Arc<Self>,
        state: Arc<AppState>,
        auth: AuthUser,
        body: ChatCompletionRequest,
        trace_ctx: TraceContext,
        run_id: String,
        thread_id: Option<String>,
    ) -> Arc<RunHandle> {
        let key = (auth.user_id.clone(), run_id.clone());
        {
            let mut map = lock(&self.runs);
            if let Some(existing) = map.get(&key) {
                if existing.user_id == auth.user_id {
                    return Arc::clone(existing);
                }
            }
            if map.len() >= 1024 {
                let mut finished_entries: Vec<(String, String, i64)> = map
                    .iter()
                    .filter(|(_, h)| h.is_finished())
                    .map(|(k, h)| (k.0.clone(), k.1.clone(), h.created_at))
                    .collect();
                finished_entries.sort_by_key(|t| t.2);
                let to_remove = map.len().saturating_sub(900);
                for (u, r, _) in finished_entries.into_iter().take(to_remove) {
                    map.remove(&(u, r));
                }
            }
            let handle = Arc::new(RunHandle::new(
                run_id,
                auth.user_id.clone(),
                thread_id,
                body.model.clone(),
            ));
            map.insert(key, Arc::clone(&handle));

            let producer_handle = Arc::clone(&handle);
            tokio::spawn(async move {
                let now_ms = crate::otel::now_unix_ms();
                let init_row = ApiRunRow {
                    run_id: producer_handle.run_id.clone(),
                    user_id: producer_handle.user_id.clone(),
                    thread_id: producer_handle.thread_id.clone(),
                    model: producer_handle.model.clone(),
                    status: "running".to_string(),
                    response_json: None,
                    error: None,
                    last_seq: 0,
                    created_at: producer_handle.created_ms,
                    updated_at: now_ms,
                    completed_at: None,
                };
                if let Err(err) = state.storage.upsert_api_run(init_row).await {
                    tracing::warn!(error = %err, "failed to persist initial api run row");
                }
                let meta = json!({
                    "runId": producer_handle.run_id,
                    "status": "running",
                    "model": producer_handle.model,
                    "threadId": producer_handle.thread_id,
                });
                producer_handle.push_item(meta.to_string(), Some("run_meta".to_string()), false);
                state.pack3.emit(
                    &producer_handle.user_id,
                    "run_started",
                    json!({
                        "runId": producer_handle.run_id,
                        "status": "running",
                        "model": producer_handle.model,
                        "threadId": producer_handle.thread_id,
                    }),
                );
                crate::routes::chat::execute_run_producer(
                    state,
                    auth,
                    body,
                    trace_ctx,
                    producer_handle,
                )
                .await;
            });

            handle
        }
    }
}

pub fn sse_response_from_bytes_stream<S>(stream: S, run_id: &str) -> Response
where
    S: futures::Stream<Item = Result<Bytes, Infallible>> + Send + 'static,
{
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::CONNECTION, "keep-alive")
        .header("x-accel-buffering", "no");
    if !run_id.is_empty() {
        builder = builder.header("x-run-id", run_id);
    }
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub fn stream_run_handle_sse(handle: Arc<RunHandle>, after: u64) -> Response {
    let next_seq = after.saturating_add(1).max(1);
    let rx = handle.tx.subscribe();
    let stream = futures::stream::unfold(
        (handle.clone(), next_seq, rx),
        |(handle, mut next_expected, mut rx)| async move {
            loop {
                let (chunk_text, last_sent) = {
                    let events = lock(&handle.events);
                    let mut text = String::new();
                    let mut last = next_expected.saturating_sub(1);
                    for item in events.iter().filter(|i| i.seq >= next_expected) {
                        text.push_str(&render_sse(item));
                        last = item.seq;
                    }
                    (text, last)
                };
                if !chunk_text.is_empty() {
                    next_expected = last_sent.saturating_add(1);
                    return Some((Ok(Bytes::from(chunk_text)), (handle, next_expected, rx)));
                }
                if handle.finished.load(Ordering::Acquire) || handle.status_str() != "running" {
                    return None;
                }
                tokio::select! {
                    _ = rx.recv() => {
                        continue;
                    }
                    _ = tokio::time::sleep(Duration::from_secs(15)) => {
                        return Some((
                            Ok(Bytes::from_static(b": keep-alive\n\n")),
                            (handle, next_expected, rx),
                        ));
                    }
                }
            }
        },
    );
    sse_response_from_bytes_stream(stream, &handle.run_id)
}

pub fn stored_run_fallback_sse(row: &ApiRunRow, response: Option<Value>, after: u64) -> Response {
    let mut frames: Vec<String> = Vec::new();
    if after == 0 {
        let content = response
            .as_ref()
            .map(crate::schema_guard::extract_assistant_text)
            .unwrap_or_default();
        let model = response
            .as_ref()
            .and_then(|v| v.get("model").and_then(Value::as_str))
            .unwrap_or(row.model.as_str());
        let finish = response
            .as_ref()
            .and_then(|v| {
                v.get("choices")
                    .and_then(Value::as_array)
                    .and_then(|c| c.first())
                    .and_then(|c| c.get("finish_reason").and_then(Value::as_str))
            })
            .unwrap_or("stop");
        let chunk = json!({
            "id": format!("chatcmpl-{}", row.run_id),
            "object": "chat.completion.chunk",
            "created": row.created_at,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": {"role": "assistant", "content": content},
                "finish_reason": finish,
            }],
        });
        let meta = json!({
            "runId": row.run_id,
            "status": row.status,
            "model": row.model,
            "threadId": row.thread_id,
        });
        frames.push(format!("id: 1\nevent: run_meta\ndata: {}\n\n", meta));
        frames.push(format!("id: 2\ndata: {}\n\n", chunk));
        frames.push("id: 3\ndata: [DONE]\n\n".to_string());
    } else {
        frames.push(format!(
            "id: {}\ndata: [DONE]\n\n",
            after.saturating_add(1).max(1)
        ));
    }
    let bytes = Bytes::from(frames.join(""));
    let stream = futures::stream::iter(vec![Ok::<Bytes, Infallible>(bytes)]);
    sse_response_from_bytes_stream(stream, &row.run_id)
}
