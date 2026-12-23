//! Inference-aware routing, circuit breaking, and model concurrency queues.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::OwnedSemaphorePermit;

use crate::backend::{Backend, OpenAiCompatBackend};
use crate::pack3_runtime::HttpModelTarget;
use crate::types::chat::ChatMessage;

const MAX_PREFIX_ENTRIES: usize = 4096;
const PREFIX_TTL_MS: i64 = 10 * 60 * 1000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> i64 {
    crate::otel::now_unix_ms()
}

fn valid_model_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 200
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn valid_replica_url(s: &str) -> bool {
    (s.starts_with("http://") || s.starts_with("https://"))
        && s.len() <= 500
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
        && s.split_once("://")
            .map(|(_, rest)| !rest.is_empty() && !rest.starts_with('/'))
            .unwrap_or(false)
}

fn normalize_base_url(s: &str) -> String {
    s.trim_end_matches('/').to_string()
}

pub fn parse_fallback_chains(raw: &str) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for entry in raw.split(';') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((src, dsts)) = entry.split_once('=') else {
            continue;
        };
        let src = src.trim();
        if !valid_model_name(src) {
            continue;
        }
        let list = out.entry(src.to_string()).or_default();
        for cand in dsts.split(',') {
            let cand = cand.trim();
            if !valid_model_name(cand) || cand == src || list.contains(&cand.to_string()) {
                continue;
            }
            if list.len() < 8 {
                list.push(cand.to_string());
            }
        }
    }
    out.retain(|_, v| !v.is_empty());
    out
}

pub fn parse_model_concurrency_limits(raw: &str) -> HashMap<String, usize> {
    let mut out = HashMap::new();
    for entry in raw.split(';') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((k, v)) = entry.split_once('=') else {
            continue;
        };
        let k = k.trim();
        if !valid_model_name(k) {
            continue;
        }
        if let Ok(n) = v.trim().parse::<usize>() {
            if (1..=1024).contains(&n) {
                out.insert(k.to_string(), n);
            }
        }
    }
    out
}

pub fn parse_model_replicas(raw: &str) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for entry in raw.split(';') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((k, urls)) = entry.split_once('=') else {
            continue;
        };
        let k = k.trim();
        if !valid_model_name(k) {
            continue;
        }
        let list = out.entry(k.to_string()).or_default();
        for u in urls.split('|') {
            let u = u.trim();
            if valid_replica_url(u) {
                let norm = normalize_base_url(u);
                if !list.contains(&norm) {
                    list.push(norm);
                }
            }
        }
    }
    out.retain(|_, v| !v.is_empty());
    out
}

fn hash16(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    hex::encode(digest)[..16].to_string()
}

pub fn prompt_prefix_hashes(model: &str, messages: &[ChatMessage]) -> Vec<String> {
    let mut hashes: Vec<String> = Vec::new();
    let mut push_hash = |h: String| {
        if !hashes.contains(&h) {
            hashes.push(h);
        }
    };

    let anchor = messages
        .iter()
        .find(|m| m.role == "system" || m.role == "developer")
        .or_else(|| messages.iter().find(|m| m.role == "user"));
    if let Some(m) = anchor {
        let text = m.content_as_string();
        if text.chars().count() >= 32 {
            let prefix: String = text.chars().take(1024).collect();
            push_hash(hash16(&format!("anchor:{model}:{prefix}")));
        }
    }

    let max_i = messages.len().min(8);
    if max_i >= 2 {
        let mut cumulative = String::new();
        for (idx, m) in messages.iter().take(max_i).enumerate() {
            cumulative.push_str(&m.role);
            cumulative.push_str(": ");
            cumulative.push_str(&m.content_as_string());
            cumulative.push('\n');
            let pos = idx + 1;
            if matches!(pos, 2 | 4 | 8) && cumulative.chars().count() >= 64 {
                push_hash(hash16(&format!("cum:{model}:{cumulative}")));
            }
        }
    }
    hashes
}

