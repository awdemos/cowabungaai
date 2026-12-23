//! Pack 3 admin overview and per-key daily quota endpoints.

use std::collections::HashMap;
use std::env;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    Json,
    extract::{Extension, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error, not_found_error};
use crate::state::AppState;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn env_i64(name: &str, fallback: i64) -> i64 {
    env::var(name)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(fallback)
}

fn extract_upstream_ids(val: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(arr) = val.get("data").and_then(Value::as_array) {
        for m in arr {
            if let Some(id) = m.get("id").and_then(Value::as_str) {
                out.push(Value::String(id.to_string()));
            }
            if out.len() >= 20 {
                return out;
            }
        }
    }
    if out.is_empty() {
        if let Some(arr) = val.get("models").and_then(Value::as_array) {
            for m in arr {
                if let Some(id) = m
                    .get("id")
                    .and_then(Value::as_str)
                    .or_else(|| m.get("name").and_then(Value::as_str))
                {
                    out.push(Value::String(id.to_string()));
                }
                if out.len() >= 20 {
                    break;
                }
            }
        }
    }
    out
}

pub async fn overview(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    if !auth.is_admin {
        return error_response(
            StatusCode::FORBIDDEN,
            "permission_error",
            "Admin role required",
            Some(json!("admin_required")),
        );
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default();

    let targets = state.pack3.http_model_targets.clone();
    let sidecars_cfg = state.pack3.sidecars.clone();
    let slots_cfg = state.pack3.backend_slots.clone();

    let models_probe = async {
        let futs: Vec<_> = targets
            .into_iter()
            .map(|t| {
                let client = client.clone();
                async move {
                    let url = format!("{}/models", t.base_url.trim_end_matches('/'));
                    let start = Instant::now();
                    let result = client
                        .get(&url)
                        .timeout(Duration::from_secs(3))
                        .send()
                        .await;
                    let latency_ms = start.elapsed().as_millis() as u64;
                    match result {
                        Ok(resp) => {
                            let status = resp.status().as_u16();
                            let ok = status >= 200 && status < 300;
                            let body_val = resp.json::<Value>().await.ok();
                            let upstream_ids = body_val
                                .as_ref()
                                .map(extract_upstream_ids)
                                .unwrap_or_default();
                            json!({
                                "id": t.public_name,
                                "upstreamModel": t.upstream_model,
                                "baseUrl": t.base_url,
                                "ok": ok,
                                "latencyMs": latency_ms,
                                "upstreamIds": upstream_ids,
                                "status": status,
                            })
                        }
                        Err(_) => json!({
                            "id": t.public_name,
                            "upstreamModel": t.upstream_model,
                            "baseUrl": t.base_url,
                            "ok": false,
                            "latencyMs": latency_ms,
                            "upstreamIds": [],
                            "status": 0,
                        }),
                    }
                }
            })
            .collect();
        futures::future::join_all(futs).await
    };

    let sidecars_probe = async {
        let probes = vec![
            (
                "embeddings",
                format!(
                    "{}/health",
                    sidecars_cfg.embeddings_base.trim_end_matches('/')
                ),
                sidecars_cfg.embeddings_base.clone(),
            ),
            (
                "stt",
                format!("{}/", sidecars_cfg.stt_base.trim_end_matches('/')),
                sidecars_cfg.stt_base.clone(),
            ),
            (
                "tts",
                format!("{}/health", sidecars_cfg.tts_base.trim_end_matches('/')),
                sidecars_cfg.tts_base.clone(),
            ),
            (
                "sandbox",
                format!("{}/health", sidecars_cfg.sandbox_base.trim_end_matches('/')),
                sidecars_cfg.sandbox_base.clone(),
            ),
            (
                "search",
                format!("{}/", sidecars_cfg.search_base.trim_end_matches('/')),
                sidecars_cfg.search_base.clone(),
            ),
        ];
        let futs: Vec<_> = probes
            .into_iter()
            .map(|(name, url, base)| {
                let client = client.clone();
                async move {
                    let start = Instant::now();
                    let result = client
                        .get(&url)
                        .timeout(Duration::from_millis(2500))
                        .send()
                        .await;
                    let latency_ms = start.elapsed().as_millis() as u64;
                    let (ok, status) = match result {
                        Ok(resp) => (resp.status().as_u16() < 500, resp.status().as_u16()),
                        Err(_) => (false, 0),
                    };
                    (
                        name,
                        json!({
                            "baseUrl": base,
                            "ok": ok,
                            "latencyMs": latency_ms,
                            "status": status,
                        }),
                    )
                }
            })
            .collect();
        futures::future::join_all(futs).await
    };

    let slots_probe = async {
        let futs: Vec<_> = slots_cfg
            .into_iter()
            .map(|(name, url)| {
                let client = client.clone();
                async move {
                    let start = Instant::now();
                    let result = client
                        .get(&url)
                        .timeout(Duration::from_millis(2500))
                        .send()
                        .await;
                    let latency_ms = start.elapsed().as_millis() as u64;
                    let (ok, status) = match result {
                        Ok(resp) => (resp.status().as_u16() < 500, resp.status().as_u16()),
                        Err(_) => (false, 0),
                    };
                    json!({
                        "name": name,
                        "url": url,
                        "ok": ok,
                        "latencyMs": latency_ms,
                        "status": status,
                    })
                }
            })
            .collect();
        futures::future::join_all(futs).await
    };

    let lb_probe = async {
        let raw_base = env::var("COWABUNGA_MODEL_BASE_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8330".to_string());
        let root = raw_base
            .trim_end_matches('/')
            .strip_suffix("/v1")
            .unwrap_or(raw_base.trim_end_matches('/'))
            .trim_end_matches('/');
        let health_url = format!("{root}/health");
        let start = Instant::now();
        let result = client
            .get(&health_url)
            .timeout(Duration::from_secs(2))
            .send()
            .await;
        let latency_ms = start.elapsed().as_millis() as u64;
        let (ok, status) = match result {
            Ok(resp) => (resp.status().is_success(), resp.status().as_u16()),
            Err(_) => (false, 0),
        };
        json!({
            "url": health_url,
            "ok": ok,
            "status": status,
            "latencyMs": latency_ms,
        })
    };

    let storage_fut = async {
        let keys_res = state.storage.list_api_keys(&auth.user_id).await;
        let usage_res = state.storage.get_api_usage_today(&auth.user_id).await;
        let quotas_res = state.storage.list_api_key_quotas(&auth.user_id).await;
        (keys_res, usage_res, quotas_res)
    };

    let (models, sidecar_entries, slots, lb, (keys_res, usage_res, quotas_res)) = tokio::join!(
        models_probe,
        sidecars_probe,
        slots_probe,
        lb_probe,
        storage_fut
    );

    let sidecars: serde_json::Map<String, Value> = sidecar_entries
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();

    let keys: Vec<Value> = match keys_res {
        Ok(list) => list
            .into_iter()
            .map(|k| {
                json!({
                    "id": k.id,
                    "name": k.name,
                    "is_active": k.is_active,
                    "created_at": k.created_at,
                })
            })
            .collect(),
        Err(err) => {
            tracing::warn!(error = %err, "admin overview list_api_keys failed");
            Vec::new()
        }
    };

    let mut usage_today: HashMap<String, Value> = HashMap::new();
    if let Ok(rows) = usage_res {
        for r in rows {
            usage_today.insert(
                r.key_id,
                json!({
                    "requests": r.requests,
                    "promptTokens": r.prompt_tokens,
                    "completionTokens": r.completion_tokens,
                }),
            );
        }
    }

    let quotas: Vec<Value> = match quotas_res {
        Ok(list) => list
            .into_iter()
            .map(|q| {
                json!({
                    "keyId": q.key_id,
                    "dailyRequests": q.daily_requests,
                    "dailyTokens": q.daily_tokens,
                })
            })
            .collect(),
        Err(err) => {
            tracing::warn!(error = %err, "admin overview list_api_key_quotas failed");
            Vec::new()
        }
    };

    let recent_errors: Vec<Value> = {
        let buf = state.pack3.errors.lock().unwrap_or_else(|e| e.into_inner());
        buf.iter().rev().take(100).cloned().collect()
    };

    let config = json!({
        "streamConcurrencyLimit": env_i64("COWABUNGA_STREAM_CONCURRENCY_LIMIT", 4),
        "chatConcurrencyLimit": env_i64("COWABUNGA_CHAT_CONCURRENCY_LIMIT", 8),
        "chatRateLimit": env_i64("COWABUNGA_CHAT_RATE_LIMIT", 120),
        "contextWindowDefault": state.pack3.default_context_window,
    });

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "checkedAt": now_ms(),
            "models": models,
            "sidecars": Value::Object(sidecars),
            "lb": lb,
            "slots": slots,
            "usageToday": usage_today,
            "quotas": quotas,
            "keys": keys,
            "recentErrors": recent_errors,
            "config": config,
        })),
    )
        .into_response()
}

