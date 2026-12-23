//! Shared trace context, in-memory span/metric hub, cost table, and OTLP export.

use std::collections::{HashMap, VecDeque};
use std::env;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use cowabunga_db::Storage;
use cowabunga_db::storage::ApiRequestMetricRow;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

const PENDING_CAP: usize = 8192;
const RECENT_METRICS_CAP: usize = 10_000;
const RECENT_SPANS_CAP: usize = 10_000;
const OTLP_CHUNK_SIZE: usize = 512;
const OTLP_TIMEOUT_SECS: u64 = 5;

tokio::task_local! {
    pub static CURRENT_TRACEPARENT: String;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceContext {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
}

fn is_nonzero_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit()) && !s.bytes().all(|b| b == b'0')
}

fn is_hex_len(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl TraceContext {
    pub fn from_traceparent(header: Option<&str>) -> Self {
        if let Some(raw) = header.map(str::trim) {
            let parts: Vec<&str> = raw.split('-').collect();
            if parts.len() == 4
                && parts[0].len() == 2
                && parts[0].chars().all(|c| c.is_ascii_hexdigit())
                && is_nonzero_hex(parts[1], 32)
                && is_nonzero_hex(parts[2], 16)
            {
                return Self {
                    trace_id: parts[1].to_ascii_lowercase(),
                    span_id: new_span_id(),
                    parent_span_id: Some(parts[2].to_ascii_lowercase()),
                };
            }
        }
        Self::new_root()
    }

    pub fn new_root() -> Self {
        Self {
            trace_id: Uuid::new_v4().simple().to_string(),
            span_id: new_span_id(),
            parent_span_id: None,
        }
    }

    pub fn to_traceparent(&self) -> String {
        format!("00-{}-{}-01", self.trace_id, self.span_id)
    }
}

pub fn new_span_id() -> String {
    Uuid::new_v4().simple().to_string()[..16].to_string()
}

pub fn now_unix_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestTelemetry {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub user_id: String,
    pub key_id: String,
    pub model: String,
    pub backend: String,
    pub stream: bool,
    pub status_code: i64,
    pub ttft_ms: Option<f64>,
    pub total_ms: f64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub tokens_per_sec: Option<f64>,
    pub cost_usd: f64,
    pub queue_ms: Option<f64>,
    pub route_reason: String,
    pub created_at: i64,
}

struct SpanHubInner {
    pending: Mutex<Vec<RequestTelemetry>>,
    recent_metrics: Mutex<VecDeque<RequestTelemetry>>,
    recent_spans: Mutex<VecDeque<Value>>,
    dropped_count: AtomicU64,
    background_started: AtomicBool,
    otlp_endpoint: Mutex<Option<String>>,
    otlp_service_name: String,
    otlp_headers: Vec<(String, String)>,
    http_client: reqwest::Client,
}

/// In-memory trace ring buffer and bounded metric queue with periodic DB/OTLP flush.
#[derive(Clone)]
pub struct SpanHub {
    inner: Arc<SpanHubInner>,
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_otlp_endpoint_from_env() -> Option<String> {
    if let Some(raw) = non_empty_env("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT") {
        return Some(raw);
    }
    non_empty_env("OTEL_EXPORTER_OTLP_ENDPOINT")
        .map(|base| format!("{}/v1/traces", base.trim_end_matches('/')))
}

fn parse_otlp_headers(raw: Option<String>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(raw) = raw else { return out };
    for entry in raw.split(',') {
        if let Some((k, v)) = entry.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if !k.is_empty() && !v.is_empty() {
                out.push((k.to_string(), v.to_string()));
            }
        }
    }
    out
}

impl Default for SpanHub {
    fn default() -> Self {
        let service_name =
            non_empty_env("OTEL_SERVICE_NAME").unwrap_or_else(|| "cowabunga-api".to_string());
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(OTLP_TIMEOUT_SECS))
            .build()
            .unwrap_or_default();
        Self {
            inner: Arc::new(SpanHubInner {
                pending: Mutex::new(Vec::new()),
                recent_metrics: Mutex::new(VecDeque::new()),
                recent_spans: Mutex::new(VecDeque::new()),
                dropped_count: AtomicU64::new(0),
                background_started: AtomicBool::new(false),
                otlp_endpoint: Mutex::new(resolve_otlp_endpoint_from_env()),
                otlp_service_name: service_name,
                otlp_headers: parse_otlp_headers(env::var("OTEL_EXPORTER_OTLP_HEADERS").ok()),
                http_client,
            }),
        }
    }
}