pub fn prefix_hashes_for_parts(model: &str, parts: &[String]) -> Vec<String> {
    let mut hashes: Vec<String> = Vec::new();
    let mut push_hash = |h: String| {
        if !hashes.contains(&h) {
            hashes.push(h);
        }
    };
    if let Some(first) = parts.first() {
        if first.chars().count() >= 32 {
            let prefix: String = first.chars().take(1024).collect();
            push_hash(hash16(&format!("anchor:{model}:{prefix}")));
        }
    }
    let max_i = parts.len().min(8);
    if max_i >= 2 {
        let mut cumulative = String::new();
        for (idx, p) in parts.iter().take(max_i).enumerate() {
            cumulative.push_str(p);
            cumulative.push('\n');
            let pos = idx + 1;
            if matches!(pos, 2 | 4 | 8) && cumulative.chars().count() >= 64 {
                push_hash(hash16(&format!("cum:{model}:{cumulative}")));
            }
        }
    }
    hashes
}

struct ModelQueue {
    sem: Arc<tokio::sync::Semaphore>,
    limit: usize,
    timeout_ms: u64,
    active: AtomicUsize,
    waiting: AtomicUsize,
}

#[derive(Debug, Clone)]
pub struct QueueTimeoutError {
    pub model: String,
    pub timeout_ms: u64,
}

impl fmt::Display for QueueTimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "model concurrency queue timed out for {} after {}ms",
            self.model, self.timeout_ms
        )
    }
}

impl std::error::Error for QueueTimeoutError {}

pub struct QueuePermitGuard {
    _permit: Option<OwnedSemaphorePermit>,
    queue: Arc<ModelQueue>,
    queue_ms: f64,
}

impl QueuePermitGuard {
    pub fn queue_ms(&self) -> f64 {
        self.queue_ms
    }
}

