//! HTTP router and middleware wiring.
//!
//! Chat abuse guard (`abuse-5`, `abuse-new-4`, `sec-r2-2`, `corr-r2-3`, `corr-c-1`):
//! wraps `/openai/v1/chat/completions` after `auth_middleware` with a per-key
//! sliding-window rate limiter on all chat POSTs, a per-key non-streaming
//! concurrency cap, a separate per-key streaming concurrency cap held for the
//! whole SSE body lifetime, a server `max_tokens` ceiling, and a non-streaming
//! upstream timeout. Exceeding limits returns HTTP 429 with an OpenAI error
//! envelope; exceeding the non-streaming timeout aborts the handler (dropping
//! the upstream HTTP future/socket) and returns HTTP 504.
//!
//! Key semantics:
//! - `COWABUNGA_CHAT_CONCURRENCY_LIMIT` (default `8`): non-streaming concurrent
//!   requests per API key. Setting `0` disables ONLY the non-streaming
//!   concurrency cap and NEVER disables `non_stream_timeout`.
//! - `COWABUNGA_STREAM_CONCURRENCY_LIMIT` (default `4`; alias
//!   `COWABUNGA_CHAT_STREAM_CONCURRENCY_LIMIT`): concurrent `stream:true`
//!   responses per API key. Setting `0` explicitly disables only the stream
//!   concurrency cap. Permit is held until stream completion or response/body
//!   drop (client disconnect), then released automatically via RAII.
//! - `COWABUNGA_NON_STREAM_TIMEOUT_SECS` (default `90`) and optional
//!   `COWABUNGA_NON_STREAM_TIMEOUT_MS` (takes precedence when > 0): values `0`
//!   or negative fall back to the default 90s (or valid positive seconds value)
//!   so `SECS=0` never constructs a zero-duration timeout. `non_stream_timeout`
//!   applies to non-stream requests only, never to long SSE streams.
//! - Other env settings: `COWABUNGA_CHAT_MAX_TOKENS` (default `32768`, matching
//!   schema cap; values above schema cap pass to handler 400 validation before
//!   upstream), `COWABUNGA_CHAT_RATE_LIMIT` (default `120` per key per sliding
//!   window on all chat POSTs; `0` disables rate limiter),
//!   `COWABUNGA_CHAT_RATE_WINDOW_SECS` (default `60`).