fn start_ms_of(t: &RequestTelemetry) -> i64 {
    t.created_at - (t.total_ms.max(0.0).round() as i64)
}

fn span_json_of(ev: &RequestTelemetry) -> Value {
    json!({
        "traceId": ev.trace_id,
        "spanId": ev.span_id,
        "parentSpanId": ev.parent_span_id,
        "name": "api.chat_completion",
        "kind": "server",
        "startMs": start_ms_of(ev),
        "durationMs": ev.total_ms,
        "attributes": {
            "model": ev.model,
            "backend": ev.backend,
            "stream": ev.stream,
            "statusCode": ev.status_code,
            "ttftMs": ev.ttft_ms.filter(|v| v.is_finite()),
            "promptTokens": ev.prompt_tokens,
            "completionTokens": ev.completion_tokens,
            "tokensPerSec": ev.tokens_per_sec.filter(|v| v.is_finite()),
            "costUsd": if ev.cost_usd.is_finite() { ev.cost_usd } else { 0.0 },
            "queueMs": ev.queue_ms.filter(|v| v.is_finite()),
            "routeReason": ev.route_reason,
            "keyId": ev.key_id,
        }
    })
}

fn clean_text(s: &str, max_len: usize) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(max_len)
        .collect();
    if cleaned.trim().is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

fn clean_nonneg(v: f64) -> f64 {
    if v.is_finite() && v >= 0.0 { v } else { 0.0 }
}

fn clean_nonneg_opt(v: Option<f64>) -> Option<f64> {
    v.and_then(|x| {
        if x.is_finite() && x >= 0.0 {
            Some(x)
        } else {
            None
        }
    })
}

fn to_metric_row(ev: &RequestTelemetry) -> ApiRequestMetricRow {
    ApiRequestMetricRow {
        trace_id: ev.trace_id.to_ascii_lowercase(),
        span_id: ev.span_id.to_ascii_lowercase(),
        user_id: clean_text(&ev.user_id, 120),
        key_id: clean_text(&ev.key_id, 80),
        model: clean_text(&ev.model, 200),
        backend: clean_text(&ev.backend, 200),
        stream: ev.stream,
        status_code: ev.status_code,
        ttft_ms: clean_nonneg_opt(ev.ttft_ms),
        total_ms: clean_nonneg(ev.total_ms),
        prompt_tokens: ev.prompt_tokens.max(0),
        completion_tokens: ev.completion_tokens.max(0),
        tokens_per_sec: clean_nonneg_opt(ev.tokens_per_sec),
        cost_usd: clean_nonneg(ev.cost_usd),
        queue_ms: clean_nonneg_opt(ev.queue_ms),
        route_reason: clean_text(&ev.route_reason, 300),
        created_at: ev.created_at,
    }
}