impl Drop for QueuePermitGuard {
    fn drop(&mut self) {
        self.queue.active.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CircuitKind {
    Closed,
    Open,
    HalfOpen,
}

struct CircuitEntry {
    kind: CircuitKind,
    consecutive_failures: u32,
    open_until_ms: i64,
    half_open_probe_in_flight: bool,
}

impl Default for CircuitEntry {
    fn default() -> Self {
        Self {
            kind: CircuitKind::Closed,
            consecutive_failures: 0,
            open_until_ms: 0,
            half_open_probe_in_flight: false,
        }
    }
}

struct RouterConfig {
    default_limit: usize,
    default_queue_timeout_ms: u64,
    limits: HashMap<String, usize>,
    cb_threshold: u32,
    cb_cooldown_ms: i64,
}

pub struct InFlightGuard {
    in_flight: Arc<Mutex<HashMap<String, usize>>>,
    model_in_flight: Arc<Mutex<HashMap<String, usize>>>,
    backend_key: String,
    model: String,
}

impl InFlightGuard {
    pub fn new(state: &RouterState, model: &str, backend_key: &str) -> Self {
        {
            let mut m = lock(&state.in_flight);
            *m.entry(backend_key.to_string()).or_insert(0) += 1;
        }
        {
            let mut m = lock(&state.model_in_flight);
            *m.entry(model.to_string()).or_insert(0) += 1;
        }
        Self {
            in_flight: Arc::clone(&state.in_flight),
            model_in_flight: Arc::clone(&state.model_in_flight),
            backend_key: backend_key.to_string(),
            model: model.to_string(),
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut m = lock(&self.in_flight);
        if let Some(v) = m.get_mut(&self.backend_key) {
            *v = v.saturating_sub(1);
        }
        drop(m);
        let mut m = lock(&self.model_in_flight);
        if let Some(v) = m.get_mut(&self.model) {
            *v = v.saturating_sub(1);
        }
    }
}

pub struct RouterState {
    config: Mutex<RouterConfig>,
    queues: Mutex<HashMap<String, Arc<ModelQueue>>>,
    cb: Mutex<HashMap<String, CircuitEntry>>,
    prefix_map: Mutex<HashMap<String, (String, i64)>>,
    in_flight: Arc<Mutex<HashMap<String, usize>>>,
    model_in_flight: Arc<Mutex<HashMap<String, usize>>>,
    model_replica_cache: Mutex<HashMap<String, Vec<String>>>,
    backends: Mutex<HashMap<String, Arc<dyn Backend>>>,
    fallbacks: Mutex<HashMap<String, Vec<String>>>,
    model_replicas: Mutex<HashMap<String, Vec<String>>>,
}

impl Default for RouterState {
    fn default() -> Self {
        let default_limit = env::var("COWABUNGA_MODEL_CONCURRENCY_DEFAULT")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|n| (1..=1024).contains(n))
            .unwrap_or(32);
        let default_queue_timeout_ms = env::var("COWABUNGA_MODEL_QUEUE_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|ms| (100..=120_000).contains(ms))
            .unwrap_or(30_000);
        let limits = env::var("COWABUNGA_MODEL_CONCURRENCY")
            .ok()
            .map(|s| parse_model_concurrency_limits(&s))
            .unwrap_or_default();
        let cb_threshold = env::var("COWABUNGA_CB_FAILURE_THRESHOLD")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|n| (1..=100).contains(n))
            .unwrap_or(3);
        let cb_cooldown_ms = env::var("COWABUNGA_CB_COOLDOWN_MS")
            .ok()
            .and_then(|v| v.trim().parse::<i64>().ok())
            .map(|ms| ms.max(100))
            .or_else(|| {
                env::var("COWABUNGA_CB_COOLDOWN_SECS")
                    .ok()
                    .and_then(|v| v.trim().parse::<i64>().ok())
                    .map(|s| s.max(1) * 1000)
            })
            .unwrap_or(30_000);
        let fallbacks = env::var("COWABUNGA_MODEL_FALLBACKS")
            .ok()
            .map(|s| parse_fallback_chains(&s))
            .unwrap_or_default();
        let model_replicas = env::var("COWABUNGA_MODEL_REPLICAS")
            .ok()
            .map(|s| parse_model_replicas(&s))
            .unwrap_or_default();

        Self {
            config: Mutex::new(RouterConfig {
                default_limit,
                default_queue_timeout_ms,
                limits,
                cb_threshold,
                cb_cooldown_ms,
            }),
            queues: Mutex::new(HashMap::new()),
            cb: Mutex::new(HashMap::new()),
            prefix_map: Mutex::new(HashMap::new()),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            model_in_flight: Arc::new(Mutex::new(HashMap::new())),
            model_replica_cache: Mutex::new(HashMap::new()),
            backends: Mutex::new(HashMap::new()),
            fallbacks: Mutex::new(fallbacks),
            model_replicas: Mutex::new(model_replicas),
        }
    }
}

impl RouterState {
    pub fn new() -> Self {
        Self::default()
    }

    fn queue_entry(&self, model: &str) -> Arc<ModelQueue> {
        if let Some(q) = lock(&self.queues).get(model).cloned() {
            return q;
        }
        let (limit, timeout_ms) = {
            let cfg = lock(&self.config);
            (
                cfg.limits
                    .get(model)
                    .copied()
                    .unwrap_or(cfg.default_limit)
                    .max(1),
                cfg.default_queue_timeout_ms,
            )
        };
        let entry = Arc::new(ModelQueue {
            sem: Arc::new(tokio::sync::Semaphore::new(limit)),
            limit,
            timeout_ms,
            active: AtomicUsize::new(0),
            waiting: AtomicUsize::new(0),
        });
        let mut map = lock(&self.queues);
        map.entry(model.to_string())
            .or_insert_with(|| Arc::clone(&entry));
        map.get(model).cloned().unwrap_or(entry)
    }

    pub fn configure_model_queue(&self, model: &str, limit: usize, queue_timeout_ms: u64) {
        let limit = limit.max(1);
        let timeout_ms = queue_timeout_ms.clamp(10, 600_000);
        let entry = Arc::new(ModelQueue {
            sem: Arc::new(tokio::sync::Semaphore::new(limit)),
            limit,
            timeout_ms,
            active: AtomicUsize::new(0),
            waiting: AtomicUsize::new(0),
        });
        lock(&self.queues).insert(model.to_string(), entry);
    }

    pub async fn acquire_queue(
        &self,
        model: &str,
        timeout_ms: Option<u64>,
    ) -> Result<QueuePermitGuard, QueueTimeoutError> {
        let q = self.queue_entry(model);
        let wait_ms = timeout_ms.unwrap_or(q.timeout_ms).max(1);
        q.waiting.fetch_add(1, Ordering::Relaxed);
        let start = std::time::Instant::now();
        let res = tokio::time::timeout(
            std::time::Duration::from_millis(wait_ms),
            q.sem.clone().acquire_owned(),
        )
        .await;
        q.waiting.fetch_sub(1, Ordering::Relaxed);
        match res {
            Ok(Ok(permit)) => {
                let queue_ms = start.elapsed().as_secs_f64() * 1000.0;
                q.active.fetch_add(1, Ordering::Relaxed);
                Ok(QueuePermitGuard {
                    _permit: Some(permit),
                    queue: q,
                    queue_ms,
                })
            }
            Ok(Err(_)) | Err(_) => Err(QueueTimeoutError {
                model: model.to_string(),
                timeout_ms: wait_ms,
            }),
        }
    }

    pub fn configure_circuit_breaker(&self, failure_threshold: u32, cooldown_ms: i64) {
        let mut cfg = lock(&self.config);
        cfg.cb_threshold = failure_threshold.clamp(1, 100);
        cfg.cb_cooldown_ms = cooldown_ms.max(100);
    }

    pub fn circuit_acquire(&self, backend_key: &str) -> bool {
        let mut map = lock(&self.cb);
        let entry = map.entry(backend_key.to_string()).or_default();
        match entry.kind {
            CircuitKind::Closed => true,
            CircuitKind::Open => {
                if now_ms() >= entry.open_until_ms {
                    entry.kind = CircuitKind::HalfOpen;
                    entry.half_open_probe_in_flight = true;
                    true
                } else {
                    false
                }
            }
            CircuitKind::HalfOpen => {
                if !entry.half_open_probe_in_flight {
                    entry.half_open_probe_in_flight = true;
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn circuit_available(&self, backend_key: &str) -> bool {
        let map = lock(&self.cb);
        let Some(entry) = map.get(backend_key) else {
            return true;
        };
        match entry.kind {
            CircuitKind::Closed => true,
            CircuitKind::Open => now_ms() >= entry.open_until_ms,
            CircuitKind::HalfOpen => !entry.half_open_probe_in_flight,
        }
    }

    pub fn circuit_success(&self, backend_key: &str) {
        let mut map = lock(&self.cb);
        map.insert(
            backend_key.to_string(),
            CircuitEntry {
                kind: CircuitKind::Closed,
                consecutive_failures: 0,
                open_until_ms: 0,
                half_open_probe_in_flight: false,
            },
        );
    }

    pub fn circuit_failure(&self, backend_key: &str, retryable: bool) {
        if !retryable {
            self.circuit_success(backend_key);
            return;
        }
        let threshold = lock(&self.config).cb_threshold;
        let cooldown_ms = lock(&self.config).cb_cooldown_ms;
        let mut map = lock(&self.cb);
        let entry = map.entry(backend_key.to_string()).or_default();
        entry.half_open_probe_in_flight = false;
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        if entry.kind == CircuitKind::HalfOpen || entry.consecutive_failures >= threshold {
            entry.kind = CircuitKind::Open;
            entry.open_until_ms = now_ms().saturating_add(cooldown_ms);
        }
    }

    pub fn record_prefix_hashes(&self, model: &str, prefix_hashes: &[String], base_url: &str) {
        if prefix_hashes.is_empty() {
            return;
        }
        let now = now_ms();
        let mut map = lock(&self.prefix_map);
        map.retain(|_, (_, ts)| now.saturating_sub(*ts) <= PREFIX_TTL_MS);
        if map.len() >= MAX_PREFIX_ENTRIES {
            let mut entries: Vec<(String, i64)> =
                map.iter().map(|(k, (_, ts))| (k.clone(), *ts)).collect();
            entries.sort_by_key(|(_, ts)| *ts);
            let to_remove = map.len().saturating_sub(MAX_PREFIX_ENTRIES - 1);
            for (k, _) in entries.into_iter().take(to_remove) {
                map.remove(&k);
            }
        }
        for h in prefix_hashes {
            let key = if h.contains(':') && h.starts_with(&format!("{model}:")) {
                h.clone()
            } else {
                format!("{model}:{h}")
            };
            map.insert(key, (base_url.to_string(), now));
        }
    }

    pub fn order_replicas(
        &self,
        model: &str,
        replicas: &[String],
        prefix_hashes: &[String],
    ) -> Vec<(String, String)> {
        if replicas.is_empty() {
            return Vec::new();
        }
        lock(&self.model_replica_cache).insert(model.to_string(), replicas.to_vec());
        let mut raw_scores: Vec<(usize, usize, String)> = Vec::new();
        {
            let prefix_map = lock(&self.prefix_map);
            let in_flight = lock(&self.in_flight);
            for url in replicas {
                let mut score = 0usize;
                for h in prefix_hashes {
                    let key = if h.starts_with(&format!("{model}:")) {
                        h.clone()
                    } else {
                        format!("{model}:{h}")
                    };
                    if let Some((bound_url, _)) = prefix_map.get(&key) {
                        if bound_url == url {
                            score += 1;
                        }
                    }
                }
                let flight = in_flight.get(url).copied().unwrap_or(0);
                raw_scores.push((score, flight, url.clone()));
            }
        }
        let mut scored: Vec<(bool, Reverse<usize>, usize, usize, String, bool)> = raw_scores
            .into_iter()
            .enumerate()
            .map(|(idx, (score, flight, url))| {
                let has_prefix = score > 0;
                (false, Reverse(score), flight, idx, url, has_prefix)
            })
            .collect();
        for item in &mut scored {
            item.0 = !self.circuit_available(&item.4);
        }
        scored.sort_by(|a, b| (a.0, a.1, a.2, a.3).cmp(&(b.0, b.1, b.2, b.3)));
        scored
            .into_iter()
            .map(|(circuit_open, _, _, _, url, has_prefix)| {
                let reason = if has_prefix && !circuit_open {
                    "prefix_affinity"
                } else {
                    "least_inflight"
                };
                (url, reason.to_string())
            })
            .collect()
    }

    pub fn pick_replica(
        &self,
        model: &str,
        replicas: &[String],
        prefix_hashes: &[String],
    ) -> Option<(String, String)> {
        self.order_replicas(model, replicas, prefix_hashes)
            .into_iter()
            .next()
    }

    pub fn replica_urls_for(&self, model: &str, targets: &[HttpModelTarget]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push_url = |raw: &str| {
            let u = raw.trim();
            if valid_replica_url(u) {
                let norm = normalize_base_url(u);
                if !out.contains(&norm) {
                    out.push(norm);
                }
            }
        };
        if let Some(urls) = lock(&self.model_replicas).get(model).cloned() {
            for u in urls {
                push_url(&u);
            }
        }
        for t in targets.iter().filter(|t| t.public_name == model) {
            for part in t.base_url.split('|') {
                push_url(part);
            }
        }
        if !out.is_empty() {
            lock(&self.model_replica_cache).insert(model.to_string(), out.clone());
        }
        out
    }

    pub fn upstream_model_for(&self, model: &str, targets: &[HttpModelTarget]) -> String {
        targets
            .iter()
            .find(|t| t.public_name == model)
            .map(|t| t.upstream_model.clone())
            .unwrap_or_else(|| model.to_string())
    }

    pub fn backend_for_replica(&self, base_url: &str, upstream_model: &str) -> Arc<dyn Backend> {
        let key = format!("{base_url}\u{1f}{upstream_model}");
        if let Some(b) = lock(&self.backends).get(&key).cloned() {
            return b;
        }
        let b: Arc<dyn Backend> = Arc::new(OpenAiCompatBackend::new(
            base_url.to_string(),
            upstream_model.to_string(),
            None,
        ));
        let mut map = lock(&self.backends);
        map.entry(key).or_insert_with(|| Arc::clone(&b)).clone()
    }

    pub fn fallbacks_for(&self, model: &str) -> Vec<String> {
        lock(&self.fallbacks)
            .get(model)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_fallback_chain_for_test(&self, model: &str, fallbacks: Vec<String>) {
        let mut clean: Vec<String> = Vec::new();
        for f in fallbacks {
            let f = f.trim().to_string();
            if valid_model_name(&f) && f != model && !clean.contains(&f) && clean.len() < 8 {
                clean.push(f);
            }
        }
        if clean.is_empty() {
            lock(&self.fallbacks).remove(model);
        } else {
            lock(&self.fallbacks).insert(model.to_string(), clean);
        }
    }

    fn model_circuit_summary(&self, model: &str) -> (&'static str, u32, i64) {
        let urls: Vec<String> = lock(&self.model_replica_cache)
            .get(model)
            .cloned()
            .unwrap_or_default();
        let cb = lock(&self.cb);
        let mut entries: Vec<(CircuitKind, u32, i64)> = Vec::new();
        if let Some(e) = cb.get(model) {
            entries.push((e.kind, e.consecutive_failures, e.open_until_ms));
        } else {
            for u in &urls {
                if let Some(e) = cb.get(u) {
                    entries.push((e.kind, e.consecutive_failures, e.open_until_ms));
                }
            }
        }
        if entries.is_empty() {
            return ("closed", 0, 0);
        }
        let now = now_ms();
        for (kind, cfail, open_until) in &entries {
            let s = match kind {
                CircuitKind::Closed => "closed",
                CircuitKind::Open => {
                    if now >= *open_until {
                        "half_open"
                    } else {
                        "open"
                    }
                }
                CircuitKind::HalfOpen => "half_open",
            };
            if s != "closed" {
                return (s, *cfail, *open_until);
            }
        }
        let first = &entries[0];
        ("closed", first.1, first.2)
    }

    pub fn snapshot_json(&self) -> Value {
        let now = now_ms();
        let mut keys: HashSet<String> = HashSet::new();
        let mut q_stats: HashMap<String, (usize, usize, usize, u64)> = HashMap::new();
        {
            let queues = lock(&self.queues);
            for (k, q) in queues.iter() {
                keys.insert(k.clone());
                q_stats.insert(
                    k.clone(),
                    (
                        q.limit,
                        q.active.load(Ordering::Relaxed),
                        q.waiting.load(Ordering::Relaxed),
                        q.timeout_ms,
                    ),
                );
            }
        }
        let (cfg_limit, cfg_timeout, cfg_limits) = {
            let cfg = lock(&self.config);
            (
                cfg.default_limit,
                cfg.default_queue_timeout_ms,
                cfg.limits.clone(),
            )
        };
        keys.extend(cfg_limits.keys().cloned());
        {
            let cb = lock(&self.cb);
            keys.extend(cb.keys().cloned());
        }
        let replica_keys: Vec<String> = lock(&self.model_replicas).keys().cloned().collect();
        keys.extend(replica_keys);
        let cache_keys: Vec<String> = lock(&self.model_replica_cache).keys().cloned().collect();
        keys.extend(cache_keys);
        let model_in_flight: HashMap<String, usize> = lock(&self.model_in_flight).clone();
        let prefix_map_snapshot: HashMap<String, (String, i64)> = lock(&self.prefix_map).clone();

        let mut models = serde_json::Map::new();
        let mut sorted_keys: Vec<String> = keys.into_iter().collect();
        sorted_keys.sort();
        for model in sorted_keys {
            let (limit, active, waiting, timeout_ms) = q_stats.get(&model).copied().unwrap_or((
                cfg_limits.get(&model).copied().unwrap_or(cfg_limit),
                0,
                0,
                cfg_timeout,
            ));
            let inflight = model_in_flight.get(&model).copied().unwrap_or(0);
            let (cstate, cfail, open_until) = self.model_circuit_summary(&model);
            let open_until = if now >= open_until { 0 } else { open_until };
            let prefix_entries = prefix_map_snapshot
                .keys()
                .filter(|k| k.starts_with(&format!("{model}:")))
                .count();

            models.insert(
                model,
                json!({
                    "queueActive": active,
                    "queueWaiting": waiting,
                    "limit": limit,
                    "queueTimeoutMs": timeout_ms,
                    "inFlight": inflight,
                    "circuitState": cstate,
                    "consecutiveFailures": cfail,
                    "openUntilMs": open_until,
                    "prefixCacheEntries": prefix_entries,
                }),
            );
        }

        json!({
            "models": Value::Object(models),
            "totalPrefixEntries": prefix_map_snapshot.len(),
        })
    }
}