use std::collections::{HashMap, VecDeque};
use std::env;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{DefaultBodyLimit, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tower_http::{cors::CorsLayer, trace::TraceLayer};

use crate::auth::{AuthUser, auth_middleware};
use crate::error::error_response;
use crate::routes;
use crate::state::AppState;

/// Middleware body byte budget aligned with schema `MAX_PROMPT_CHARS` in
/// `types/chat.rs` (4 Mi characters). Worst-case JSON string escaping is 6 bytes
/// per char (`\uXXXX` for control characters): 4,194,304 * 6 = 25,165,824 bytes
/// (24 MiB) plus message/role/field envelope overhead, which stays comfortably
/// below 32 MiB. Every prompt accepted by `ChatCompletionRequest::validate()`
/// fits within this byte budget, and both stream and non-stream paths share
/// this cap (and axum `DefaultBodyLimit` on the chat route matches it).
pub const GUARD_BODY_LIMIT_BYTES: usize = 32 * 1024 * 1024;

const MAX_TRACKED_RATE_KEYS: usize = 4096;

#[derive(Debug, Clone)]
pub struct ChatGuardConfig {
    pub max_tokens_ceiling: i64,
    pub concurrency_limit: usize,
    pub stream_concurrency_limit: usize,
    pub rate_limit: u32,
    pub rate_window: Duration,
    pub non_stream_timeout: Duration,
}

impl Default for ChatGuardConfig {
    fn default() -> Self {
        Self {
            max_tokens_ceiling: 32768,
            concurrency_limit: 8,
            stream_concurrency_limit: 4,
            rate_limit: 120,
            rate_window: Duration::from_secs(60),
            non_stream_timeout: Duration::from_secs(90),
        }
    }
}

impl ChatGuardConfig {
    pub fn from_env() -> Self {
        Self::from_lookup(|key| env::var(key).ok())
    }

    /// Pure parser used by `from_env` and tests without mutating process env.
    pub fn from_lookup<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let defaults = Self::default();
        let default_secs = u32::try_from(defaults.non_stream_timeout.as_secs()).unwrap_or(90);
        let env_i64 = |name: &str, fallback: i64| {
            get(name)
                .and_then(|s| s.trim().parse::<i64>().ok())
                .unwrap_or(fallback)
        };
        let env_u32 = |name: &str, fallback: u32| {
            get(name)
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(fallback)
        };
        let timeout_secs = env_u32("COWABUNGA_NON_STREAM_TIMEOUT_SECS", default_secs);
        let positive_secs = if timeout_secs > 0 {
            timeout_secs
        } else {
            default_secs
        };
        let non_stream_timeout = match get("COWABUNGA_NON_STREAM_TIMEOUT_MS") {
            Some(v) => match v.trim().parse::<u64>() {
                Ok(ms) if ms > 0 => Duration::from_millis(ms),
                _ => Duration::from_secs(u64::from(positive_secs)),
            },
            None => Duration::from_secs(u64::from(positive_secs)),
        };

        let stream_concurrency_raw = get("COWABUNGA_STREAM_CONCURRENCY_LIMIT")
            .or_else(|| get("COWABUNGA_CHAT_STREAM_CONCURRENCY_LIMIT"));

        Self {
            max_tokens_ceiling: env_i64("COWABUNGA_CHAT_MAX_TOKENS", defaults.max_tokens_ceiling)
                .max(1),
            concurrency_limit: env_i64(
                "COWABUNGA_CHAT_CONCURRENCY_LIMIT",
                i64::try_from(defaults.concurrency_limit).unwrap_or(8),
            )
            .max(0) as usize,
            stream_concurrency_limit: stream_concurrency_raw
                .and_then(|s| s.trim().parse::<i64>().ok())
                .unwrap_or(i64::try_from(defaults.stream_concurrency_limit).unwrap_or(4))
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
    windows: Mutex<HashMap<String, VecDeque<Instant>>>,
    non_stream_semaphores: Mutex<HashMap<String, Arc<Semaphore>>>,
    stream_semaphores: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl ChatGuard {
    pub fn new(config: ChatGuardConfig) -> Self {
        Self {
            inner: Arc::new(ChatGuardInner {
                config,
                windows: Mutex::new(HashMap::new()),
                non_stream_semaphores: Mutex::new(HashMap::new()),
                stream_semaphores: Mutex::new(HashMap::new()),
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
        if windows.len() > MAX_TRACKED_RATE_KEYS {
            windows.retain(|_, dq| {
                dq.iter()
                    .any(|t| now.saturating_duration_since(*t) < cfg.rate_window)
            });
        }
        let dq = windows.entry(key.to_string()).or_default();
        while dq
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= cfg.rate_window)
        {
            dq.pop_front();
        }
        if dq.len() >= cfg.rate_limit as usize {
            return false;
        }
        dq.push_back(now);
        true
    }

    fn non_stream_semaphore_for(&self, key: &str, limit: usize) -> Arc<Semaphore> {
        let mut sems = self
            .inner
            .non_stream_semaphores
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        sems.entry(key.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(limit)))
            .clone()
    }

    fn stream_semaphore_for(&self, key: &str, limit: usize) -> Arc<Semaphore> {
        let mut sems = self
            .inner
            .stream_semaphores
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

fn wrap_stream_with_permit(resp: &mut Response, permit: OwnedSemaphorePermit) {
    let old_body = std::mem::replace(resp.body_mut(), Body::empty());
    let stream = old_body.into_data_stream().map(move |item| {
        let _permit_guard = &permit;
        item
    });
    *resp.body_mut() = Body::from_stream(stream);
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

    let mut request = Request::from_parts(parts, Body::from(bytes));
    DefaultBodyLimit::max(GUARD_BODY_LIMIT_BYTES).apply(&mut request);

    if is_stream {
        if cfg.stream_concurrency_limit == 0 {
            return next.run(request).await;
        }
        let semaphore = guard.stream_semaphore_for(&principal, cfg.stream_concurrency_limit);
        let permit = match semaphore.try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
                return guard_limit_error(
                    "Per-key streaming concurrency limit exceeded",
                    "stream_concurrency_limit_exceeded",
                );
            }
        };
        let mut resp = next.run(request).await;
        if !resp.status().is_success() {
            return resp;
        }
        wrap_stream_with_permit(&mut resp, permit);
        return resp;
    }

    let permit = if cfg.concurrency_limit > 0 {
        let semaphore = guard.non_stream_semaphore_for(&principal, cfg.concurrency_limit);
        match semaphore.try_acquire_owned() {
            Ok(p) => Some(p),
            Err(_) => {
                return guard_limit_error(
                    "Per-key non-streaming concurrency limit exceeded",
                    "concurrency_limit_exceeded",
                );
            }
        }
    } else {
        None
    };

    if cfg.non_stream_timeout > Duration::ZERO {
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
    } else {
        next.run(request).await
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
        .route("/api/v1/me", get(crate::auth::me))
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
        .route(
            "/openai/v1/keys",
            get(routes::keys::list_keys).post(routes::keys::create_key),
        )
        .route(
            "/openai/v1/keys/{id}",
            post(routes::keys::revoke_key).delete(routes::keys::revoke_key),
        )
        .route(
            "/openai/v1/keys/{id}/policy",
            post(routes::keys::update_key_policy).put(routes::keys::update_key_policy),
        )
        .route(
            "/api/v1/workspaces",
            get(routes::workspaces::list_workspaces).post(routes::workspaces::create_workspace),
        )
        .route(
            "/api/v1/workspaces/{id}",
            get(routes::workspaces::get_workspace).delete(routes::workspaces::delete_workspace),
        )
        .route(
            "/api/v1/workspaces/{id}/members",
            post(routes::workspaces::add_member),
        )
        .route(
            "/api/v1/workspaces/{id}/members/{user_id}",
            axum::routing::delete(routes::workspaces::remove_member),
        )
        .route("/api/v1/runs", get(routes::runs::list_runs))
        .route("/api/v1/runs/{run_id}", get(routes::runs::get_run))
        .route(
            "/api/v1/runs/{run_id}/stream",
            get(routes::runs::stream_run),
        )
        .route(
            "/api/v1/runs/{run_id}/cancel",
            post(routes::runs::cancel_run),
        )
        .route(
            "/api/v1/admin/observability",
            get(routes::observability::get_observability),
        )
        .route(
            "/api/v1/admin/traces/{trace_id}",
            get(routes::observability::get_trace),
        )
        .route("/api/v1/chats", get(routes::webui_chats::list_chats))
        .route(
            "/api/v1/chats/sync",
            post(routes::webui_chats::sync_chats).layer(DefaultBodyLimit::max(48 * 1024 * 1024)),
        )
        .route(
            "/api/v1/chats/{id}",
            axum::routing::delete(routes::webui_chats::delete_chat),
        )
        .route(
            "/api/v1/shares",
            get(routes::webui_shares::list_shares)
                .post(routes::webui_shares::create_share)
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/api/v1/shares/{id}",
            axum::routing::delete(routes::webui_shares::revoke_share)
                .put(routes::webui_shares::update_share)
                .layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/api/v1/files",
            get(routes::webui_files::list_files)
                .post(routes::webui_files::upload_file)
                .layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/api/v1/files/{id}",
            axum::routing::delete(routes::webui_files::delete_file),
        )
        .route("/api/v1/rag/query", post(routes::webui_files::rag_query))
        .route("/api/v1/events", get(routes::pack3_events::stream_events))
        .route(
            "/api/v1/preferences",
            get(routes::pack3_prefs::get_preferences).put(routes::pack3_prefs::put_preferences),
        )
        .route("/api/v1/backup", get(routes::pack3_prefs::export_backup))
        .route(
            "/api/v1/restore",
            post(routes::pack3_prefs::restore_backup)
                .layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
        )
        .route("/api/v1/kv/{kind}", get(routes::pack3_prefs::list_kv_items))
        .route(
            "/api/v1/kv/{kind}/{id}",
            get(routes::pack3_prefs::get_kv_item)
                .put(routes::pack3_prefs::put_kv_item)
                .delete(routes::pack3_prefs::delete_kv_item),
        )
        .route(
            "/api/v1/feedback",
            get(routes::pack3_feedback::get_feedback).put(routes::pack3_feedback::put_feedback),
        )
        .route(
            "/api/v1/feedback/export",
            get(routes::pack3_feedback::export_feedback),
        )
        .route("/api/v1/admin/overview", get(routes::pack3_admin::overview))
        .route("/api/v1/admin/quotas", post(routes::pack3_admin::set_quota))
        .route(
            "/api/v1/schedules",
            get(routes::pack3_schedules::list_schedules)
                .post(routes::pack3_schedules::create_schedule),
        )
        .route(
            "/api/v1/schedules/{id}",
            axum::routing::put(routes::pack3_schedules::update_schedule)
                .delete(routes::pack3_schedules::delete_schedule),
        )
        .route(
            "/api/v1/schedules/{id}/run",
            post(routes::pack3_schedules::run_schedule_now),
        )
        .route(
            "/api/v1/collections",
            get(routes::pack3_collections::list_collections)
                .post(routes::pack3_collections::create_collection),
        )
        .route(
            "/api/v1/collections/{id}",
            axum::routing::put(routes::pack3_collections::update_collection)
                .delete(routes::pack3_collections::delete_collection),
        )
        .route(
            "/api/v1/mcp/servers",
            get(routes::pack3_mcp::list_servers).post(routes::pack3_mcp::create_server),
        )
        .route(
            "/api/v1/mcp/servers/{id}",
            axum::routing::put(routes::pack3_mcp::update_server)
                .delete(routes::pack3_mcp::delete_server),
        )
        .route(
            "/api/v1/mcp/servers/{id}/test",
            post(routes::pack3_mcp::test_server),
        )
        .route(
            "/api/v1/mcp/tools/list",
            post(routes::pack3_mcp::list_tools),
        )
        .route(
            "/api/v1/mcp/call",
            post(routes::pack3_mcp::call_tool).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/v1/tools/openapi/import",
            post(routes::pack3_openapi::import_openapi)
                .layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/api/v1/tools/openapi",
            get(routes::pack3_openapi::list_openapi_tools),
        )
        .route(
            "/api/v1/tools/openapi/{name}",
            axum::routing::delete(routes::pack3_openapi::delete_openapi_tool),
        )
        .route(
            "/api/v1/tools/openapi/call",
            post(routes::pack3_openapi::call_openapi_tool),
        )
        .route(
            "/api/v1/tools/run_code",
            post(routes::pack3_sandbox::run_code).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/openai/v1/audio/transcriptions",
            post(routes::pack3_audio::transcriptions)
                .layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
        )
        .route(
            "/openai/v1/audio/speech",
            post(routes::pack3_audio::speech).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/api/v1/tools/web_search",
            post(routes::webui_search::web_search).layer(middleware::from_fn_with_state(
                routes::webui_search::WebSearchRateLimiter::new(),
                routes::webui_search::web_search_rate_limit_middleware,
            )),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .with_state(state.clone());

    let public = Router::new()
        .route("/healthz", get(routes::health::healthz))
        .route("/ready", get(routes::health::ready))
        .route("/live", get(routes::health::live))
        .route(
            "/api/v1/shares/public/{token}",
            get(routes::webui_shares::get_public_share).layer(middleware::from_fn_with_state(
                routes::webui_shares::PublicShareRateLimiter::new(),
                routes::webui_shares::public_share_rate_limit_middleware,
            )),
        )
        .route(
            "/api/v1/shares/public/{token}/comments",
            post(routes::webui_shares::post_public_share_comment)
                .layer(DefaultBodyLimit::max(16 * 1024))
                .layer(middleware::from_fn_with_state(
                    routes::webui_shares::PublicShareRateLimiter::new(),
                    routes::webui_shares::public_share_rate_limit_middleware,
                )),
        );

    let internal = Router::new()
        .route(
            "/internal/sessions/put",
            post(routes::internal_sessions::put_session),
        )
        .route(
            "/internal/sessions/lookup",
            post(routes::internal_sessions::lookup_session),
        )
        .route(
            "/internal/sessions/delete",
            post(routes::internal_sessions::delete_session),
        )
        .route(
            "/internal/oidc/session",
            post(routes::internal_sessions::oidc_session),
        )
        .route(
            "/internal/passkeys/put",
            post(routes::internal_passkeys::put_passkey),
        )
        .route(
            "/internal/passkeys/get",
            post(routes::internal_passkeys::get_passkey),
        )
        .route(
            "/internal/passkeys/list",
            post(routes::internal_passkeys::list_passkeys),
        )
        .route(
            "/internal/passkeys/touch",
            post(routes::internal_passkeys::touch_passkey),
        )
        .route(
            "/internal/passkeys/delete",
            post(routes::internal_passkeys::delete_passkey),
        )
        .layer(DefaultBodyLimit::max(256 * 1024))
        .with_state(state.clone());

    public
        .merge(protected)
        .merge(internal)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(pairs: &[(&str, &str)]) -> ChatGuardConfig {
        ChatGuardConfig::from_lookup(|key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_string())
        })
    }

    #[test]
    fn non_stream_timeout_zero_falls_back_to_default_90s() {
        assert_eq!(
            parse(&[("COWABUNGA_NON_STREAM_TIMEOUT_SECS", "0")]).non_stream_timeout,
            Duration::from_secs(90)
        );
        assert_eq!(
            parse(&[
                ("COWABUNGA_NON_STREAM_TIMEOUT_SECS", "0"),
                ("COWABUNGA_NON_STREAM_TIMEOUT_MS", "0")
            ])
            .non_stream_timeout,
            Duration::from_secs(90)
        );
        assert_eq!(
            parse(&[
                ("COWABUNGA_NON_STREAM_TIMEOUT_SECS", "0"),
                ("COWABUNGA_NON_STREAM_TIMEOUT_MS", "250")
            ])
            .non_stream_timeout,
            Duration::from_millis(250)
        );
        assert_eq!(
            parse(&[("COWABUNGA_NON_STREAM_TIMEOUT_SECS", "15")]).non_stream_timeout,
            Duration::from_secs(15)
        );
        assert_eq!(parse(&[]).non_stream_timeout, Duration::from_secs(90));
    }
}