impl SpanHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_background(&self, storage: Arc<dyn Storage>) {
        if self.inner.background_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let hub = self.clone();
        tokio::task::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(3)).await;
                let _ = hub.flush_once(storage.clone()).await;
            }
        });
    }

    pub fn record(&self, _storage: Arc<dyn Storage>, ev: RequestTelemetry) {
        let span = span_json_of(&ev);
        {
            let mut spans = lock_unpoisoned(&self.inner.recent_spans);
            while spans.len() >= RECENT_SPANS_CAP {
                spans.pop_front();
            }
            spans.push_back(span);
        }
        {
            let mut metrics = lock_unpoisoned(&self.inner.recent_metrics);
            while metrics.len() >= RECENT_METRICS_CAP {
                metrics.pop_front();
            }
            metrics.push_back(ev.clone());
        }
        {
            let mut pending = lock_unpoisoned(&self.inner.pending);
            if pending.len() >= PENDING_CAP {
                let excess = pending.len() + 1 - PENDING_CAP;
                pending.drain(..excess);
                self.inner
                    .dropped_count
                    .fetch_add(excess as u64, Ordering::Relaxed);
            }
            pending.push(ev);
        }
    }

    pub fn spans_for_trace(&self, trace_id: &str) -> Vec<Value> {
        let spans = lock_unpoisoned(&self.inner.recent_spans);
        let mut out: Vec<Value> = spans
            .iter()
            .filter(|s| s.get("traceId").and_then(Value::as_str) == Some(trace_id))
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            let ka = a.get("startMs").and_then(Value::as_i64).unwrap_or(0);
            let kb = b.get("startMs").and_then(Value::as_i64).unwrap_or(0);
            let sa = a.get("spanId").and_then(Value::as_str).unwrap_or("");
            let sb = b.get("spanId").and_then(Value::as_str).unwrap_or("");
            ka.cmp(&kb).then_with(|| sa.cmp(sb))
        });
        out
    }

    pub fn recent_metrics_since(&self, since_ms: i64) -> Vec<RequestTelemetry> {
        let metrics = lock_unpoisoned(&self.inner.recent_metrics);
        metrics
            .iter()
            .filter(|m| m.created_at >= since_ms)
            .cloned()
            .collect()
    }

    pub fn set_otlp_endpoint_for_test(&self, endpoint: Option<String>) {
        let cleaned = endpoint
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        *lock_unpoisoned(&self.inner.otlp_endpoint) = cleaned;
    }

    pub fn otlp_enabled(&self) -> bool {
        lock_unpoisoned(&self.inner.otlp_endpoint)
            .as_ref()
            .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn dropped_count(&self) -> u64 {
        self.inner.dropped_count.load(Ordering::Relaxed)
    }

    fn build_payload(&self, batch: &[RequestTelemetry]) -> Value {
        build_otlp_payload(&self.inner.otlp_service_name, batch)
    }

    async fn export_otlp(&self, batch: &[RequestTelemetry]) {
        if batch.is_empty() {
            return;
        }
        let endpoint = lock_unpoisoned(&self.inner.otlp_endpoint)
            .clone()
            .filter(|s| !s.trim().is_empty());
        let Some(endpoint) = endpoint else { return };

        for chunk in batch.chunks(OTLP_CHUNK_SIZE) {
            let payload = self.build_payload(chunk);
            let mut req = self.inner.http_client.post(&endpoint).json(&payload);
            for (k, v) in &self.inner.otlp_headers {
                if let (Ok(name), Ok(val)) = (
                    reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                    reqwest::header::HeaderValue::from_str(v),
                ) {
                    req = req.header(name, val);
                }
            }
            let send = async move { req.send().await };
            match tokio::time::timeout(Duration::from_secs(OTLP_TIMEOUT_SECS), send).await {
                Ok(Ok(resp)) => {
                    if !resp.status().is_success() {
                        tracing::warn!(
                            status = %resp.status(),
                            "OTLP traces export returned non-success status"
                        );
                    }
                }
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "OTLP traces export failed");
                }
                Err(_) => {
                    tracing::warn!("OTLP traces export timed out");
                }
            }
        }
    }

    pub async fn flush_once(&self, storage: Arc<dyn Storage>) -> usize {
        let batch = {
            let mut pending = lock_unpoisoned(&self.inner.pending);
            std::mem::take(&mut *pending)
        };
        if batch.is_empty() {
            return 0;
        }

        let mut inserted = 0usize;
        for ev in &batch {
            if !is_hex_len(&ev.trace_id, 32) || !is_hex_len(&ev.span_id, 16) {
                continue;
            }
            let row = to_metric_row(ev);
            match storage.insert_api_request_metric(row).await {
                Ok(()) => inserted += 1,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to persist api request metric");
                }
            }
        }

        self.export_otlp(&batch).await;
        inserted
    }
}

