//! Shared runtime state for Pack 3: SSE event fanout, error ring buffer,
//! model metadata, backend slot targets, and sidecar URLs.

use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::broadcast;

const EVENT_CHANNEL_CAPACITY: usize = 1024;
const MAX_ERROR_ENTRIES: usize = 200;

#[derive(Debug, Clone)]
pub struct HttpModelTarget {
    pub public_name: String,
    pub base_url: String,
    pub upstream_model: String,
}

#[derive(Debug, Clone)]
pub struct SidecarConfig {
    pub embeddings_base: String,
    pub stt_base: String,
    pub tts_base: String,
    pub sandbox_base: String,
    pub search_base: String,
}

pub struct Pack3Runtime {
    pub events: broadcast::Sender<Value>,
    pub errors: Mutex<VecDeque<Value>>,
    pub model_contexts: HashMap<String, usize>,
    pub vision_models: HashSet<String>,
    pub http_model_targets: Vec<HttpModelTarget>,
    pub backend_slots: Vec<(String, String)>,
    pub sidecars: SidecarConfig,
    pub default_context_window: usize,
    pub internal_session_secret: String,
    pub telemetry: Arc<crate::otel::SpanHub>,
    pub router_state: Arc<crate::routing::RouterState>,
    pub runs: Arc<crate::run_manager::RunManager>,
}

fn env_string(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

pub fn parse_name_value_pairs(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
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

impl Pack3Runtime {
    pub fn from_env(default_context_window: usize) -> Self {
        let (tx, _rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);

        let mut model_contexts = HashMap::new();
        if let Ok(raw) = env::var("COWABUNGA_MODEL_CONTEXTS") {
            for (name, val) in parse_name_value_pairs(&raw) {
                if let Ok(n) = val.parse::<usize>() {
                    if (1024..=2_097_152).contains(&n) {
                        model_contexts.insert(name, n);
                    }
                }
            }
        }

        let mut vision_models = HashSet::new();
        if let Ok(raw) = env::var("COWABUNGA_VISION_MODELS") {
            for part in raw.split(',') {
                let part = part.trim();
                if !part.is_empty() {
                    vision_models.insert(part.to_string());
                }
            }
        }

        let mut http_model_targets: Vec<HttpModelTarget> = Vec::new();
        if let Ok(raw) = env::var("COWABUNGA_HTTP_MODELS") {
            for (name, rest) in parse_name_value_pairs(&raw) {
                let (base_url, upstream) = match rest.rsplit_once('@') {
                    Some((b, u)) if b.starts_with("http") && !u.contains('/') && !u.is_empty() => {
                        (b.to_string(), u.to_string())
                    }
                    _ => (rest.clone(), name.clone()),
                };
                if (base_url.starts_with("http://") || base_url.starts_with("https://"))
                    && !http_model_targets.iter().any(|t| t.public_name == name)
                {
                    http_model_targets.push(HttpModelTarget {
                        public_name: name,
                        base_url,
                        upstream_model: upstream,
                    });
                }
            }
        }

        let primary_model = env_string("COWABUNGA_MODEL", "ThinkingCap-Qwen4-35B-A3B-Q4_K_M");
        let has_grpc = env::var("COWABUNGA_GRPC_MODELS")
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let primary_base = env::var("COWABUNGA_MODEL_BASE_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if has_grpc {
                    None
                } else {
                    Some("http://127.0.0.1:8330/v1".to_string())
                }
            });
        if let Some(base) = primary_base {
            if !http_model_targets
                .iter()
                .any(|t| t.public_name == primary_model)
            {
                let upstream = env_string("COWABUNGA_UPSTREAM_MODEL", &primary_model);
                http_model_targets.insert(
                    0,
                    HttpModelTarget {
                        public_name: primary_model,
                        base_url: base,
                        upstream_model: upstream,
                    },
                );
            }
        }

        let backend_slots = env::var("COWABUNGA_BACKEND_SLOTS")
            .ok()
            .map(|raw| parse_name_value_pairs(&raw))
            .unwrap_or_default();

        let search_base = env_string("COWABUNGA_SEARCH_BASE_URL", "http://127.0.0.1:18080");

        Self {
            events: tx,
            errors: Mutex::new(VecDeque::new()),
            model_contexts,
            vision_models,
            http_model_targets,
            backend_slots,
            sidecars: SidecarConfig {
                embeddings_base: env_string(
                    "COWABUNGA_EMBEDDINGS_BASE_URL",
                    "http://127.0.0.1:8341",
                ),
                stt_base: env_string("COWABUNGA_STT_BASE_URL", "http://127.0.0.1:8343"),
                tts_base: env_string("COWABUNGA_TTS_BASE_URL", "http://127.0.0.1:8344"),
                sandbox_base: env_string("COWABUNGA_SANDBOX_BASE_URL", "http://127.0.0.1:8342"),
                search_base,
            },
            default_context_window,
            internal_session_secret: env_string("COWABUNGA_INTERNAL_SESSION_SECRET", ""),
            telemetry: Arc::new(crate::otel::SpanHub::default()),
            router_state: Arc::new(crate::routing::RouterState::default()),
            runs: Arc::new(crate::run_manager::RunManager::default()),
        }
    }

    pub fn emit(&self, user_id: &str, kind: &str, data: Value) {
        let payload = json!({
            "type": kind,
            "userId": user_id,
            "at": chrono::Utc::now().timestamp_millis(),
            "data": data,
        });
        let _ = self.events.send(payload);
    }

    pub fn push_error(&self, model: &str, status: u16, message: &str) {
        let clean_msg: String = message
            .chars()
            .filter(|c| !c.is_control() || *c == ' ')
            .take(300)
            .collect();
        let entry = json!({
            "at": chrono::Utc::now().timestamp_millis(),
            "model": model.chars().take(120).collect::<String>(),
            "status": status,
            "message": clean_msg,
        });
        let mut buf = self.errors.lock().unwrap_or_else(|e| e.into_inner());
        if buf.len() >= MAX_ERROR_ENTRIES {
            buf.pop_front();
        }
        buf.push_back(entry);
    }

    pub fn model_context(&self, model: &str) -> usize {
        self.model_contexts
            .get(model)
            .copied()
            .unwrap_or(self.default_context_window)
    }

    pub fn is_vision(&self, model: &str) -> bool {
        self.vision_models.contains(model)
    }
}

impl Default for Pack3Runtime {
    fn default() -> Self {
        Self::from_env(262_144)
    }
}