pub async fn set_quota(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if !auth.is_admin {
        return error_response(
            StatusCode::FORBIDDEN,
            "permission_error",
            "Admin role required",
            Some(json!("admin_required")),
        );
    }
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    let Some(key_id) = body
        .get("keyId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 200)
    else {
        return invalid_request_error("keyId is required");
    };

    let dr = match body.get("dailyRequests") {
        None | Some(Value::Null) => 0,
        Some(v) => match v.as_i64() {
            Some(n) if (0..=10_000_000).contains(&n) => n,
            _ => {
                return invalid_request_error(
                    "dailyRequests must be an integer between 0 and 10000000",
                );
            }
        },
    };
    let dt = match body.get("dailyTokens") {
        None | Some(Value::Null) => 0,
        Some(v) => match v.as_i64() {
            Some(n) if (0..=10_000_000_000i64).contains(&n) => n,
            _ => {
                return invalid_request_error(
                    "dailyTokens must be an integer between 0 and 10000000000",
                );
            }
        },
    };

    match state
        .storage
        .set_api_key_quota(&auth.user_id, key_id, dr, dt)
        .await
    {
        Ok(true) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Ok(false) => not_found_error("API key was not found"),
        Err(err) => {
            tracing::warn!(error = %err, "set_api_key_quota failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to set quota",
                None,
            )
        }
    }
}