pub fn otlp_span_json(t: &RequestTelemetry) -> Value {
    let mut attrs = vec![
        json!({"key": "gen_ai.request.model", "value": {"stringValue": t.model}}),
        json!({"key": "cowabunga.backend", "value": {"stringValue": t.backend}}),
        json!({"key": "http.response.status_code", "value": {"intValue": t.status_code.to_string()}}),
        json!({"key": "gen_ai.usage.prompt_tokens", "value": {"intValue": t.prompt_tokens.to_string()}}),
        json!({"key": "gen_ai.usage.completion_tokens", "value": {"intValue": t.completion_tokens.to_string()}}),
        json!({"key": "cowabunga.cost_usd", "value": {"doubleValue": if t.cost_usd.is_finite() { t.cost_usd } else { 0.0 }}}),
        json!({"key": "cowabunga.route_reason", "value": {"stringValue": t.route_reason}}),
    ];
    if let Some(ttft) = t.ttft_ms.filter(|v| v.is_finite()) {
        attrs.push(json!({"key": "cowabunga.ttft_ms", "value": {"doubleValue": ttft}}));
    }
    if let Some(tps) = t.tokens_per_sec.filter(|v| v.is_finite()) {
        attrs.push(json!({"key": "cowabunga.tokens_per_sec", "value": {"doubleValue": tps}}));
    }
    if let Some(q) = t.queue_ms.filter(|v| v.is_finite()) {
        attrs.push(json!({"key": "cowabunga.queue_ms", "value": {"doubleValue": q}}));
    }

    let mut span = json!({
        "traceId": t.trace_id,
        "spanId": t.span_id,
        "name": "chat.completion",
        "kind": 2,
        "startTimeUnixNano": (start_ms_of(t).max(0) as u64 * 1_000_000).to_string(),
        "endTimeUnixNano": (t.created_at.max(0) as u64 * 1_000_000).to_string(),
        "attributes": attrs,
        "status": if t.status_code >= 200 && t.status_code < 400 {
            json!({"code": 1})
        } else {
            json!({"code": 2, "message": format!("HTTP {}", t.status_code)})
        },
    });
    if let Some(parent) = t.parent_span_id.as_ref().filter(|p| !p.trim().is_empty()) {
        span["parentSpanId"] = Value::String(parent.clone());
    }
    span
}

pub fn build_otlp_payload(service_name: &str, batch: &[RequestTelemetry]) -> Value {
    let spans: Vec<Value> = batch.iter().map(otlp_span_json).collect();
    json!({
        "resourceSpans": [
            {
                "resource": {
                    "attributes": [
                        {"key": "service.name", "value": {"stringValue": service_name}}
                    ]
                },
                "scopeSpans": [
                    {
                        "scope": {"name": "cowabunga-api", "version": "0.1.0"},
                        "spans": spans
                    }
                ]
            }
        ]
    })
}

pub fn parse_price_table(raw: &str) -> HashMap<String, (f64, f64)> {
    let mut out = HashMap::new();
    for entry in raw.split([';', ',']) {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((model, pair)) = entry.split_once('=') else {
            continue;
        };
        let model = model.trim();
        let Some((in_s, out_s)) = pair.split_once(':') else {
            continue;
        };
        let (Ok(p_in), Ok(p_out)) = (in_s.trim().parse::<f64>(), out_s.trim().parse::<f64>())
        else {
            continue;
        };
        let valid = |v: f64| v.is_finite() && (0.0..=1_000_000.0).contains(&v);
        if !model.is_empty() && valid(p_in) && valid(p_out) {
            out.insert(model.to_string(), (p_in, p_out));
        }
    }
    out
}

pub fn cost_for_prices(
    model: &str,
    prompt_tokens: i64,
    completion_tokens: i64,
    prices: &HashMap<String, (f64, f64)>,
) -> f64 {
    let (p_in, p_out) = prices
        .get(model)
        .or_else(|| prices.get("*"))
        .copied()
        .unwrap_or((0.0, 0.0));
    let c = (prompt_tokens.max(0) as f64 * p_in + completion_tokens.max(0) as f64 * p_out)
        / 1_000_000.0;
    (c * 1e8).round() / 1e8
}

pub fn estimate_cost_usd(model: &str, prompt_tokens: i64, completion_tokens: i64) -> f64 {
    static PRICES: OnceLock<HashMap<String, (f64, f64)>> = OnceLock::new();
    let prices = PRICES
        .get_or_init(|| parse_price_table(&env::var("COWABUNGA_MODEL_PRICES").unwrap_or_default()));
    cost_for_prices(model, prompt_tokens, completion_tokens, prices)
}
