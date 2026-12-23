//! Shared trace context and request telemetry types.

use std::sync::Arc;

use cowabunga_db::Storage;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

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

#[derive(Default)]
pub struct SpanHub {
    _private: (),
}

impl SpanHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_background(&self, _storage: Arc<dyn Storage>) {}

    pub fn record(&self, _storage: Arc<dyn Storage>, _ev: RequestTelemetry) {}

    pub fn spans_for_trace(&self, _trace_id: &str) -> Vec<serde_json::Value> {
        Vec::new()
    }
}

pub fn estimate_cost_usd(_model: &str, _prompt_tokens: i64, _completion_tokens: i64) -> f64 {
    0.0
}
