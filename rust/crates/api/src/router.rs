//! HTTP router and middleware wiring.
//!
//! Non-streaming chat abuse guard (`abuse-5`): wraps `/openai/v1/chat/completions`
//! after `auth_middleware` with a per-key rate limit, per-key concurrent
//! non-streaming limit, server `max_tokens` ceiling, and configurable
//! non-streaming upstream timeout. Exceeding limits returns HTTP 429 with an
//! OpenAI error envelope; exceeding the non-streaming timeout aborts the handler
//! (dropping the upstream HTTP future/socket) and returns HTTP 504.
//!
//! Env configuration (all optional):
//! - `COWABUNGA_CHAT_MAX_TOKENS` (default `32768`, matching schema cap; values
//!   above schema cap `32768` pass through to handler 400 validation before
//!   reaching upstream)
//! - `COWABUNGA_CHAT_CONCURRENCY_LIMIT` (default `8` concurrent non-streaming per key)
//! - `COWABUNGA_CHAT_RATE_LIMIT` (default `120` requests per window per key; `0` disables)
//! - `COWABUNGA_CHAT_RATE_WINDOW_SECS` (default `60`)
//! - `COWABUNGA_NON_STREAM_TIMEOUT_SECS` (default `90`), with optional
//!   `COWABUNGA_NON_STREAM_TIMEOUT_MS` taking precedence for sub-second settings.

use std::collections::HashMap;
use std::env;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tower_http::{cors::CorsLayer, trace::TraceLayer};

use crate::auth::{AuthUser, auth_middleware};
use crate::error::error_response;
use crate::routes;
use crate::state::AppState;

const GUARD_BODY_LIMIT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ChatGuardConfig {
    pub max_tokens_ceiling: i64,
    pub concurrency_limit: usize,
    pub rate_limit: u32,
    pub rate_window: Duration,
    pub non_stream_timeout: Duration,
}

impl Default for ChatGuardConfig {
    fn default() -> Self {
        Self {
            max_tokens_ceiling: 32768,
            concurrency_limit: 8,
            rate_limit: 120,
            rate_window: Duration::from_secs(60),
            non_stream_timeout: Duration::from_secs(90),
        }
    }
}

impl ChatGuardConfig {
    pub fn from_env() -> Self {
        let defaults = Self::default();
        let env_i64 = |name: &str, fallback: i64| {
            env::var(name)
                .ok()
                .and_then(|s| s.trim().parse::<i64>().ok())
                .unwrap_or(fallback)
        };
        let env_u32 = |name: &str, fallback: u32| {
            env::var(name)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(fallback)
        };
        let timeout_secs = env_u32(
            "COWABUNGA_NON_STREAM_TIMEOUT_SECS",
            u32::try_from(defaults.non_stream_timeout.as_secs()).unwrap_or(90),
        );
        let non_stream_timeout = match env::var("COWABUNGA_NON_STREAM_TIMEOUT_MS") {
            Ok(v) => match v.trim().parse::<u64>() {
                Ok(ms) if ms > 0 => Duration::from_millis(ms),
                _ => Duration::from_secs(u64::from(timeout_secs)),
            },
            Err(_) => Duration::from_secs(u64::from(timeout_secs)),
        };
        Self {
            max_tokens_ceiling: env_i64("COWABUNGA_CHAT_MAX_TOKENS", defaults.max_tokens_ceiling)
                .max(1),
            concurrency_limit: env_i64(
                "COWABUNGA_CHAT_CONCURRENCY_LIMIT",
                i64::try_from(defaults.concurrency_limit).unwrap_or(8),
            )
            .max(0) as usize,
            rate_limit: env_u32("COWABUNGA_CHAT_RATE_LIMIT", defaults.rate_limit),
            rate_window: Duration::from_secs(u64::from(env_u32(
                "COWABUNGA_CHAT_RATE_WINDOW_SECS",
                u32::try_from(defaults.rate_window.as_secs()).unwrap_or(60),
            ))),
            non_stream_timeout,
        }
    }
}

#[derive(Clone)]
pub struct ChatGuard {
    inner: Arc<ChatGuardInner>,
}

struct ChatGuardInner {
    config: ChatGuardConfig,
    windows: Mutex<HashMap<String, (Instant, u32)>>,
    semaphores: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl ChatGuard {
    pub fn new(config: ChatGuardConfig) -> Self {
        Self {
            inner: Arc::new(ChatGuardInner {
                config,
                windows: Mutex::new(HashMap::new()),
                semaphores: Mutex::new(HashMap::new()),
            }),
        }
    }

    fn check_rate(&self, key: &str) -> bool {
        let cfg = &self.inner.config;
        if cfg.rate_limit == 0 {
            return true;
        }
        let now = Instant::now();
        let mut windows = self.inner.windows.lock().unwrap_or_else(|e| e.into_inner());
        let entry = windows.entry(key.to_string()).or_insert((now, 0));
        if now.saturating_duration_since(entry.0) >= cfg.rate_window {
            *entry = (now, 1);
            return true;
        }
        if entry.1 >= cfg.rate_limit {
            return false;
        }
        entry.1 += 1;
        true
    }

    fn semaphore_for(&self, key: &str, limit: usize) -> Arc<Semaphore> {
        let mut sems = self
            .inner
            .semaphores
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        sems.entry(key.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(limit)))
            .clone()
    }
}

fn guard_limit_error(message: &str, code: &str) -> Response {
    error_response(
        StatusCode::TOO_MANY_REQUESTS,
        "invalid_request_error",
        message,
        Some(json!(code)),
    )
}

async fn chat_guard_middleware(
    State(guard): State<ChatGuard>,
    request: Request,
    next: Next,
) -> Response {
    let principal = request
        .extensions()
        .get::<AuthUser>()
        .map(|u| u.api_key_id.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown-key".to_string());

    let (parts, body) = request.into_parts();
    let bytes = match to_bytes(body, GUARD_BODY_LIMIT_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "invalid_request_error",
                "Request body too large",
                Some(json!("request_too_large")),
            );
        }
    };

    let parsed: Option<Value> = serde_json::from_slice(&bytes).ok();
    let is_stream = parsed
        .as_ref()
        .and_then(|v| v.get("stream"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let cfg = &guard.inner.config;
    if let Some(obj) = parsed.as_ref().and_then(Value::as_object) {
        for field in ["max_tokens", "max_completion_tokens"] {
            if let Some(n) = obj.get(field).and_then(Value::as_i64) {
                if n > cfg.max_tokens_ceiling && n <= 32768 {
                    return guard_limit_error(
                        &format!(
                            "{field} exceeds server ceiling of {}",
                            cfg.max_tokens_ceiling
                        ),
                        "max_tokens_limit_exceeded",
                    );
                }
            }
        }
    }

    if !guard.check_rate(&principal) {
        return guard_limit_error("Per-key chat rate limit exceeded", "rate_limit_exceeded");
    }

    let request = Request::from_parts(parts, Body::from(bytes));

    if is_stream || cfg.concurrency_limit == 0 {
        return next.run(request).await;
    }

    let semaphore = guard.semaphore_for(&principal, cfg.concurrency_limit);
    let permit = match semaphore.try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            return guard_limit_error(
                "Per-key non-streaming concurrency limit exceeded",
                "concurrency_limit_exceeded",
            );
        }
    };

    let timeout_dur = cfg.non_stream_timeout;
    let outcome = tokio::time::timeout(timeout_dur, next.run(request)).await;
    drop(permit);
    match outcome {
        Ok(resp) => resp,
        Err(_) => {
            tracing::warn!(
                timeout_ms = timeout_dur.as_millis(),
                "non-streaming chat completion timed out"
            );
            error_response(
                StatusCode::GATEWAY_TIMEOUT,
                "server_error",
                "Non-streaming completion timed out waiting for upstream",
                Some(json!("upstream_timeout")),
            )
        }
    }
}

/// Assemble the full HTTP router using environment chat guard settings.
pub fn router(state: Arc<AppState>) -> Router {
    router_with_chat_config(state, ChatGuardConfig::from_env())
}

/// Assemble the full HTTP router with explicit chat guard settings (for tests).
pub fn router_with_chat_config(state: Arc<AppState>, chat_config: ChatGuardConfig) -> Router {
    let chat_layer =
        middleware::from_fn_with_state(ChatGuard::new(chat_config), chat_guard_middleware);

    let protected = Router::new()
        .route("/openai/v1/models", get(routes::models::list_models))
        .route("/openai/v1/models/{model}", get(routes::models::get_model))
        .route(
            "/openai/v1/chat/completions",
            post(routes::chat::create_chat_completion).layer(chat_layer),
        )
        .route(
            "/openai/v1/threads",
            get(routes::threads::list_threads).post(routes::threads::create_thread),
        )
        .route(
            "/openai/v1/threads/{id}",
            get(routes::threads::get_thread)
                .post(routes::threads::update_thread)
                .delete(routes::threads::delete_thread),
        )
        .route(
            "/openai/v1/threads/{id}/messages",
            get(routes::threads::list_messages).post(routes::threads::create_message),
        )
        .route(
            "/openai/v1/threads/{id}/messages/{mid}",
            get(routes::threads::get_message).delete(routes::threads::delete_message),
        )
        .route(
            "/openai/v1/assistants",
            get(routes::threads::list_assistants),
        )
        .route("/openai/v1/files", get(routes::threads::list_files))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .with_state(state.clone());

    let public = Router::new()
        .route("/healthz", get(routes::health::healthz))
        .route("/ready", get(routes::health::ready))
        .route("/live", get(routes::health::live));

    public
        .merge(protected)
        .method_not_allowed_fallback(|| async {
            crate::error::error_response(
                axum::http::StatusCode::METHOD_NOT_ALLOWED,
                "invalid_request_error",
                "Method not allowed for this endpoint",
                None,
            )
        })
        .fallback(|| async { crate::error::not_found_error("Requested route was not found") })
        .layer(TraceLayer::new_for_http())
        .layer(CorsLayer::permissive())
        .with_state(state)
}
