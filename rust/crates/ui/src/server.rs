//! Axum server, session authentication, and hardened API proxy for the WebUI.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::env;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{ConnectInfo, DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::Engine as _;
use futures::{StreamExt, stream::unfold};
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use leptos::prelude::*;
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

use crate::app::App;

pub const SESSION_COOKIE: &str = "cb_session";
pub const SESSION_TTL_SECS: u64 = 24 * 60 * 60;
pub const MAX_SESSIONS: usize = 50_000;
pub const DEFAULT_CONTEXT_WINDOW: usize = 262_144;
const MAX_LOGIN_BODY: usize = 16 * 1024;
const MAX_CHAT_BODY: usize = 24 * 1024 * 1024;
const MAX_SYNC_BODY: usize = 4 * 1024 * 1024;
const MAX_SHARE_CREATE_BODY: usize = 3 * 1024 * 1024;
const MAX_FILE_UPLOAD_BODY: usize = 2 * 1024 * 1024;
const MAX_RAG_BODY: usize = 32 * 1024;
const MAX_WEB_SEARCH_BODY: usize = 8 * 1024;
const MAX_PROXY_RESP_BODY: usize = 16 * 1024 * 1024;
const MAX_ERROR_BODY: usize = 64 * 1024;
const MAX_MODELS_BODY: usize = 2 * 1024 * 1024;
const MAX_RESTORE_BODY: usize = 24 * 1024 * 1024;
const MAX_OPENAPI_IMPORT_BODY: usize = 4 * 1024 * 1024;
const MAX_TRANSCRIPTION_BODY: usize = 24 * 1024 * 1024;
const MAX_SPEECH_BODY: usize = 64 * 1024;

#[derive(Clone)]
pub struct Session {
    pub api_key: String,
    pub expires_at: tokio::time::Instant,
}

pub struct AppCfg {
    pub api_base: String,
    pub default_model: String,
    pub client: reqwest::Client,
    pub sessions: Mutex<HashMap<String, Session>>,
    pub sems: Mutex<HashMap<String, Arc<Semaphore>>>,
    pub global_sem: Arc<Semaphore>,
    pub per_caller_concurrency: usize,
    pub allowed_hosts: Vec<String>,
    pub rate_buckets: Mutex<HashMap<String, Vec<tokio::time::Instant>>>,
    pub login_rate_limit: usize,
    pub chat_rate_limit: usize,
    pub rate_window: Duration,
    pub login_timeout: Duration,
    pub models_timeout: Duration,
    pub chat_header_timeout: Duration,
    pub stream_idle_timeout: Duration,
    pub stream_max_duration: Duration,
    pub max_messages: usize,
    pub max_message_chars: usize,
    pub max_total_chars: usize,
    pub max_tokens_cap: i64,
    pub default_max_tokens: i64,
    pub max_sessions: usize,
    pub max_sessions_per_key: usize,
    pub max_rate_buckets: usize,
    pub login_sem: Arc<Semaphore>,
    pub login_queue_timeout: Duration,
    pub trusted_proxies: Vec<CidrBlock>,
    pub context_window: usize,
    pub rate_ops: AtomicUsize,
    pub internal_session_secret: Option<String>,
    pub oidc: Option<OidcConfig>,
    pub oidc_pending: Mutex<HashMap<String, PendingOidc>>,
    pub oidc_discovery_cache: Mutex<HashMap<String, (tokio::time::Instant, Value)>>,
    pub oidc_jwks_cache: Mutex<HashMap<String, (tokio::time::Instant, Value)>>,
    pub oidc_client: reqwest::Client,
}

impl AppCfg {
    pub fn new(api_base: String, default_model: String) -> Self {
        let internal_session_secret = env::var("COWABUNGA_INTERNAL_SESSION_SECRET")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let oidc = OidcConfig::from_env(internal_session_secret.is_some());
        Self {
            api_base: api_base.trim_end_matches('/').to_string(),
            default_model,
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .build()
                .expect("failed to build HTTP client"),
            sessions: Mutex::new(HashMap::new()),
            sems: Mutex::new(HashMap::new()),
            global_sem: Arc::new(Semaphore::new(8)),
            per_caller_concurrency: 6,
            allowed_hosts: default_allowed_hosts("127.0.0.1"),
            rate_buckets: Mutex::new(HashMap::new()),
            login_rate_limit: 15,
            chat_rate_limit: 90,
            rate_window: Duration::from_secs(60),
            login_timeout: Duration::from_secs(10),
            models_timeout: Duration::from_secs(15),
            chat_header_timeout: Duration::from_secs(120),
            stream_idle_timeout: Duration::from_secs(60),
            stream_max_duration: Duration::from_secs(15 * 60),
            max_messages: 100,
            max_message_chars: 32_000,
            max_total_chars: 128_000,
            max_tokens_cap: 32_768,
            default_max_tokens: 4_096,
            max_sessions: MAX_SESSIONS,
            max_sessions_per_key: 32,
            max_rate_buckets: 10_000,
            login_sem: Arc::new(Semaphore::new(16)),
            login_queue_timeout: Duration::from_secs(2),
            trusted_proxies: Vec::new(),
            context_window: DEFAULT_CONTEXT_WINDOW,
            rate_ops: AtomicUsize::new(0),
            internal_session_secret,
            oidc,
            oidc_pending: Mutex::new(HashMap::new()),
            oidc_discovery_cache: Mutex::new(HashMap::new()),
            oidc_jwks_cache: Mutex::new(HashMap::new()),
            oidc_client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(4))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    pub fn from_env() -> Self {
        let api_base = env::var("COWABUNGA_API_BASE_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
        let default_model = env::var("DEFAULT_MODEL")
            .unwrap_or_else(|_| "ThinkingCap-Qwen4-35B-A3B-Q4_K_M".to_string());
        let bind_addr =
            env::var("COWABUNGA_UI_BIND").unwrap_or_else(|_| "127.0.0.1:3000".to_string());
        let mut cfg = Self::new(api_base, default_model);
        let bind_host = bind_host_name(&bind_addr);
        let mut allowed = default_allowed_hosts(&bind_host);
        if let Ok(extra) = env::var("COWABUNGA_UI_ALLOWED_HOSTS") {
            for item in extra.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let h = strip_host_port(item).to_ascii_lowercase();
                if !h.is_empty() && !allowed.contains(&h) {
                    allowed.push(h);
                }
            }
        }
        cfg.allowed_hosts = allowed;
        if let Ok(tp) = env::var("COWABUNGA_UI_TRUSTED_PROXIES") {
            cfg.trusted_proxies = parse_cidr_list(&tp);
        }
        if let Some(rl) = env::var("COWABUNGA_UI_CHAT_RATE_LIMIT")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| *v > 0)
        {
            cfg.chat_rate_limit = rl;
        }
        cfg.context_window = env::var("COWABUNGA_UI_CONTEXT_WINDOW")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| *v >= 4_096 && *v <= 2_000_000)
            .unwrap_or(DEFAULT_CONTEXT_WINDOW);
        cfg
    }
}

#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub redirect_url: Option<String>,
    pub provider_name: String,
    pub admin_emails: Vec<String>,
    pub token_auth_method: String,
}

impl OidcConfig {
    pub fn from_env(internal_secret_present: bool) -> Option<Self> {
        Self::from_lookup(internal_secret_present, |k| env::var(k).ok())
    }

    pub fn from_lookup<F>(internal_secret_present: bool, get: F) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let clean_opt = |key: &str| {
            get(key)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let issuer_raw = clean_opt("OIDC_ISSUER_URL");
        if !internal_secret_present {
            if issuer_raw.is_some() {
                tracing::warn!(
                    "OIDC_ISSUER_URL set but COWABUNGA_INTERNAL_SESSION_SECRET missing; OIDC login disabled"
                );
            }
            return None;
        }
        let issuer_trimmed = issuer_raw?;
        if !valid_oidc_issuer(&issuer_trimmed) {
            tracing::warn!("OIDC_ISSUER_URL is not a valid OIDC issuer URL; OIDC login disabled");
            return None;
        }
        let issuer = issuer_trimmed.trim_end_matches('/').to_string();
        let Some(client_id) = clean_opt("OIDC_CLIENT_ID") else {
            tracing::warn!("OIDC_ISSUER_URL set but OIDC_CLIENT_ID missing; OIDC login disabled");
            return None;
        };
        if client_id.len() > 200 || client_id.chars().any(char::is_control) {
            tracing::warn!("OIDC_CLIENT_ID invalid; OIDC login disabled");
            return None;
        }
        let client_secret = clean_opt("OIDC_CLIENT_SECRET");
        let redirect_url = match clean_opt("OIDC_REDIRECT_URL") {
            Some(u) if valid_redirect_url(&u) => Some(u),
            Some(_) => {
                tracing::warn!("OIDC_REDIRECT_URL invalid; OIDC login disabled");
                return None;
            }
            None => None,
        };
        let provider_name = clean_opt("OIDC_PROVIDER_NAME")
            .filter(|s| s.chars().count() <= 60 && !s.chars().any(char::is_control))
            .unwrap_or_else(|| "Single Sign-On".to_string());
        let admin_emails = get("OIDC_ADMIN_EMAILS")
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase)
                    .take(50)
                    .collect()
            })
            .unwrap_or_default();
        let token_auth_method = clean_opt("OIDC_TOKEN_AUTH_METHOD")
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| s == "post" || s == "basic")
            .unwrap_or_else(|| "basic".to_string());
        Some(Self {
            issuer,
            client_id,
            client_secret,
            redirect_url,
            provider_name,
            admin_emails,
            token_auth_method,
        })
    }
}

#[derive(Debug, Clone)]
pub struct PendingOidc {
    pub nonce: String,
    pub verifier: String,
    pub redirect_uri: String,
    pub expected_iss: String,
    pub expires_at: tokio::time::Instant,
}

pub fn valid_oidc_issuer(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.len() > 500 || trimmed.chars().any(char::is_control) {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    if url.query().is_some() || url.fragment().is_some() {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if url.host_str().is_none() {
        return false;
    }
    valid_oidc_scheme_host(&url)
}

fn valid_oidc_scheme_host(url: &reqwest::Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => matches!(
            url.host_str(),
            Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
        ),
        _ => false,
    }
}

fn valid_oidc_endpoint(s: &str) -> bool {
    if s.is_empty() || s.len() > 1000 || s.chars().any(char::is_control) {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(s) else {
        return false;
    };
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if url.host_str().is_none() {
        return false;
    }
    valid_oidc_scheme_host(&url)
}

fn valid_redirect_url(s: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(s) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

pub fn audience_contains(aud: &Value, client_id: &str) -> bool {
    if let Some(s) = aud.as_str() {
        return s == client_id;
    }
    if let Some(arr) = aud.as_array() {
        return arr.iter().any(|v| v.as_str() == Some(client_id));
    }
    false
}

pub fn b64url_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s.trim())
        .ok()
}

fn hex_to_bytes(h: &str) -> Vec<u8> {
    let bytes = h.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i + 1 < bytes.len() {
        let hi = hex_val(bytes[i]).unwrap_or(0);
        let lo = hex_val(bytes[i + 1]).unwrap_or(0);
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

pub fn s256_challenge(verifier: &str) -> String {
    b64url_encode(&hex_to_bytes(&sha256_hex(verifier.as_bytes())))
}

fn random_hex_64() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

pub(crate) fn is_forwarded_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase().starts_with("https"))
        .unwrap_or(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CidrBlock {
    network: u128,
    prefix: u8,
    is_v6: bool,
}

impl CidrBlock {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        let (ip_part, prefix_part) = match s.split_once('/') {
            Some((ip, p)) => (ip, Some(p)),
            None => (s, None),
        };
        let ip: IpAddr = ip_part.trim().parse().ok()?;
        let (net_u128, max_prefix, is_v6) = match ip {
            IpAddr::V4(v4) => (u32::from(v4) as u128, 32u8, false),
            IpAddr::V6(v6) => (u128::from(v6), 128u8, true),
        };
        let prefix = match prefix_part {
            None => max_prefix,
            Some(p) => p.trim().parse::<u8>().ok()?,
        };
        if prefix > max_prefix {
            return None;
        }
        let network = if is_v6 {
            let mask = if prefix == 0 {
                0u128
            } else {
                (!0u128) << (128 - prefix)
            };
            net_u128 & mask
        } else {
            let mask = if prefix == 0 {
                0u128
            } else {
                ((1u128 << 32) - 1) ^ ((1u128 << (32 - prefix)) - 1)
            };
            net_u128 & mask
        };
        Some(Self {
            network,
            prefix,
            is_v6,
        })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) if !self.is_v6 => {
                let val = u32::from(v4);
                let m = if self.prefix == 0 {
                    0u32
                } else {
                    !0u32 << (32 - self.prefix)
                };
                (val & m) == u32::try_from(self.network).unwrap_or(0)
            }
            IpAddr::V6(v6) if self.is_v6 => {
                let val = u128::from(v6);
                let m = if self.prefix == 0 {
                    0u128
                } else {
                    (!0u128) << (128 - self.prefix)
                };
                (val & m) == self.network
            }
            _ => false,
        }
    }
}

pub fn parse_cidr_list(raw: &str) -> Vec<CidrBlock> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(CidrBlock::parse)
        .collect()
}

pub fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{:08x}", word));
    }
    out
}

pub fn insert_session_bounded(
    map: &mut HashMap<String, Session>,
    token: String,
    session: Session,
    max_sessions: usize,
) {
    insert_session_bounded_at(
        map,
        token,
        session,
        max_sessions,
        tokio::time::Instant::now(),
    );
}

fn insert_session_bounded_at(
    map: &mut HashMap<String, Session>,
    token: String,
    session: Session,
    max_sessions: usize,
    now: tokio::time::Instant,
) {
    let cap = max_sessions.max(1);
    map.retain(|_, s| s.expires_at > now);
    if map.len() >= cap {
        let excess = map.len() + 1 - cap;
        let mut entries: Vec<(String, tokio::time::Instant)> =
            map.iter().map(|(k, s)| (k.clone(), s.expires_at)).collect();
        entries.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        for (k, _) in entries.into_iter().take(excess) {
            map.remove(&k);
        }
    }
    map.insert(token, session);
}

pub fn prune_key_sessions(map: &mut HashMap<String, Session>, api_key: &str, max_per_key: usize) {
    let keep = max_per_key.saturating_sub(1);
    let mut matching: Vec<(String, tokio::time::Instant)> = map
        .iter()
        .filter(|(_, s)| s.api_key == api_key)
        .map(|(k, s)| (k.clone(), s.expires_at))
        .collect();
    if matching.len() <= keep {
        return;
    }
    // Keep newest-expiry sessions; remove oldest-expiry entries.
    matching.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    for (k, _) in matching.into_iter().skip(keep) {
        map.remove(&k);
    }
}

fn is_trusted_peer(ip: IpAddr, trusted: &[CidrBlock]) -> bool {
    trusted.iter().any(|c| c.contains(ip))
}

pub fn resolve_client_ip(
    peer_ip: IpAddr,
    headers: &HeaderMap,
    trusted_proxies: &[CidrBlock],
) -> IpAddr {
    if !is_trusted_peer(peer_ip, trusted_proxies) {
        return peer_ip;
    }
    let mut chain: Vec<IpAddr> = Vec::new();
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        for part in xff
            .split(',')
            .rev()
            .take(32)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            if let Ok(ip) = part.trim().parse::<IpAddr>() {
                chain.push(ip);
            }
        }
    }
    if chain.is_empty() {
        if let Some(fwd) = headers.get("forwarded").and_then(|v| v.to_str().ok()) {
            for element in fwd
                .split(',')
                .rev()
                .take(32)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                for param in element.split(';') {
                    let kv: Vec<&str> = param.trim().splitn(2, '=').collect();
                    if kv.len() == 2 && kv[0].eq_ignore_ascii_case("for") {
                        let raw = kv[1].trim().trim_matches('"');
                        let ip_str = if let Some(rest) = raw.strip_prefix('[') {
                            rest.split(']').next().unwrap_or("")
                        } else {
                            raw.split(':').next().unwrap_or("")
                        };
                        if let Ok(ip) = ip_str.parse::<IpAddr>() {
                            chain.push(ip);
                        }
                    }
                }
            }
        }
    }
    let mut candidate = peer_ip;
    for hop in chain.into_iter().rev() {
        candidate = hop;
        if !is_trusted_peer(candidate, trusted_proxies) {
            break;
        }
    }
    candidate
}

fn default_allowed_hosts(bind_host: &str) -> Vec<String> {
    let mut out = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    let bh = bind_host.to_ascii_lowercase();
    if !out.contains(&bh) && bh != "0.0.0.0" {
        out.push(bh);
    }
    out
}

fn bind_host_name(bind_addr: &str) -> String {
    strip_host_port(bind_addr).to_ascii_lowercase()
}

fn strip_host_port(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return rest[..end].to_string();
        }
        return s.to_string();
    }
    match s.rsplit_once(':') {
        Some((h, port)) if !h.contains(':') && port.chars().all(|c| c.is_ascii_digit()) => {
            h.to_string()
        }
        _ => s.to_string(),
    }
}

pub fn make_env_filter() -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,cowabunga_ui=info".into())
}

pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(make_env_filter())
        .try_init();
}

pub(crate) fn valid_traceparent_value(raw: &str) -> bool {
    let parts: Vec<&str> = raw.trim().split('-').collect();
    if parts.len() != 4 || parts[0].len() != 2 || !parts[0].bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let hex_ok = |s: &str, n: usize| {
        s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit()) && !s.bytes().all(|b| b == b'0')
    };
    hex_ok(parts[1], 32)
        && hex_ok(parts[2], 16)
        && parts[3].len() == 2
        && parts[3].bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn ensure_traceparent_header(headers: &HeaderMap) -> String {
    if let Some(h) = headers.get("traceparent").and_then(|v| v.to_str().ok()) {
        if valid_traceparent_value(h) {
            return h.trim().to_ascii_lowercase();
        }
    }
    let trace_id = uuid::Uuid::new_v4().simple().to_string();
    let span_id = &uuid::Uuid::new_v4().simple().to_string()[..16];
    format!("00-{trace_id}-{span_id}-01")
}

#[allow(dead_code)]
pub(crate) async fn create_session_cookie_response(
    cfg: &AppCfg,
    api_key: String,
    user_id: &str,
    api_key_id: &str,
    revoke_on_logout: bool,
    is_https: bool,
) -> Response {
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let token_hash = sha256_hex(token.as_bytes());
    let now_ms = chrono_now_ms();
    let expires_at_ms = now_ms + (SESSION_TTL_SECS as i64) * 1000;
    let session = Session {
        api_key: api_key.clone(),
        expires_at: tokio::time::Instant::now() + Duration::from_secs(SESSION_TTL_SECS),
    };
    {
        let mut map = lock_map(&cfg.sessions);
        insert_session_bounded(&mut map, token.clone(), session, cfg.max_sessions);
    }
    if cfg.internal_session_secret.is_some() {
        let _ = internal_session_call(
            cfg,
            "/internal/sessions/put",
            serde_json::json!({
                "tokenHash": token_hash,
                "userId": user_id,
                "apiKey": api_key,
                "apiKeyId": api_key_id,
                "revokeOnLogout": revoke_on_logout,
                "expiresAt": expires_at_ms,
                "createdAt": now_ms,
            }),
        )
        .await;
    }
    let mut cookie = format!(
        "{SESSION_COOKIE}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={SESSION_TTL_SECS}"
    );
    if is_https {
        cookie.push_str("; Secure");
    }
    let mut resp = json_response(StatusCode::OK, serde_json::json!({"ok": true}));
    if let Ok(val) = header::HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    resp
}

#[allow(dead_code)]
fn chrono_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn build_router(cfg: Arc<AppCfg>) -> Router {
    let api = Router::new()
        .route("/ui-api/models", get(models_proxy))
        .route("/ui-api/chat", post(chat_proxy))
        .route("/ui-api/keys", get(list_keys_proxy).post(create_key_proxy))
        .route("/ui-api/keys/{id}", axum::routing::delete(revoke_key_proxy))
        .route("/ui-api/chats", get(list_chats_proxy))
        .route("/ui-api/chats/sync", post(sync_chats_proxy))
        .route(
            "/ui-api/chats/{id}",
            axum::routing::delete(delete_chat_proxy),
        )
        .route(
            "/ui-api/shares",
            get(list_shares_proxy).post(create_share_proxy),
        )
        .route(
            "/ui-api/shares/{id}",
            axum::routing::delete(delete_share_proxy).put(update_share_proxy),
        )
        .route(
            "/ui-api/files",
            get(list_files_proxy).post(upload_file_proxy),
        )
        .route(
            "/ui-api/files/{id}",
            axum::routing::delete(delete_file_proxy),
        )
        .route("/ui-api/rag/query", post(rag_query_proxy))
        .route("/ui-api/tools/web_search", post(web_search_proxy))
        .route("/ui-api/public-shares/{token}", get(public_share_proxy))
        .route(
            "/ui-api/public-shares/{token}/comments",
            post(public_share_comment_proxy),
        )
        .route("/ui-api/events", get(events_proxy))
        .route(
            "/ui-api/preferences",
            get(preferences_get_proxy).put(preferences_put_proxy),
        )
        .route("/ui-api/backup", get(backup_get_proxy))
        .route(
            "/ui-api/restore",
            post(restore_proxy).layer(DefaultBodyLimit::max(MAX_RESTORE_BODY)),
        )
        .route("/ui-api/kv/{kind}", get(kv_list_proxy))
        .route(
            "/ui-api/kv/{kind}/{id}",
            get(kv_item_get_proxy)
                .put(kv_item_put_proxy)
                .delete(kv_item_delete_proxy),
        )
        .route(
            "/ui-api/feedback",
            get(feedback_get_proxy).put(feedback_put_proxy),
        )
        .route("/ui-api/feedback/export", get(feedback_export_proxy))
        .route("/ui-api/admin/overview", get(admin_overview_proxy))
        .route("/ui-api/admin/quotas", post(admin_quotas_proxy))
        .route(
            "/ui-api/workspaces",
            get(crate::security_proxies::workspaces_list_proxy)
                .post(crate::security_proxies::workspaces_create_proxy),
        )
        .route(
            "/ui-api/workspaces/{id}",
            get(crate::security_proxies::workspace_get_proxy)
                .delete(crate::security_proxies::workspace_delete_proxy),
        )
        .route(
            "/ui-api/workspaces/{id}/members",
            post(crate::security_proxies::workspace_add_member_proxy),
        )
        .route(
            "/ui-api/workspaces/{id}/members/{user_id}",
            axum::routing::delete(crate::security_proxies::workspace_remove_member_proxy),
        )
        .route("/ui-api/passkeys", get(crate::passkey_auth::list_passkeys))
        .route(
            "/ui-api/passkeys/{cred_id}",
            axum::routing::delete(crate::passkey_auth::delete_passkey),
        )
        .route("/ui-api/runs", get(crate::run_proxies::list_runs_proxy))
        .route(
            "/ui-api/runs/{run_id}",
            get(crate::run_proxies::get_run_proxy),
        )
        .route(
            "/ui-api/runs/{run_id}/stream",
            get(crate::run_proxies::stream_run_proxy),
        )
        .route(
            "/ui-api/runs/{run_id}/cancel",
            post(crate::run_proxies::cancel_run_proxy),
        )
        .route(
            "/ui-api/admin/observability",
            get(crate::platform_proxies::admin_observability_proxy),
        )
        .route(
            "/ui-api/admin/traces/{trace_id}",
            get(crate::platform_proxies::admin_trace_proxy),
        )
        .route(
            "/ui-api/schedules",
            get(schedules_list_proxy).post(schedules_create_proxy),
        )
        .route(
            "/ui-api/schedules/{id}",
            axum::routing::put(schedule_update_proxy).delete(schedule_delete_proxy),
        )
        .route("/ui-api/schedules/{id}/run", post(schedule_run_proxy))
        .route(
            "/ui-api/collections",
            get(collections_list_proxy).post(collections_create_proxy),
        )
        .route(
            "/ui-api/collections/{id}",
            axum::routing::put(collection_update_proxy).delete(collection_delete_proxy),
        )
        .route(
            "/ui-api/mcp/servers",
            get(mcp_servers_list_proxy).post(mcp_servers_create_proxy),
        )
        .route(
            "/ui-api/mcp/servers/{id}",
            axum::routing::put(mcp_server_update_proxy).delete(mcp_server_delete_proxy),
        )
        .route("/ui-api/mcp/servers/{id}/test", post(mcp_server_test_proxy))
        .route("/ui-api/mcp/tools/list", post(mcp_tools_list_proxy))
        .route("/ui-api/mcp/call", post(mcp_call_proxy))
        .route(
            "/ui-api/tools/openapi/import",
            post(openapi_import_proxy).layer(DefaultBodyLimit::max(MAX_OPENAPI_IMPORT_BODY)),
        )
        .route("/ui-api/tools/openapi", get(openapi_list_proxy))
        .route(
            "/ui-api/tools/openapi/{name}",
            axum::routing::delete(openapi_delete_proxy),
        )
        .route("/ui-api/tools/openapi/call", post(openapi_call_proxy))
        .route("/ui-api/tools/run_code", post(run_code_proxy))
        .route(
            "/ui-api/audio/transcriptions",
            post(audio_transcriptions_proxy).layer(DefaultBodyLimit::max(MAX_TRANSCRIPTION_BODY)),
        )
        .route(
            "/ui-api/audio/speech",
            post(audio_speech_proxy).layer(DefaultBodyLimit::max(MAX_SPEECH_BODY)),
        );

    Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/login", get(login_page).post(login_post))
        .route("/login/oidc/start", get(oidc_login_start))
        .route("/login/oidc/callback", get(oidc_login_callback))
        .route(
            "/login/passkey/auth/start",
            post(crate::passkey_auth::auth_start),
        )
        .route(
            "/login/passkey/auth/finish",
            post(crate::passkey_auth::auth_finish),
        )
        .route(
            "/login/passkey/register/start",
            post(crate::passkey_auth::register_start),
        )
        .route(
            "/login/passkey/register/finish",
            post(crate::passkey_auth::register_finish),
        )
        .route("/security_ui.js", get(crate::passkey_auth::security_ui_js))
        .route("/logout", get(logout_handler).post(logout_handler))
        .route("/", get(index_handler))
        .route("/shared/{token}", get(shared_page_handler))
        .route("/style.css", get(css_handler))
        .route("/pack4_security.css", get(pack4_security_css_handler))
        .route("/pack4_runs.css", get(pack4_runs_css_handler))
        .route(
            "/pack4_observability.css",
            get(pack4_observability_css_handler),
        )
        .route("/app.js", get(js_handler))
        .route("/pack3_logic.js", get(pack3_logic_js_handler))
        .route("/pack3_chat.js", get(pack3_chat_js_handler))
        .route("/pack3_admin.js", get(pack3_admin_js_handler))
        .route("/shared.js", get(shared_js_handler))
        .route("/manifest.webmanifest", get(manifest_handler))
        .route("/icon.svg", get(icon_svg_handler))
        .route("/sw.js", get(service_worker_handler))
        .merge(api)
        .layer(from_fn_with_state(cfg.clone(), security_mw))
        .layer(TraceLayer::new_for_http())
        .with_state(cfg)
}

pub(crate) fn lock_map<K, V>(m: &Mutex<HashMap<K, V>>) -> std::sync::MutexGuard<'_, HashMap<K, V>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

async fn security_mw(State(cfg): State<Arc<AppCfg>>, req: Request, next: Next) -> Response {
    if let Some(host_val) = req.headers().get(header::HOST) {
        let Ok(host_str) = host_val.to_str() else {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Invalid Host header",
                "invalid_host",
            );
        };
        let hostname = strip_host_port(host_str).to_ascii_lowercase();
        if !cfg.allowed_hosts.iter().any(|h| h == &hostname) {
            return error_response(
                StatusCode::FORBIDDEN,
                "Host header not allowed",
                "host_forbidden",
            );
        }
    }

    let method_is_state_change = matches!(
        *req.method(),
        axum::http::Method::POST
            | axum::http::Method::PUT
            | axum::http::Method::PATCH
            | axum::http::Method::DELETE
    );
    if method_is_state_change {
        let cross_site_fetch = req
            .headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.eq_ignore_ascii_case("cross-site"))
            .unwrap_or(false);
        if cross_site_fetch {
            return error_response(
                StatusCode::FORBIDDEN,
                "Cross-site request rejected",
                "csrf_rejected",
            );
        }
        if let Some(origin_val) = req.headers().get(header::ORIGIN) {
            let Ok(origin_str) = origin_val.to_str() else {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Invalid Origin header",
                    "csrf_rejected",
                );
            };
            if !origin_allowed(origin_str, req.headers(), &cfg.allowed_hosts) {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Cross-origin request rejected",
                    "csrf_rejected",
                );
            }
        }
    }

    next.run(req).await
}

fn origin_allowed(origin: &str, headers: &HeaderMap, allowed_hosts: &[String]) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("http://") {
        r
    } else if let Some(r) = lower.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if let Some(host_val) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        return authority == host_val.trim().to_ascii_lowercase();
    }
    let origin_host = strip_host_port(authority).to_ascii_lowercase();
    allowed_hosts.iter().any(|h| h == &origin_host)
}

fn openai_error_body(message: &str, code: &str) -> Value {
    json!({
        "error": {
            "message": message,
            "type": "invalid_request_error",
            "param": Value::Null,
            "code": code,
        }
    })
}

pub(crate) fn json_response(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, axum::Json(body)).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub(crate) fn error_response(status: StatusCode, message: &str, code: &str) -> Response {
    json_response(status, openai_error_body(message, code))
}

fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let p = part.trim();
        if let Some(v) = p.strip_prefix(name) {
            if let Some(val) = v.strip_prefix('=') {
                return Some(val.trim().to_string());
            }
        }
    }
    None
}

fn valid_session_for_key(cfg: &AppCfg, token: &str) -> Option<Session> {
    if token.is_empty() || token.len() > 128 {
        return None;
    }
    let now = tokio::time::Instant::now();
    let mut map = lock_map(&cfg.sessions);
    if map.get(token).is_some_and(|s| s.expires_at <= now) {
        map.remove(token);
        return None;
    }
    map.get(token).cloned()
}

fn find_valid_session(cfg: &AppCfg, headers: &HeaderMap) -> Option<(String, Session)> {
    let token = read_cookie(headers, SESSION_COOKIE)?;
    let sess = valid_session_for_key(cfg, &token)?;
    Some((token, sess))
}

async fn find_valid_session_async(cfg: &AppCfg, headers: &HeaderMap) -> Option<(String, Session)> {
    if let Some(hit) = find_valid_session(cfg, headers) {
        return Some(hit);
    }
    cfg.internal_session_secret.as_ref()?;
    let token = read_cookie(headers, SESSION_COOKIE)?;
    if token.is_empty()
        || token.len() > 128
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let resp = internal_session_call(
        cfg,
        "/internal/sessions/lookup",
        json!({ "tokenHash": sha256_hex(token.as_bytes()) }),
    )
    .await;
    if let Some((status, val)) = resp {
        if status.is_success() {
            let api_key = val
                .get("apiKey")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let expires_at_ms = val.get("expiresAt").and_then(Value::as_i64);
            let now_ms = now_unix_ms();
            if let (Some(api_key), Some(expires_at_ms)) = (api_key, expires_at_ms) {
                if expires_at_ms > now_ms {
                    let ttl_ms = (expires_at_ms - now_ms) as u64;
                    let session = Session {
                        api_key: api_key.to_string(),
                        expires_at: tokio::time::Instant::now() + Duration::from_millis(ttl_ms),
                    };
                    {
                        let mut map = lock_map(&cfg.sessions);
                        insert_session_bounded(
                            &mut map,
                            token.clone(),
                            session.clone(),
                            cfg.max_sessions,
                        );
                    }
                    return Some((token, session));
                }
            }
        }
    }
    None
}

pub(crate) async fn internal_session_call(
    cfg: &AppCfg,
    path: &str,
    body: Value,
) -> Option<(StatusCode, Value)> {
    let secret = cfg.internal_session_secret.as_deref()?;
    let fut = cfg
        .client
        .post(format!("{}{}", cfg.api_base, path))
        .header("x-cowabunga-internal-secret", secret)
        .json(&body)
        .send();
    let resp = match tokio::time::timeout(Duration::from_secs(4), fut).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(path = %path, error = %err, "internal session call transport error");
            return None;
        }
        Err(_) => {
            tracing::warn!(path = %path, "internal session call timed out");
            return None;
        }
    };
    let status = resp.status();
    let bytes = match tokio::time::timeout(
        Duration::from_secs(4),
        read_body_bounded(resp, 64 * 1024),
    )
    .await
    {
        Ok(Ok(b)) => b,
        Ok(Err(err)) => {
            tracing::warn!(path = %path, error = %err, "internal session response read error");
            return None;
        }
        Err(_) => {
            tracing::warn!(path = %path, "internal session response read timed out");
            return None;
        }
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(val) => Some((status, val)),
        Err(_) => {
            tracing::warn!(path = %path, status = %status, "internal session response was not JSON");
            None
        }
    }
}

pub(crate) struct CallerIdentity {
    pub(crate) key: String,
    pub(crate) sem_key: String,
}

pub(crate) async fn caller_identity(cfg: &AppCfg, headers: &HeaderMap) -> Option<CallerIdentity> {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(bearer) = auth.strip_prefix("Bearer ") {
            let token = bearer.trim();
            if !token.is_empty() && token.len() <= 512 {
                return Some(CallerIdentity {
                    sem_key: format!("keyhash:{}", sha256_hex(token.as_bytes())),
                    key: token.to_string(),
                });
            }
        }
    }
    let (_, sess) = find_valid_session_async(cfg, headers).await?;
    Some(CallerIdentity {
        sem_key: format!("keyhash:{}", sha256_hex(sess.api_key.as_bytes())),
        key: sess.api_key,
    })
}

fn caller_semaphore(cfg: &AppCfg, sem_key: &str) -> Arc<Semaphore> {
    let mut map = lock_map(&cfg.sems);
    if map.len() > 512 {
        map.retain(|_, v| Arc::strong_count(v) > 1);
    }
    map.entry(sem_key.to_string())
        .or_insert_with(|| Arc::new(Semaphore::new(cfg.per_caller_concurrency)))
        .clone()
}

fn rate_limited(cfg: &AppCfg, bucket_key: &str, max_hits: usize) -> bool {
    let now = tokio::time::Instant::now();
    let window = cfg.rate_window;
    let ops = cfg.rate_ops.fetch_add(1, Ordering::Relaxed);
    let mut buckets = lock_map(&cfg.rate_buckets);
    if ops % 64 == 0 || buckets.len() >= cfg.max_rate_buckets {
        buckets.retain(|_, times| {
            times.retain(|t| now.duration_since(*t) < window);
            !times.is_empty()
        });
    }
    let cap = cfg.max_rate_buckets.max(1);
    if buckets.len() >= cap && !buckets.contains_key(bucket_key) {
        let mut last_seen: Vec<(String, tokio::time::Instant)> = buckets
            .iter()
            .map(|(k, v)| (k.clone(), v.last().copied().unwrap_or(now)))
            .collect();
        last_seen.sort_by_key(|(_, t)| *t);
        let evict = (last_seen.len() / 8).max(1);
        for (k, _) in last_seen.into_iter().take(evict) {
            buckets.remove(&k);
        }
    }
    let times = buckets.entry(bucket_key.to_string()).or_default();
    times.retain(|t| now.duration_since(*t) < window);
    if max_hits > 0 && times.len() >= max_hits {
        return true;
    }
    times.push(now);
    false
}

async fn healthz_handler() -> Response {
    json_response(StatusCode::OK, json!({ "status": "ok" }))
}

async fn css_static_handler(css: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/css; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(css))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn pack4_security_css_handler() -> Response {
    css_static_handler(PACK4_SECURITY_CSS).await
}

async fn pack4_runs_css_handler() -> Response {
    css_static_handler(PACK4_RUNS_CSS).await
}

async fn pack4_observability_css_handler() -> Response {
    css_static_handler(PACK4_OBSERVABILITY_CSS).await
}

async fn css_handler() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/css; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(CSS))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn js_handler() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(JS))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(crate) fn serve_static_js(body: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn pack3_logic_js_handler() -> Response {
    serve_static_js(PACK3_LOGIC_JS)
}

async fn pack3_chat_js_handler() -> Response {
    serve_static_js(PACK3_CHAT_JS)
}

async fn pack3_admin_js_handler() -> Response {
    serve_static_js(PACK3_ADMIN_JS)
}

async fn shared_js_handler() -> Response {
    serve_static_js(SHARED_JS)
}

async fn manifest_handler() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/manifest+json")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(MANIFEST_JSON))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn icon_svg_handler() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/svg+xml")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(ICON_SVG))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn service_worker_handler() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("service-worker-allowed", "/")
        .body(Body::from(SERVICE_WORKER_JS))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn index_handler(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    if find_valid_session_async(&cfg, &headers).await.is_none() {
        return Redirect::to("/login").into_response();
    }
    let default_model = cfg.default_model.clone();
    let context_window = cfg.context_window;
    let app_html = view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8"/>
                <meta name="viewport" content="width=device-width, initial-scale=1"/>
                <title>"CowabungaAI"</title>
                <link rel="manifest" href="/manifest.webmanifest"/>
                <meta name="theme-color" content="#0f1117"/>
                <link rel="icon" href="/icon.svg" type="image/svg+xml"/>
                <link rel="apple-touch-icon" href="/icon.svg"/>
                <meta name="apple-mobile-web-app-capable" content="yes"/>
                <link rel="stylesheet" href="/style.css"/>
                <link rel="stylesheet" href="/pack4_security.css"/>
                <link rel="stylesheet" href="/pack4_runs.css"/>
                <link rel="stylesheet" href="/pack4_observability.css"/>
            </head>
            <body>
                <App default_model=default_model context_window=context_window/>
            </body>
        </html>
    }
    .to_html();
    let module_tag = r#"<script src="/app.js" type="module"></script>"#;
    let guard_script = "<script>window.__cbComposerGuard=function(e){e.preventDefault();};document.getElementById('composer').addEventListener('submit',window.__cbComposerGuard);</script>";
    let html = app_html.replace(module_tag, &format!("{guard_script}{module_tag}"));
    let mut resp = Html(html).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn login_page(State(cfg): State<Arc<AppCfg>>, req: Request) -> Html<String> {
    let mut html = LOGIN_HTML.to_string();
    if let Some(oc) = cfg.oidc.as_ref() {
        let provider = escape_html(&oc.provider_name);
        let snippet = format!(
            "<div class=\"oidc-login-box\" style=\"margin-bottom:1rem\"><a class=\"oidc-login-btn\" href=\"/login/oidc/start\" style=\"display:inline-block;width:100%;text-align:center;padding:0.65rem 1rem;border-radius:8px;text-decoration:none;background:#2dd4bf;color:#0f172a;font-weight:600\">Sign in with {provider}</a></div><div class=\"oidc-divider\" style=\"margin:0.75rem 0;opacity:0.75;font-size:0.85rem;text-align:center\">or sign in with an API key</div>"
        );
        html = html.replacen(
            "<form id=\"login-form\"",
            &format!("{snippet}<form id=\"login-form\""),
            1,
        );
    }
    let oidc_error = req.uri().query().and_then(|q| {
        if q.len() > 8192 {
            return None;
        }
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(k, _)| k == "oidc_error")
            .map(|(_, v)| v.into_owned())
    });
    if let Some(code) = oidc_error {
        let msg = match code.as_str() {
            "access_denied" => "Single sign-on was cancelled or denied.",
            "expired" => "Sign-in session expired or was already used. Please sign in again.",
            "unavailable" => {
                "Single sign-on is temporarily unavailable. You can sign in with an API key."
            }
            _ => "Single sign-on could not be verified. Please try again or use an API key.",
        };
        let p = format!(
            "<p id=\"oidc-error-message\" role=\"alert\" style=\"color:#f87171\">{msg}</p><form id=\"login-form\""
        );
        html = html.replacen("<form id=\"login-form\"", &p, 1);
    }
    html = crate::passkey_auth::decorate_login_html(&cfg, html, req.headers());
    Html(html)
}

fn extract_login_key(content_type: &str, bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    if content_type
        .to_ascii_lowercase()
        .starts_with("application/json")
    {
        let val: Value = serde_json::from_str(text).ok()?;
        return val.get("api_key")?.as_str().map(|s| s.trim().to_string());
    }
    if content_type
        .to_ascii_lowercase()
        .starts_with("application/x-www-form-urlencoded")
    {
        for pair in text.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "api_key" {
                    return Some(url_decode(v));
                }
            }
        }
    }
    None
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

async fn login_post(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let client_ip = resolve_client_ip(peer_ip, req.headers(), &cfg.trusted_proxies);
    let bucket = format!("login:ip:{}", client_ip);
    if rate_limited(&cfg, &bucket, cfg.login_rate_limit) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many login attempts, try again later",
            "rate_limited",
        );
    }
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let is_json = content_type
        .to_ascii_lowercase()
        .starts_with("application/json");
    let is_https = is_forwarded_https(req.headers());
    let body_bytes = match to_bytes(req.into_body(), MAX_LOGIN_BODY).await {
        Ok(b) => b,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Invalid login body",
                "invalid_body",
            );
        }
    };
    let key = extract_login_key(&content_type, &body_bytes)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if key.is_empty() || key.len() > 512 {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "A valid API key is required",
            "invalid_api_key",
        );
    }

    let _login_permit = match tokio::time::timeout(
        cfg.login_queue_timeout,
        cfg.login_sem.clone().acquire_owned(),
    )
    .await
    {
        Ok(Ok(permit)) => permit,
        _ => {
            return error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many concurrent login validations, try again shortly",
                "login_concurrency_limit",
            );
        }
    };

    let send_fut = cfg
        .client
        .get(format!("{}/openai/v1/models", cfg.api_base))
        .bearer_auth(&key)
        .send();
    let upstream = tokio::time::timeout(cfg.login_timeout, send_fut).await;
    match upstream {
        Ok(Ok(resp)) if resp.status() == StatusCode::OK => {
            let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let session = Session {
                api_key: key.clone(),
                expires_at: tokio::time::Instant::now() + Duration::from_secs(SESSION_TTL_SECS),
            };
            {
                let mut map = lock_map(&cfg.sessions);
                prune_key_sessions(&mut map, &key, cfg.max_sessions_per_key);
                insert_session_bounded(&mut map, token.clone(), session, cfg.max_sessions);
            }
            if cfg.internal_session_secret.is_some() {
                let now_ms = now_unix_ms();
                let token_hash = sha256_hex(token.as_bytes());
                let user_id = format!("key-{}", &sha256_hex(key.as_bytes())[..16]);
                let api_key_id = format!("sess-{}", &token_hash[..24]);
                let saved = internal_session_call(
                    &cfg,
                    "/internal/sessions/put",
                    json!({
                        "tokenHash": token_hash,
                        "userId": user_id,
                        "apiKey": key,
                        "apiKeyId": api_key_id,
                        "revokeOnLogout": false,
                        "expiresAt": now_ms + (SESSION_TTL_SECS as i64) * 1000,
                        "createdAt": now_ms,
                    }),
                )
                .await;
                if !matches!(saved, Some((s, _)) if s.is_success()) {
                    tracing::warn!("failed to persist API-key login session to internal store");
                }
            }
            let secure_suffix = if is_https { "; Secure" } else { "" };
            let cookie = format!(
                "{}={}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{}",
                SESSION_COOKIE, token, SESSION_TTL_SECS, secure_suffix
            );
            if is_json {
                let mut resp = json_response(StatusCode::OK, json!({ "ok": true }));
                if let Ok(hv) = HeaderValue::from_str(&cookie) {
                    resp.headers_mut().insert(header::SET_COOKIE, hv);
                }
                return resp;
            }
            let mut resp = Redirect::to("/").into_response();
            if let Ok(hv) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert(header::SET_COOKIE, hv);
            }
            resp
        }
        Ok(Ok(resp)) => {
            let status = resp.status();
            tracing::warn!(status = %status, "login key validation rejected by upstream");
            error_response(
                StatusCode::UNAUTHORIZED,
                "Invalid API key",
                "invalid_api_key",
            )
        }
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "login key validation transport error");
            error_response(
                StatusCode::BAD_GATEWAY,
                "Could not reach model service to validate API key",
                "upstream_unreachable",
            )
        }
        Err(_) => {
            tracing::warn!("login key validation timed out");
            error_response(
                StatusCode::BAD_GATEWAY,
                "Timed out validating API key against model service",
                "upstream_timeout",
            )
        }
    }
}

async fn logout_handler(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    if let Some(token) = read_cookie(&headers, SESSION_COOKIE) {
        lock_map(&cfg.sessions).remove(&token);
        if cfg.internal_session_secret.is_some() {
            let res = internal_session_call(
                &cfg,
                "/internal/sessions/delete",
                json!({ "tokenHash": sha256_hex(token.as_bytes()) }),
            )
            .await;
            if !matches!(res, Some((s, _)) if s.is_success()) {
                tracing::warn!("internal session delete call did not confirm deletion");
            }
        }
    }
    let cookie = format!(
        "{}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0",
        SESSION_COOKIE
    );
    let mut resp = json_response(StatusCode::OK, json!({ "ok": true }));
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

fn oidc_unavailable_response() -> Response {
    (StatusCode::NOT_FOUND, "OIDC login is not enabled").into_response()
}

fn oidc_login_error(code: &str) -> Response {
    Redirect::temporary(&format!("/login?oidc_error={code}")).into_response()
}

async fn oidc_discovery(cfg: &AppCfg) -> Option<Value> {
    let oc = cfg.oidc.as_ref()?;
    let cache_key = oc.issuer.trim_end_matches('/').to_string();
    {
        let cache = lock_map(&cfg.oidc_discovery_cache);
        if let Some((ts, doc)) = cache.get(&cache_key) {
            if ts.elapsed() < Duration::from_secs(600) {
                return Some(doc.clone());
            }
        }
    }
    let url = format!(
        "{}/.well-known/openid-configuration",
        oc.issuer.trim_end_matches('/')
    );
    let resp =
        match tokio::time::timeout(Duration::from_secs(5), cfg.oidc_client.get(url).send()).await {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "OIDC discovery transport error");
                return None;
            }
            Err(_) => {
                tracing::warn!("OIDC discovery timed out");
                return None;
            }
        };
    if !resp.status().is_success() {
        tracing::warn!(status = %resp.status(), "OIDC discovery non-success status");
        return None;
    }
    let bytes =
        match tokio::time::timeout(Duration::from_secs(5), read_body_bounded(resp, 256 * 1024))
            .await
        {
            Ok(Ok(b)) => b,
            _ => return None,
        };
    let doc: Value = serde_json::from_slice(&bytes).ok()?;
    if !doc.is_object() {
        return None;
    }
    let disc_iss = doc.get("issuer").and_then(Value::as_str).unwrap_or("");
    if disc_iss.is_empty() || disc_iss.trim_end_matches('/') != oc.issuer.trim_end_matches('/') {
        tracing::warn!("OIDC discovery issuer does not match configured issuer");
        return None;
    }
    for key in ["authorization_endpoint", "token_endpoint", "jwks_uri"] {
        let ok = doc
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(valid_oidc_endpoint);
        if !ok {
            tracing::warn!(field = %key, "OIDC discovery endpoint URL rejected");
            return None;
        }
    }
    {
        let mut cache = lock_map(&cfg.oidc_discovery_cache);
        if cache.len() > 64 {
            cache.retain(|_, (ts, _)| ts.elapsed() < Duration::from_secs(600));
        }
        cache.insert(cache_key, (tokio::time::Instant::now(), doc.clone()));
    }
    Some(doc)
}

fn find_jwk_for_header<'a>(set: &'a JwkSet, kid: Option<&str>) -> Option<&'a Jwk> {
    match kid {
        Some(k) => set
            .keys
            .iter()
            .find(|j| j.common.key_id.as_deref() == Some(k)),
        None => {
            if set.keys.len() == 1 {
                set.keys.first()
            } else {
                set.keys.iter().find(|j| j.common.key_id.is_none())
            }
        }
    }
}

async fn oidc_jwks(cfg: &AppCfg, jwks_uri: &str, force_refresh: bool) -> Option<JwkSet> {
    if !force_refresh {
        let cached = {
            let cache = lock_map(&cfg.oidc_jwks_cache);
            cache.get(jwks_uri).and_then(|(ts, val)| {
                if ts.elapsed() < Duration::from_secs(600) {
                    Some(val.clone())
                } else {
                    None
                }
            })
        };
        if let Some(val) = cached {
            if let Ok(set) = serde_json::from_value::<JwkSet>(val) {
                return Some(set);
            }
        }
    }
    let resp =
        match tokio::time::timeout(Duration::from_secs(5), cfg.oidc_client.get(jwks_uri).send())
            .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "OIDC JWKS fetch transport error");
                return None;
            }
            Err(_) => {
                tracing::warn!("OIDC JWKS fetch timed out");
                return None;
            }
        };
    if !resp.status().is_success() {
        tracing::warn!(status = %resp.status(), "OIDC JWKS fetch non-success status");
        return None;
    }
    let bytes =
        match tokio::time::timeout(Duration::from_secs(5), read_body_bounded(resp, 256 * 1024))
            .await
        {
            Ok(Ok(b)) => b,
            _ => return None,
        };
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    val.get("keys").and_then(Value::as_array)?;
    let set: JwkSet = serde_json::from_value(val.clone()).ok()?;
    {
        let mut cache = lock_map(&cfg.oidc_jwks_cache);
        if cache.len() > 64 {
            cache.retain(|_, (ts, _)| ts.elapsed() < Duration::from_secs(600));
        }
        cache.insert(jwks_uri.to_string(), (tokio::time::Instant::now(), val));
    }
    Some(set)
}

async fn oidc_login_start(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let Some(oc) = cfg.oidc.clone() else {
        return oidc_unavailable_response();
    };
    let Some(doc) = oidc_discovery(&cfg).await else {
        return oidc_login_error("unavailable");
    };
    let Some(auth_ep) = doc.get("authorization_endpoint").and_then(Value::as_str) else {
        return oidc_login_error("unavailable");
    };
    let Ok(mut auth_url) = reqwest::Url::parse(auth_ep) else {
        return oidc_login_error("unavailable");
    };
    if !valid_oidc_endpoint(auth_ep) {
        return oidc_login_error("unavailable");
    }
    let redirect_uri = match &oc.redirect_url {
        Some(u) => u.clone(),
        None => {
            let proto = if is_forwarded_https(req.headers()) {
                "https"
            } else {
                "http"
            };
            let host = req
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|h| !h.is_empty() && !h.chars().any(char::is_control));
            match host {
                Some(h) => format!("{proto}://{h}/login/oidc/callback"),
                None => return oidc_login_error("invalid"),
            }
        }
    };
    let state = random_hex_64();
    let nonce = random_hex_64();
    let verifier = random_hex_64();
    let challenge = s256_challenge(&verifier);
    let expected_iss = doc
        .get("issuer")
        .and_then(Value::as_str)
        .unwrap_or(&oc.issuer)
        .to_string();
    {
        let mut pending = lock_map(&cfg.oidc_pending);
        let now = tokio::time::Instant::now();
        pending.retain(|_, p| p.expires_at > now);
        if pending.len() >= 4096 {
            let mut entries: Vec<(String, tokio::time::Instant)> = pending
                .iter()
                .map(|(k, v)| (k.clone(), v.expires_at))
                .collect();
            entries.sort_by_key(|(_, exp)| *exp);
            let excess = pending.len() + 1 - 4096;
            for (k, _) in entries.into_iter().take(excess) {
                pending.remove(&k);
            }
        }
        pending.insert(
            sha256_hex(state.as_bytes()),
            PendingOidc {
                nonce: nonce.clone(),
                verifier,
                redirect_uri: redirect_uri.clone(),
                expected_iss,
                expires_at: now + Duration::from_secs(300),
            },
        );
    }
    auth_url.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", oc.client_id.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("scope", "openid email profile"),
        ("state", state.as_str()),
        ("nonce", nonce.as_str()),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
    ]);
    Redirect::temporary(auth_url.as_str()).into_response()
}

#[derive(serde::Deserialize)]
struct OidcClaims {
    iss: String,
    sub: String,
    aud: Value,
    exp: usize,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_verified: Option<bool>,
}

async fn oidc_login_callback(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let Some(oc) = cfg.oidc.clone() else {
        return oidc_unavailable_response();
    };
    let is_https = is_forwarded_https(req.headers());
    let query = req.uri().query().unwrap_or("");
    if query.len() > 8192 {
        return oidc_login_error("invalid");
    }
    let mut code: Option<String> = None;
    let mut state: Option<String> = None;
    let mut error_param: Option<String> = None;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match k.as_ref() {
            "code" if code.is_none() => code = Some(v.into_owned()),
            "state" if state.is_none() => state = Some(v.into_owned()),
            "error" if error_param.is_none() => error_param = Some(v.into_owned()),
            _ => {}
        }
    }
    if error_param.is_some() {
        return oidc_login_error("access_denied");
    }
    let (Some(code), Some(state)) = (code, state) else {
        return oidc_login_error("invalid");
    };
    if code.is_empty() || code.len() > 2048 || state.is_empty() || state.len() > 512 {
        return oidc_login_error("invalid");
    }
    let pending = lock_map(&cfg.oidc_pending).remove(&sha256_hex(state.as_bytes()));
    let Some(pending) = pending.filter(|p| p.expires_at > tokio::time::Instant::now()) else {
        return oidc_login_error("expired");
    };
    let Some(doc) = oidc_discovery(&cfg).await else {
        return oidc_login_error("unavailable");
    };
    let Some(token_endpoint) = doc.get("token_endpoint").and_then(Value::as_str) else {
        return oidc_login_error("unavailable");
    };
    let Some(jwks_uri) = doc.get("jwks_uri").and_then(Value::as_str) else {
        return oidc_login_error("unavailable");
    };
    if !valid_oidc_endpoint(token_endpoint) || !valid_oidc_endpoint(jwks_uri) {
        return oidc_login_error("unavailable");
    }

    let encoded = {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        ser.append_pair("grant_type", "authorization_code");
        ser.append_pair("code", &code);
        ser.append_pair("redirect_uri", &pending.redirect_uri);
        ser.append_pair("client_id", &oc.client_id);
        ser.append_pair("code_verifier", &pending.verifier);
        if oc.token_auth_method == "post" {
            if let Some(secret) = oc.client_secret.as_deref() {
                ser.append_pair("client_secret", secret);
            }
        }
        ser.finish()
    };

    let mut token_req = cfg
        .oidc_client
        .post(token_endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .body(encoded);
    if oc.token_auth_method == "basic" {
        if let Some(secret) = oc.client_secret.as_deref() {
            token_req = token_req.basic_auth(&oc.client_id, Some(secret));
        }
    }
    let token_resp = match tokio::time::timeout(Duration::from_secs(10), token_req.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "OIDC token exchange transport error");
            return oidc_login_error("invalid");
        }
        Err(_) => {
            tracing::warn!("OIDC token exchange timed out");
            return oidc_login_error("invalid");
        }
    };
    if !token_resp.status().is_success() {
        tracing::warn!(status = %token_resp.status(), "OIDC token exchange rejected");
        return oidc_login_error("invalid");
    }
    let token_bytes = match tokio::time::timeout(
        Duration::from_secs(10),
        read_body_bounded(token_resp, 256 * 1024),
    )
    .await
    {
        Ok(Ok(b)) => b,
        _ => return oidc_login_error("invalid"),
    };
    let token_json: Value = match serde_json::from_slice(&token_bytes) {
        Ok(v) => v,
        Err(_) => return oidc_login_error("invalid"),
    };
    let Some(id_token) = token_json
        .get("id_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return oidc_login_error("invalid");
    };

    let header = match decode_header(id_token) {
        Ok(h) => h,
        Err(_) => return oidc_login_error("invalid"),
    };
    if header.alg != Algorithm::RS256 && header.alg != Algorithm::ES256 {
        return oidc_login_error("invalid");
    }

    let mut jwk = match oidc_jwks(&cfg, jwks_uri, false).await {
        Some(set) => find_jwk_for_header(&set, header.kid.as_deref()).cloned(),
        None => None,
    };
    if jwk.is_none() {
        jwk = match oidc_jwks(&cfg, jwks_uri, true).await {
            Some(set) => find_jwk_for_header(&set, header.kid.as_deref()).cloned(),
            None => None,
        };
    }
    let Some(jwk) = jwk else {
        return oidc_login_error("invalid");
    };
    let decoding_key = match DecodingKey::from_jwk(&jwk) {
        Ok(k) => k,
        Err(_) => return oidc_login_error("invalid"),
    };

    let mut validation = Validation::new(header.alg);
    validation.iss = Some(HashSet::from([pending.expected_iss.clone()]));
    validation.aud = Some(HashSet::from([oc.client_id.clone()]));
    validation.leeway = 60;
    let claims = match decode::<OidcClaims>(id_token, &decoding_key, &validation) {
        Ok(data) => data.claims,
        Err(err) => {
            tracing::warn!(error = %err, "OIDC id_token verification failed");
            return oidc_login_error("invalid");
        }
    };

    if claims.nonce.as_deref() != Some(pending.nonce.as_str())
        || claims.iss != pending.expected_iss
        || claims.sub.trim().is_empty()
        || claims.sub.len() > 255
        || claims.sub.chars().any(char::is_control)
        || !audience_contains(&claims.aud, &oc.client_id)
    {
        return oidc_login_error("invalid");
    }
    let now_secs = (now_unix_ms() / 1000) as usize;
    if claims.exp == 0 || claims.exp.saturating_add(60) < now_secs {
        return oidc_login_error("invalid");
    }

    let oidc_user_id = format!(
        "user-{}",
        &sha256_hex(format!("oidc:{}:{}", pending.expected_iss, claims.sub).as_bytes())[..24]
    );
    let email = claims.email.as_deref().map(str::trim).filter(|e| {
        !e.is_empty() && e.len() <= 254 && e.contains('@') && !e.chars().any(char::is_control)
    });
    let is_admin_hint = claims.email_verified != Some(false)
        && email.is_some_and(|e| oc.admin_emails.iter().any(|a| a.eq_ignore_ascii_case(e)));

    let provision = internal_session_call(
        &cfg,
        "/internal/oidc/session",
        json!({
            "userId": oidc_user_id,
            "email": email,
            "isAdmin": is_admin_hint,
        }),
    )
    .await;
    let Some((status, prov_val)) = provision else {
        return oidc_login_error("unavailable");
    };
    if !status.is_success() {
        tracing::warn!(status = %status, "OIDC session provisioning rejected by API");
        return oidc_login_error("unavailable");
    }
    let Some(api_key) = prov_val
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return oidc_login_error("unavailable");
    };
    let Some(api_key_id) = prov_val
        .get("apiKeyId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return oidc_login_error("unavailable");
    };
    let resp_user_id = prov_val
        .get("userId")
        .and_then(Value::as_str)
        .unwrap_or(&oidc_user_id)
        .to_string();

    let token = random_hex_64();
    let session = Session {
        api_key: api_key.clone(),
        expires_at: tokio::time::Instant::now() + Duration::from_secs(SESSION_TTL_SECS),
    };
    {
        let mut map = lock_map(&cfg.sessions);
        insert_session_bounded(&mut map, token.clone(), session, cfg.max_sessions);
    }
    if cfg.internal_session_secret.is_some() {
        let now_ms = now_unix_ms();
        let saved = internal_session_call(
            &cfg,
            "/internal/sessions/put",
            json!({
                "tokenHash": sha256_hex(token.as_bytes()),
                "userId": resp_user_id,
                "apiKey": api_key,
                "apiKeyId": api_key_id,
                "revokeOnLogout": true,
                "expiresAt": now_ms + (SESSION_TTL_SECS as i64) * 1000,
                "createdAt": now_ms,
            }),
        )
        .await;
        if !matches!(saved, Some((s, _)) if s.is_success()) {
            tracing::warn!("failed to persist OIDC session to internal store");
        }
    }

    let secure_suffix = if is_https { "; Secure" } else { "" };
    let cookie = format!(
        "{}={}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{}",
        SESSION_COOKIE, token, SESSION_TTL_SECS, secure_suffix
    );
    let mut resp = Redirect::to("/").into_response();
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

fn scrub_text(text: &str, api_base: &str, max_chars: usize) -> String {
    let mut s = if !api_base.is_empty() {
        text.replace(api_base, "upstream service")
    } else {
        text.to_string()
    };
    if s.contains("http://") || s.contains("https://") {
        // Strip any remaining absolute URLs from upstream error strings.
        let mut out = String::with_capacity(s.len());
        for word in s.split_inclusive(char::is_whitespace) {
            let trimmed = word.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                if let Some(idx) = word.find("http") {
                    out.push_str(&word[..idx]);
                }
                out.push_str("[redacted-url]");
                if word.chars().last().is_some_and(char::is_whitespace) {
                    out.push(' ');
                }
            } else {
                out.push_str(word);
            }
        }
        s = out;
    }
    let filtered: String = s
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(max_chars)
        .collect();
    filtered.trim().to_string()
}

fn sanitize_error_body(status: StatusCode, raw: &[u8], api_base: &str) -> Value {
    let fallback_code = status.as_u16();
    if let Ok(val) = serde_json::from_slice::<Value>(raw) {
        let err_obj = val.get("error");
        let msg_opt = err_obj
            .and_then(|e| e.get("message").and_then(Value::as_str))
            .or_else(|| err_obj.and_then(Value::as_str))
            .or_else(|| val.get("message").and_then(Value::as_str));
        if let Some(msg) = msg_opt {
            let clean = scrub_text(msg, api_base, 600);
            if !clean.is_empty() {
                let err_type = err_obj
                    .and_then(|e| e.get("type").and_then(Value::as_str))
                    .filter(|t| !t.is_empty() && t.len() < 64)
                    .unwrap_or("upstream_error");
                let param = err_obj
                    .and_then(|e| e.get("param").cloned())
                    .filter(|p| p.is_null() || p.is_string())
                    .unwrap_or(Value::Null);
                let code = err_obj
                    .and_then(|e| e.get("code").cloned())
                    .filter(|c| c.is_string() || c.is_i64() || c.is_u64() || c.is_null())
                    .unwrap_or(Value::from(fallback_code));
                return json!({
                    "error": {
                        "message": clean,
                        "type": err_type,
                        "param": param,
                        "code": code,
                    }
                });
            }
        }
    }
    json!({
        "error": {
            "message": format!("Upstream request failed (HTTP {})", fallback_code),
            "type": "upstream_error",
            "param": Value::Null,
            "code": fallback_code,
        }
    })
}

async fn read_body_bounded(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, reqwest::Error> {
    let mut out: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(item) = stream.next().await {
        let chunk = item?;
        let remaining = max_bytes.saturating_sub(out.len());
        if chunk.len() > remaining {
            out.extend_from_slice(&chunk[..remaining]);
            break;
        }
        out.extend_from_slice(&chunk);
        if out.len() >= max_bytes {
            break;
        }
    }
    Ok(out)
}

async fn models_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let Some(caller) = caller_identity(&cfg, &headers).await else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Authentication required",
            "unauthorized",
        );
    };
    let fut = cfg
        .client
        .get(format!("{}/openai/v1/models", cfg.api_base))
        .bearer_auth(&caller.key)
        .send();
    let resp = match tokio::time::timeout(cfg.models_timeout, fut).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "models proxy upstream transport error");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Model service unavailable",
                "upstream_unreachable",
            );
        }
        Err(_) => {
            tracing::warn!("models proxy upstream header timeout");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Model service timed out",
                "upstream_timeout",
            );
        }
    };

    let status = resp.status();
    let read_fut = read_body_bounded(resp, MAX_MODELS_BODY);
    let raw = match tokio::time::timeout(cfg.models_timeout, read_fut).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "models proxy failed reading upstream body");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Failed reading model service response",
                "upstream_error",
            );
        }
        Err(_) => {
            tracing::warn!("models proxy upstream body read timed out");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Timed out reading model service response",
                "upstream_timeout",
            );
        }
    };

    if !status.is_success() {
        tracing::warn!(status = %status, "models proxy upstream non-success status");
        let body = sanitize_error_body(status, &raw, &cfg.api_base);
        return json_response(status, body);
    }

    match serde_json::from_slice::<Value>(&raw) {
        Ok(val) => json_response(StatusCode::OK, val),
        Err(err) => {
            tracing::warn!(error = %err, "models proxy upstream returned invalid JSON");
            error_response(
                StatusCode::BAD_GATEWAY,
                "Model service returned an invalid response",
                "upstream_invalid_json",
            )
        }
    }
}

async fn keys_upstream_request(
    cfg: &AppCfg,
    method: reqwest::Method,
    upstream_path: &str,
    bearer: &str,
    json_body: Option<Value>,
) -> Response {
    let url = format!("{}{}", cfg.api_base, upstream_path);
    let mut req_b = cfg.client.request(method, &url).bearer_auth(bearer);
    if let Some(b) = json_body {
        req_b = req_b.json(&b);
    }
    let resp = match tokio::time::timeout(cfg.models_timeout, req_b.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "keys proxy upstream transport error");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Model service unavailable",
                "upstream_unreachable",
            );
        }
        Err(_) => {
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Model service timed out",
                "upstream_timeout",
            );
        }
    };

    let status = resp.status();
    let raw = match tokio::time::timeout(
        cfg.models_timeout,
        read_body_bounded(resp, MAX_MODELS_BODY.min(256 * 1024)),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "keys proxy failed reading upstream body");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Failed reading model service response",
                "upstream_error",
            );
        }
        Err(_) => {
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Timed out reading model service response",
                "upstream_timeout",
            );
        }
    };

    if !status.is_success() {
        tracing::warn!(status = %status, "keys proxy upstream non-success status");
        let body = sanitize_error_body(status, &raw, &cfg.api_base);
        return json_response(status, body);
    }

    match serde_json::from_slice::<Value>(&raw) {
        Ok(val) => json_response(status, val),
        Err(err) => {
            tracing::warn!(error = %err, "keys proxy upstream returned invalid JSON");
            error_response(
                StatusCode::BAD_GATEWAY,
                "Model service returned an invalid response",
                "upstream_invalid_json",
            )
        }
    }
}

fn clean_key_name(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.chars().count() > 64 || t.chars().any(char::is_control) {
        None
    } else {
        Some(t.to_string())
    }
}

async fn list_keys_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let Some(caller) = caller_identity(&cfg, &headers).await else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Authentication required",
            "unauthorized",
        );
    };
    if rate_limited(&cfg, &format!("keys-list:{}", caller.sem_key), 120) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many key list requests, try again shortly",
            "rate_limited",
        );
    }
    keys_upstream_request(
        &cfg,
        reqwest::Method::GET,
        "/openai/v1/keys",
        &caller.key,
        None,
    )
    .await
}

async fn create_key_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let Some(caller) = caller_identity(&cfg, req.headers()).await else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Authentication required",
            "unauthorized",
        );
    };
    if rate_limited(&cfg, &format!("keys-create:{}", caller.sem_key), 30) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many key creation requests, try again shortly",
            "rate_limited",
        );
    }
    let body_bytes = match to_bytes(req.into_body(), 4096).await {
        Ok(b) => b,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Invalid request body",
                "invalid_body",
            );
        }
    };
    let name = serde_json::from_slice::<Value>(&body_bytes)
        .ok()
        .and_then(|v| v.get("name").and_then(Value::as_str).map(str::to_string))
        .and_then(|n| clean_key_name(&n));
    let Some(clean) = name else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Key name must be 1 to 64 non-control characters",
            "invalid_key_name",
        );
    };
    keys_upstream_request(
        &cfg,
        reqwest::Method::POST,
        "/openai/v1/keys",
        &caller.key,
        Some(json!({ "name": clean })),
    )
    .await
}

async fn revoke_key_proxy(
    State(cfg): State<Arc<AppCfg>>,
    axum::extract::Path(key_id): axum::extract::Path<String>,
    req: Request,
) -> Response {
    let Some(caller) = caller_identity(&cfg, req.headers()).await else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Authentication required",
            "unauthorized",
        );
    };
    if rate_limited(&cfg, &format!("keys-revoke:{}", caller.sem_key), 30) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many key revoke requests, try again shortly",
            "rate_limited",
        );
    }
    let valid_id = !key_id.is_empty()
        && key_id.len() <= 80
        && key_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid_id {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Invalid API key id",
            "invalid_key_id",
        );
    }
    keys_upstream_request(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/openai/v1/keys/{key_id}"),
        &caller.key,
        None,
    )
    .await
}

pub(crate) async fn upstream_json_proxy(
    cfg: &AppCfg,
    method: reqwest::Method,
    upstream_path: &str,
    bearer: Option<&str>,
    body_bytes: Option<Vec<u8>>,
    timeout_dur: Duration,
) -> Response {
    let url = format!("{}{}", cfg.api_base, upstream_path);
    let mut req_b = cfg.client.request(method, &url);
    if let Some(key) = bearer {
        req_b = req_b.bearer_auth(key);
    }
    if let Some(bytes) = body_bytes {
        req_b = req_b
            .header(header::CONTENT_TYPE, "application/json")
            .body(bytes);
    }
    let resp = match tokio::time::timeout(timeout_dur, req_b.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "ui proxy upstream transport error");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Model service unavailable",
                "upstream_unreachable",
            );
        }
        Err(_) => {
            tracing::warn!("ui proxy upstream request timed out");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Model service timed out",
                "upstream_timeout",
            );
        }
    };

    let status = resp.status();
    let raw = match tokio::time::timeout(timeout_dur, read_body_bounded(resp, MAX_PROXY_RESP_BODY))
        .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "ui proxy failed reading upstream body");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Failed reading model service response",
                "upstream_error",
            );
        }
        Err(_) => {
            tracing::warn!("ui proxy upstream body read timed out");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Timed out reading model service response",
                "upstream_timeout",
            );
        }
    };

    if !status.is_success() {
        let body = sanitize_error_body(status, &raw, &cfg.api_base);
        return json_response(status, body);
    }

    match serde_json::from_slice::<Value>(&raw) {
        Ok(val) => json_response(status, val),
        Err(err) => {
            tracing::warn!(error = %err, "ui proxy upstream returned invalid JSON");
            error_response(
                StatusCode::BAD_GATEWAY,
                "Model service returned an invalid response",
                "upstream_invalid_json",
            )
        }
    }
}

fn valid_resource_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_public_token(token: &str) -> bool {
    (16..=64).contains(&token.len()) && token.chars().all(|c| c.is_ascii_alphanumeric())
}

pub(crate) async fn read_json_object_body(
    req: Request,
    cap: usize,
) -> Result<(Vec<u8>, Map<String, Value>), Response> {
    let bytes = to_bytes(req.into_body(), cap).await.map_err(|_| {
        error_response(
            StatusCode::BAD_REQUEST,
            "Request body is too large or invalid",
            "body_too_large",
        )
    })?;
    let val: Value = serde_json::from_slice(&bytes).map_err(|_| {
        error_response(
            StatusCode::BAD_REQUEST,
            "Request body must be valid JSON",
            "invalid_json",
        )
    })?;
    let obj = val.as_object().cloned().ok_or_else(|| {
        error_response(
            StatusCode::BAD_REQUEST,
            "Request body must be a JSON object",
            "invalid_body",
        )
    })?;
    Ok((bytes.to_vec(), obj))
}

pub(crate) async fn require_caller(
    cfg: &AppCfg,
    headers: &HeaderMap,
) -> Result<CallerIdentity, Response> {
    caller_identity(cfg, headers).await.ok_or_else(|| {
        error_response(
            StatusCode::UNAUTHORIZED,
            "Authentication required",
            "unauthorized",
        )
    })
}

fn invalid_id_response(kind: &str) -> Response {
    error_response(
        StatusCode::BAD_REQUEST,
        &format!("Invalid {}", kind),
        "invalid_id",
    )
}

async fn list_chats_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/chats",
        Some(&caller.key),
        None,
        cfg.models_timeout,
    )
    .await
}

async fn sync_chats_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, MAX_SYNC_BODY).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/chats/sync",
        Some(&caller.key),
        Some(raw),
        cfg.models_timeout,
    )
    .await
}

async fn delete_chat_proxy(
    State(cfg): State<Arc<AppCfg>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("chat id");
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/api/v1/chats/{id}"),
        Some(&caller.key),
        None,
        cfg.models_timeout,
    )
    .await
}

async fn list_shares_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/shares",
        Some(&caller.key),
        None,
        cfg.models_timeout,
    )
    .await
}

async fn create_share_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, obj) = match read_json_object_body(req, MAX_SHARE_CREATE_BODY).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !obj.get("thread").is_some_and(Value::is_object) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Share request requires a thread object",
            "invalid_body",
        );
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/shares",
        Some(&caller.key),
        Some(raw),
        cfg.models_timeout,
    )
    .await
}

async fn delete_share_proxy(
    State(cfg): State<Arc<AppCfg>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("share id");
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/api/v1/shares/{id}"),
        Some(&caller.key),
        None,
        cfg.models_timeout,
    )
    .await
}

async fn list_files_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/files",
        Some(&caller.key),
        None,
        cfg.models_timeout,
    )
    .await
}

async fn upload_file_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, obj) = match read_json_object_body(req, MAX_FILE_UPLOAD_BODY).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let valid_name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(|s| {
            !s.trim().is_empty() && s.chars().count() <= 120 && !s.chars().any(char::is_control)
        })
        .unwrap_or(false);
    let valid_text = obj
        .get("content_text")
        .and_then(Value::as_str)
        .map(|s| !s.is_empty() && s.chars().count() <= 200_000)
        .unwrap_or(false);
    if !valid_name || !valid_text {
        return error_response(
            StatusCode::BAD_REQUEST,
            "File upload requires a name (1..120 characters) and content_text (1..200000 characters)",
            "invalid_file",
        );
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/files",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(35),
    )
    .await
}

async fn delete_file_proxy(
    State(cfg): State<Arc<AppCfg>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("file id");
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/api/v1/files/{id}"),
        Some(&caller.key),
        None,
        cfg.models_timeout,
    )
    .await
}

async fn rag_query_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, obj) = match read_json_object_body(req, MAX_RAG_BODY).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let valid_query = obj
        .get("query")
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty() && s.chars().count() <= 4_000)
        .unwrap_or(false);
    if !valid_query {
        return error_response(
            StatusCode::BAD_REQUEST,
            "RAG query requires a query string of 1 to 4000 characters",
            "invalid_query",
        );
    }
    if let Some(tk) = obj.get("top_k").filter(|v| !v.is_null()) {
        if !tk.as_i64().is_some_and(|n| (1..=10).contains(&n)) {
            return error_response(
                StatusCode::BAD_REQUEST,
                "top_k must be an integer between 1 and 10",
                "invalid_top_k",
            );
        }
    }
    if let Some(ids) = obj.get("doc_ids").filter(|v| !v.is_null()) {
        let ok = ids.as_array().is_some_and(|arr| {
            arr.len() <= 50
                && arr
                    .iter()
                    .all(|v| v.as_str().is_some_and(valid_resource_id))
        });
        if !ok {
            return error_response(
                StatusCode::BAD_REQUEST,
                "doc_ids must be an array of up to 50 valid document ids",
                "invalid_doc_ids",
            );
        }
    }
    if let Some(ids) = obj.get("collection_ids").filter(|v| !v.is_null()) {
        let ok = ids.as_array().is_some_and(|arr| {
            arr.len() <= 20
                && arr
                    .iter()
                    .all(|v| v.as_str().is_some_and(valid_resource_id))
        });
        if !ok {
            return error_response(
                StatusCode::BAD_REQUEST,
                "collection_ids must be an array of up to 20 valid collection ids",
                "invalid_collection_ids",
            );
        }
    }
    if let Some(ue) = obj.get("use_embeddings").filter(|v| !v.is_null()) {
        if !ue.is_boolean() {
            return error_response(
                StatusCode::BAD_REQUEST,
                "use_embeddings must be a boolean",
                "invalid_use_embeddings",
            );
        }
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/rag/query",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(25),
    )
    .await
}

async fn web_search_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if rate_limited(&cfg, &format!("websearch:{}", caller.sem_key), 30) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many web search requests, try again shortly",
            "rate_limited",
        );
    }
    let (raw, obj) = match read_json_object_body(req, MAX_WEB_SEARCH_BODY).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let valid_query = obj
        .get("query")
        .and_then(Value::as_str)
        .map(|s| {
            !s.trim().is_empty() && s.chars().count() <= 400 && !s.chars().any(char::is_control)
        })
        .unwrap_or(false);
    if !valid_query {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Web search requires a query of 1 to 400 non-control characters",
            "invalid_query",
        );
    }
    if let Some(mr) = obj.get("max_results").filter(|v| !v.is_null()) {
        if !mr.as_i64().is_some_and(|n| (1..=8).contains(&n)) {
            return error_response(
                StatusCode::BAD_REQUEST,
                "max_results must be an integer between 1 and 8",
                "invalid_max_results",
            );
        }
    }
    for field in ["allowed_domains", "blocked_domains"] {
        if let Some(domains) = obj.get(field).filter(|v| !v.is_null()) {
            let ok = domains.as_array().is_some_and(|arr| {
                arr.len() <= 20 && arr.iter().all(|d| d.as_str().is_some_and(valid_domain_str))
            });
            if !ok {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("{field} must be an array of up to 20 valid domain strings"),
                    "invalid_domains",
                );
            }
        }
    }
    if let Some(tr) = obj.get("time_range").filter(|v| !v.is_null()) {
        if !tr
            .as_str()
            .is_some_and(|s| matches!(s, "day" | "week" | "month" | "year"))
        {
            return error_response(
                StatusCode::BAD_REQUEST,
                "time_range must be one of day, week, month, year",
                "invalid_time_range",
            );
        }
    }
    for field in ["fetch_full", "redact_pii"] {
        if let Some(b) = obj.get(field).filter(|v| !v.is_null()) {
            if !b.is_boolean() {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("{field} must be a boolean"),
                    "invalid_boolean",
                );
            }
        }
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/tools/web_search",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(25),
    )
    .await
}

fn public_client_rate_limited(cfg: &AppCfg, req: &Request) -> bool {
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let client_ip = resolve_client_ip(peer_ip, req.headers(), &cfg.trusted_proxies);
    rate_limited(cfg, &format!("public-share:ip:{}", client_ip), 60)
}

async fn public_share_proxy(
    State(cfg): State<Arc<AppCfg>>,
    axum::extract::Path(token): axum::extract::Path<String>,
    req: Request,
) -> Response {
    if !valid_public_token(&token) {
        return error_response(
            StatusCode::NOT_FOUND,
            "Shared chat was not found or has been revoked",
            "not_found",
        );
    }
    if public_client_rate_limited(&cfg, &req) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many requests, try again shortly",
            "rate_limited",
        );
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        &format!("/api/v1/shares/public/{token}"),
        None,
        None,
        cfg.models_timeout,
    )
    .await
}

fn valid_domain_str(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

const KV_KIND_WHITELIST: [&str; 4] = ["persona", "routing_rule", "eval_suite", "eval_run"];

fn valid_kv_kind(kind: &str) -> bool {
    KV_KIND_WHITELIST.contains(&kind)
}

async fn read_optional_json_body(req: Request, cap: usize) -> Result<Option<Vec<u8>>, Response> {
    let ct_is_json = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase().starts_with("application/json"))
        .unwrap_or(false);
    let bytes = to_bytes(req.into_body(), cap).await.map_err(|_| {
        error_response(
            StatusCode::BAD_REQUEST,
            "Request body is too large or invalid",
            "body_too_large",
        )
    })?;
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(None);
    }
    if !ct_is_json {
        return Err(error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
            "unsupported_media_type",
        ));
    }
    let val: Value = serde_json::from_slice(&bytes).map_err(|_| {
        error_response(
            StatusCode::BAD_REQUEST,
            "Request body must be valid JSON",
            "invalid_json",
        )
    })?;
    if !val.is_object() {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "Request body must be a JSON object",
            "invalid_body",
        ));
    }
    Ok(Some(bytes.to_vec()))
}

async fn update_share_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("share id");
    }
    let (raw, _obj) = match read_json_object_body(req, 2 * 1024 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::PUT,
        &format!("/api/v1/shares/{id}"),
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(15),
    )
    .await
}

async fn public_share_comment_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(token): Path<String>,
    req: Request,
) -> Response {
    if !valid_public_token(&token) {
        return error_response(
            StatusCode::NOT_FOUND,
            "Shared chat was not found or has been revoked",
            "not_found",
        );
    }
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let client_ip = resolve_client_ip(peer_ip, req.headers(), &cfg.trusted_proxies);
    if rate_limited(&cfg, &format!("pubcmtip:{client_ip}"), 30)
        || rate_limited(&cfg, &format!("pubcmt:{}", token), 15)
    {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many comment attempts, try again shortly",
            "rate_limited",
        );
    }
    let (_raw, obj) = match read_json_object_body(req, 16 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let author = match obj.get("author").filter(|v| !v.is_null()) {
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                "Guest".to_string()
            } else {
                if t.chars().count() > 60 || t.chars().any(char::is_control) {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "author must be 1 to 60 non-control characters",
                        "invalid_author",
                    );
                }
                t.to_string()
            }
        }
        None => "Guest".to_string(),
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "author must be a string",
                "invalid_author",
            );
        }
    };
    let body_str = obj
        .get("body")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|b| !b.is_empty() && b.chars().count() <= 2000);
    let Some(body_str) = body_str else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "body must be 1 to 2000 characters",
            "invalid_comment_body",
        );
    };
    let payload = json!({ "author": author, "body": body_str })
        .to_string()
        .into_bytes();
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        &format!("/api/v1/shares/public/{token}/comments"),
        None,
        Some(payload),
        Duration::from_secs(10),
    )
    .await
}

async fn events_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let req_b = cfg
        .client
        .get(format!("{}/api/v1/events", cfg.api_base))
        .bearer_auth(&caller.key);
    let resp = match tokio::time::timeout(Duration::from_secs(15), req_b.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "events proxy upstream transport error");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Event stream unavailable",
                "upstream_unreachable",
            );
        }
        Err(_) => {
            tracing::warn!("events proxy upstream header timeout");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Event stream unavailable",
                "upstream_unreachable",
            );
        }
    };
    if !resp.status().is_success() {
        return error_response(
            StatusCode::BAD_GATEWAY,
            "Event stream unavailable",
            "upstream_unreachable",
        );
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(resp.bytes_stream()))
        .unwrap_or_else(|_| {
            error_response(
                StatusCode::BAD_GATEWAY,
                "Event stream unavailable",
                "upstream_unreachable",
            )
        })
}

async fn preferences_get_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/preferences",
        Some(&caller.key),
        None,
        Duration::from_secs(10),
    )
    .await
}

async fn preferences_put_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 512 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::PUT,
        "/api/v1/preferences",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(10),
    )
    .await
}

async fn backup_get_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/backup",
        Some(&caller.key),
        None,
        Duration::from_secs(20),
    )
    .await
}

async fn restore_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, MAX_RESTORE_BODY).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/restore",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(60),
    )
    .await
}

async fn kv_list_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(kind): Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_kv_kind(&kind) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "kind is not allowed",
            "invalid_kv_kind",
        );
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        &format!("/api/v1/kv/{kind}"),
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn kv_item_get_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path((kind, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_kv_kind(&kind) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "kind is not allowed",
            "invalid_kv_kind",
        );
    }
    if !valid_resource_id(&id) {
        return invalid_id_response("kv id");
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        &format!("/api/v1/kv/{kind}/{id}"),
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn kv_item_put_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path((kind, id)): Path<(String, String)>,
    req: Request,
) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_kv_kind(&kind) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "kind is not allowed",
            "invalid_kv_kind",
        );
    }
    if !valid_resource_id(&id) {
        return invalid_id_response("kv id");
    }
    let (raw, _obj) = match read_json_object_body(req, 2 * 1024 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::PUT,
        &format!("/api/v1/kv/{kind}/{id}"),
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(15),
    )
    .await
}

async fn kv_item_delete_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path((kind, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_kv_kind(&kind) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "kind is not allowed",
            "invalid_kv_kind",
        );
    }
    if !valid_resource_id(&id) {
        return invalid_id_response("kv id");
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/api/v1/kv/{kind}/{id}"),
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn feedback_get_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/feedback",
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn feedback_put_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 128 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::PUT,
        "/api/v1/feedback",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(15),
    )
    .await
}

async fn feedback_export_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/feedback/export",
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn admin_overview_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/admin/overview",
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn admin_quotas_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 16 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/admin/quotas",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(10),
    )
    .await
}

async fn schedules_list_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/schedules",
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn schedules_create_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/schedules",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(15),
    )
    .await
}

async fn schedule_update_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("schedule id");
    }
    let (raw, _obj) = match read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::PUT,
        &format!("/api/v1/schedules/{id}"),
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(15),
    )
    .await
}

async fn schedule_delete_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("schedule id");
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/api/v1/schedules/{id}"),
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn schedule_run_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("schedule id");
    }
    let body = match read_optional_json_body(req, 64 * 1024).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        &format!("/api/v1/schedules/{id}/run"),
        Some(&caller.key),
        body,
        Duration::from_secs(30),
    )
    .await
}

async fn collections_list_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/collections",
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn collections_create_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/collections",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(15),
    )
    .await
}

async fn collection_update_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("collection id");
    }
    let (raw, _obj) = match read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::PUT,
        &format!("/api/v1/collections/{id}"),
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(15),
    )
    .await
}

async fn collection_delete_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("collection id");
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/api/v1/collections/{id}"),
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn mcp_servers_list_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/mcp/servers",
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn mcp_servers_create_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/mcp/servers",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(15),
    )
    .await
}

async fn mcp_server_update_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("MCP server id");
    }
    let (raw, _obj) = match read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::PUT,
        &format!("/api/v1/mcp/servers/{id}"),
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(15),
    )
    .await
}

async fn mcp_server_delete_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("MCP server id");
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/api/v1/mcp/servers/{id}"),
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn mcp_server_test_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !valid_resource_id(&id) {
        return invalid_id_response("MCP server id");
    }
    let body = match read_optional_json_body(req, 64 * 1024).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        &format!("/api/v1/mcp/servers/{id}/test"),
        Some(&caller.key),
        body,
        Duration::from_secs(30),
    )
    .await
}

async fn mcp_tools_list_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 32 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/mcp/tools/list",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(20),
    )
    .await
}

async fn mcp_call_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 256 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/mcp/call",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(30),
    )
    .await
}

async fn openapi_import_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, MAX_OPENAPI_IMPORT_BODY).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/tools/openapi/import",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(25),
    )
    .await
}

async fn openapi_list_proxy(State(cfg): State<Arc<AppCfg>>, headers: HeaderMap) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::GET,
        "/api/v1/tools/openapi",
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn openapi_delete_proxy(
    State(cfg): State<Arc<AppCfg>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !is_safe_tool_name(&name) {
        return invalid_id_response("tool name");
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::DELETE,
        &format!("/api/v1/tools/openapi/{name}"),
        Some(&caller.key),
        None,
        Duration::from_secs(15),
    )
    .await
}

async fn openapi_call_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, _obj) = match read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/tools/openapi/call",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(20),
    )
    .await
}

async fn run_code_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, obj) = match read_json_object_body(req, 256 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let code_ok = obj
        .get("code")
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty() && s.chars().count() <= 50_000)
        .unwrap_or(false);
    if !code_ok {
        return error_response(
            StatusCode::BAD_REQUEST,
            "code must be a non-empty string of at most 50000 characters",
            "invalid_code",
        );
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/api/v1/tools/run_code",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(50),
    )
    .await
}

async fn audio_transcriptions_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, obj) = match read_json_object_body(req, MAX_TRANSCRIPTION_BODY).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let valid_audio = obj
        .get("audioBase64")
        .and_then(Value::as_str)
        .map(|s| !s.is_empty() && s.len() <= 22_000_000)
        .unwrap_or(false);
    if !valid_audio {
        return error_response(
            StatusCode::BAD_REQUEST,
            "audioBase64 must be a non-empty base64 string up to 22000000 characters",
            "invalid_audio",
        );
    }
    upstream_json_proxy(
        &cfg,
        reqwest::Method::POST,
        "/openai/v1/audio/transcriptions",
        Some(&caller.key),
        Some(raw),
        Duration::from_secs(95),
    )
    .await
}

fn valid_speech_voice(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 60
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
}

async fn audio_speech_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let caller = match require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (raw, obj) = match read_json_object_body(req, MAX_SPEECH_BODY).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let valid_input = obj
        .get("input")
        .and_then(Value::as_str)
        .map(|s| {
            let t = s.trim();
            !t.is_empty() && t.chars().count() <= 8000
        })
        .unwrap_or(false);
    if !valid_input {
        return error_response(
            StatusCode::BAD_REQUEST,
            "input must be a string of 1 to 8000 characters",
            "invalid_input",
        );
    }
    if let Some(voice) = obj.get("voice").filter(|v| !v.is_null()) {
        if !voice.as_str().is_some_and(valid_speech_voice) {
            return error_response(
                StatusCode::BAD_REQUEST,
                "voice must be a safe string of at most 60 characters",
                "invalid_voice",
            );
        }
    }
    if let Some(speed) = obj.get("speed").filter(|v| !v.is_null()) {
        if !speed
            .as_f64()
            .is_some_and(|f| f.is_finite() && (0.5..=2.0).contains(&f))
        {
            return error_response(
                StatusCode::BAD_REQUEST,
                "speed must be a number between 0.5 and 2.0",
                "invalid_speed",
            );
        }
    }

    let url = format!("{}/openai/v1/audio/speech", cfg.api_base);
    let send_fut = cfg
        .client
        .post(&url)
        .bearer_auth(&caller.key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(raw)
        .send();
    let resp = match tokio::time::timeout(Duration::from_secs(95), send_fut).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "speech proxy upstream transport error");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Text-to-speech service unavailable",
                "upstream_unreachable",
            );
        }
        Err(_) => {
            tracing::warn!("speech proxy upstream header timeout");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Text-to-speech service unavailable",
                "upstream_timeout",
            );
        }
    };

    let status = resp.status();
    let ct_header = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let raw_bytes = match tokio::time::timeout(
        Duration::from_secs(95),
        read_body_bounded(resp, 32 * 1024 * 1024),
    )
    .await
    {
        Ok(Ok(b)) => b,
        _ => {
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Failed reading text-to-speech response",
                "upstream_error",
            );
        }
    };

    if !status.is_success() {
        let body = sanitize_error_body(status, &raw_bytes, &cfg.api_base);
        return json_response(status, body);
    }

    let ct_value = ct_header
        .and_then(|s| HeaderValue::from_str(&s).ok())
        .unwrap_or_else(|| HeaderValue::from_static("audio/wav"));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ct_value)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(raw_bytes))
        .unwrap_or_else(|_| {
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to build audio response",
                "internal_error",
            )
        })
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn share_html_response(status: StatusCode, html: String) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Body::from(html))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn format_comment_date(created_at_ms: i64) -> String {
    let secs = created_at_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let day_secs = secs.rem_euclid(86_400);
    let hh = day_secs / 3600;
    let mm = (day_secs % 3600) / 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02} {hh:02}:{mm:02} UTC")
}

fn render_shared_html(data: &Value, token: &str) -> String {
    let title = data
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Shared chat");
    let model = data.get("model").and_then(Value::as_str).unwrap_or("");
    let live = data.get("live").and_then(Value::as_bool).unwrap_or(false);
    let mut body = String::new();
    body.push_str(&format!(
        "<header class=\"share-header\"><h1>{}</h1>{}</header>",
        escape_html(title),
        if model.is_empty() {
            String::new()
        } else {
            format!("<p class=\"share-model\">Model: {}</p>", escape_html(model))
        }
    ));
    if live {
        body.push_str("<p id=\"shared-live-badge\" class=\"share-live-badge\">Live view: updates automatically every 5 seconds.</p>");
    }
    if let Some(sys) = data
        .get("systemPrompt")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        body.push_str(&format!(
            "<details class=\"thinking share-system\"><summary>System prompt</summary><div class=\"share-content\">{}</div></details>",
            escape_html(sys)
        ));
    }
    body.push_str("<section class=\"share-messages\" id=\"shared-messages\">");
    if let Some(msgs) = data.get("messages").and_then(Value::as_array) {
        for m in msgs {
            let Some(mo) = m.as_object() else { continue };
            let label = match mo.get("role").and_then(Value::as_str) {
                Some("user") => "User",
                Some("assistant") => "Assistant",
                _ => continue,
            };
            let role = if label == "User" { "user" } else { "assistant" };
            let content = mo.get("content").and_then(Value::as_str).unwrap_or("");
            body.push_str(&format!(
                "<div class=\"share-msg {}\"><div class=\"share-role\">{}</div><div class=\"share-content\">{}</div>",
                role,
                label,
                escape_html(content)
            ));
            if let Some(reasoning) = mo
                .get("reasoning")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                body.push_str(&format!(
                    "<details class=\"thinking\"><summary>Thinking</summary><div class=\"share-content\">{}</div></details>",
                    escape_html(reasoning)
                ));
            }
            body.push_str("</div>");
        }
    }
    body.push_str("</section>");

    body.push_str("<section class=\"share-comments\" id=\"shared-comments\" aria-label=\"Comments\"><h2>Comments</h2><ul id=\"shared-comments-list\" class=\"share-comments-list\">");
    if let Some(comments) = data.get("comments").and_then(Value::as_array) {
        for c in comments {
            let Some(co) = c.as_object() else { continue };
            let author = co
                .get("author")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Guest");
            let comment_body = co.get("body").and_then(Value::as_str).unwrap_or("");
            let date_str = co
                .get("created_at")
                .and_then(Value::as_i64)
                .map(format_comment_date)
                .unwrap_or_default();
            body.push_str(&format!(
                "<li class=\"share-comment-item\"><span class=\"share-comment-author\">{}</span><span class=\"share-comment-date\">{}</span><p class=\"share-comment-body\">{}</p></li>",
                escape_html(author),
                escape_html(&date_str),
                escape_html(comment_body)
            ));
        }
    }
    body.push_str("</ul><form id=\"shared-comment-form\" class=\"share-comment-form\"><label for=\"shared-comment-author\">Name</label><input id=\"shared-comment-author\" type=\"text\" maxlength=\"60\" placeholder=\"Your name (optional)\" autocomplete=\"off\"/><label for=\"shared-comment-body\">Comment</label><textarea id=\"shared-comment-body\" rows=\"3\" maxlength=\"2000\" placeholder=\"Add a comment...\" required></textarea><button id=\"shared-comment-submit\" type=\"submit\">Post comment</button></form><div id=\"shared-comment-status\" role=\"status\" aria-live=\"polite\"></div><p class=\"share-comments-note\">Comments are visible to anyone with this link.</p></section>");

    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"/><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"/><title>{} - CowabungaAI</title><link rel=\"stylesheet\" href=\"/style.css\"></head><body class=\"share-page\" data-share-token=\"{}\" data-live=\"{}\"><main class=\"share-container\">{}<footer class=\"share-footer\">© 2026 CowauingaAI</footer><p class=\"share-open-row\"><a class=\"share-open-link\" href=\"/\">Open CowabungaAI</a></p></main><script src=\"/shared.js\" defer></script></body></html>",
        escape_html(title),
        escape_html(token),
        if live { "true" } else { "false" },
        body
    )
}

fn render_share_not_found_html() -> String {
    "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"/><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"/><title>Shared chat not found - CowabungaAI</title><link rel=\"stylesheet\" href=\"/style.css\"></head><body class=\"share-page\"><main class=\"share-container\"><header class=\"share-header\"><h1>Shared chat not found</h1><p class=\"share-model\">status 404</p></header><div class=\"share-msg assistant\"><div class=\"share-content\">This shared chat could not be found, has been revoked, or is temporarily unavailable.</div></div><footer class=\"share-footer\">© 2026 CowauingaAI</footer><p class=\"share-open-row\"><a class=\"share-open-link\" href=\"/\">Open CowabungaAI</a></p></main></body></html>".to_string()
}

async fn shared_page_handler(
    State(cfg): State<Arc<AppCfg>>,
    axum::extract::Path(token): axum::extract::Path<String>,
    req: Request,
) -> Response {
    if !valid_public_token(&token) {
        return share_html_response(StatusCode::NOT_FOUND, render_share_not_found_html());
    }
    if public_client_rate_limited(&cfg, &req) {
        return share_html_response(
            StatusCode::TOO_MANY_REQUESTS,
            "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"/><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"/><title>Too many requests - CowabungaAI</title><link rel=\"stylesheet\" href=\"/style.css\"></head><body class=\"share-page\"><main class=\"share-container\"><header class=\"share-header\"><h1>Too many requests</h1><p class=\"share-model\">status 429</p></header><div class=\"share-msg assistant\"><div class=\"share-content\">Please wait a moment and reload this shared chat.</div></div><footer class=\"share-footer\">© 2026 CowauingaAI</footer><p class=\"share-open-row\"><a class=\"share-open-link\" href=\"/\">Open CowabungaAI</a></p></main></body></html>".to_string(),
        );
    }
    let url = format!("{}/api/v1/shares/public/{}", cfg.api_base, token);
    let send_fut = cfg.client.get(&url).send();
    let resp = match tokio::time::timeout(Duration::from_secs(10), send_fut).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "shared page upstream fetch transport error");
            return share_html_response(StatusCode::NOT_FOUND, render_share_not_found_html());
        }
        Err(_) => {
            return share_html_response(StatusCode::NOT_FOUND, render_share_not_found_html());
        }
    };
    if resp.status() != reqwest::StatusCode::OK {
        return share_html_response(StatusCode::NOT_FOUND, render_share_not_found_html());
    }
    let raw = match tokio::time::timeout(
        Duration::from_secs(10),
        read_body_bounded(resp, MAX_PROXY_RESP_BODY),
    )
    .await
    {
        Ok(Ok(b)) => b,
        _ => return share_html_response(StatusCode::NOT_FOUND, render_share_not_found_html()),
    };
    match serde_json::from_slice::<Value>(&raw) {
        Ok(val) if val.is_object() => {
            share_html_response(StatusCode::OK, render_shared_html(&val, &token))
        }
        _ => share_html_response(StatusCode::NOT_FOUND, render_share_not_found_html()),
    }
}

fn is_safe_tool_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn clean_tool_calls(raw: &Value) -> Result<Vec<Value>, String> {
    let arr = raw
        .as_array()
        .ok_or_else(|| "tool_calls must be an array".to_string())?;
    if arr.len() > 16 {
        return Err("tool_calls must contain at most 16 items".to_string());
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item
            .as_object()
            .ok_or_else(|| "each tool_call must be an object".to_string())?;
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.chars().count() <= 128)
            .ok_or_else(|| "tool_call id must be 1 to 128 characters".to_string())?;
        if let Some(t) = obj.get("type").filter(|v| !v.is_null()) {
            if t.as_str() != Some("function") {
                return Err("tool_call type must be function".to_string());
            }
        }
        let func = obj
            .get("function")
            .and_then(Value::as_object)
            .ok_or_else(|| "tool_call function must be an object".to_string())?;
        let name = func
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| is_safe_tool_name(s))
            .ok_or_else(|| "tool_call function name is invalid".to_string())?;
        let arguments = func
            .get("arguments")
            .and_then(Value::as_str)
            .filter(|s| s.chars().count() <= 16_000)
            .ok_or_else(|| {
                "tool_call arguments must be a string up to 16000 characters".to_string()
            })?;
        out.push(json!({
            "id": id,
            "type": "function",
            "function": { "name": name, "arguments": arguments }
        }));
    }
    Ok(out)
}

fn is_valid_image_url(url: &str) -> bool {
    let is_data = url.starts_with("data:image/png;base64,")
        || url.starts_with("data:image/jpeg;base64,")
        || url.starts_with("data:image/webp;base64,");
    if is_data {
        return url.chars().count() <= 8_000_000;
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        return url.chars().count() <= 2048;
    }
    false
}

pub fn build_allowlisted_payload(
    body: &Value,
    default_model: &str,
    max_messages: usize,
    max_message_chars: usize,
    max_total_chars: usize,
    max_tokens_cap: i64,
    default_max_tokens: i64,
) -> Result<Value, String> {
    let obj = body
        .as_object()
        .ok_or_else(|| "request body must be a JSON object".to_string())?;
    let mut clean = Map::new();

    match obj.get("model") {
        None | Some(Value::Null) => {
            clean.insert("model".into(), Value::String(default_model.to_string()));
        }
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                clean.insert("model".into(), Value::String(default_model.to_string()));
            } else if s.len() > 200 || s.chars().any(char::is_control) {
                return Err("model is invalid".to_string());
            } else {
                clean.insert("model".into(), Value::String(s.clone()));
            }
        }
        _ => return Err("model must be a string".to_string()),
    }

    let msgs = obj
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| "messages must be an array".to_string())?;
    if msgs.is_empty() {
        return Err("messages must not be empty".to_string());
    }
    if msgs.len() > max_messages {
        return Err(format!("messages count exceeds limit of {}", max_messages));
    }
    let mut total_chars = 0usize;
    let mut clean_msgs = Vec::with_capacity(msgs.len());
    for m in msgs {
        let mo = m
            .as_object()
            .ok_or_else(|| "each message must be an object".to_string())?;
        let role = mo
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| "message role must be a string".to_string())?;
        if !matches!(role, "system" | "user" | "assistant" | "developer" | "tool") {
            return Err("message role is not allowed".to_string());
        }

        let mut cleaned_tcs: Option<Vec<Value>> = None;
        if let Some(tc_raw) = mo.get("tool_calls").filter(|v| !v.is_null()) {
            if role != "assistant" {
                return Err("tool_calls are only allowed on assistant messages".to_string());
            }
            cleaned_tcs = Some(clean_tool_calls(tc_raw)?);
        }

        let mut chars: usize = 0;
        let clean_content: Value = match mo.get("content") {
            Some(Value::String(s)) => {
                chars = s.chars().count();
                Value::String(s.clone())
            }
            None | Some(Value::Null)
                if role == "assistant" && cleaned_tcs.as_ref().is_some_and(|t| !t.is_empty()) =>
            {
                Value::Null
            }
            Some(Value::Array(parts)) if role == "user" => {
                if parts.len() > 16 {
                    return Err("user content array must have at most 16 parts".to_string());
                }
                let mut clean_parts = Vec::with_capacity(parts.len());
                for part in parts {
                    let po = part
                        .as_object()
                        .ok_or_else(|| "content part must be an object".to_string())?;
                    match po.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let text = po
                                .get("text")
                                .and_then(Value::as_str)
                                .ok_or_else(|| "text part requires string text".to_string())?;
                            chars += text.chars().count();
                            clean_parts.push(json!({ "type": "text", "text": text }));
                        }
                        Some("image_url") => {
                            let url = po
                                .get("image_url")
                                .and_then(|iu| iu.get("url"))
                                .and_then(Value::as_str)
                                .filter(|u| is_valid_image_url(u))
                                .ok_or_else(|| {
                                    "image_url part has an invalid or oversized url".to_string()
                                })?;
                            clean_parts.push(json!({
                                "type": "image_url",
                                "image_url": { "url": url }
                            }));
                        }
                        _ => {
                            return Err("content part type must be text or image_url".to_string());
                        }
                    }
                }
                Value::Array(clean_parts)
            }
            _ => return Err("message content must be a string for this role".to_string()),
        };

        if chars > max_message_chars {
            return Err(format!(
                "message exceeds maximum length of {} characters",
                max_message_chars
            ));
        }
        total_chars += chars;
        if total_chars > max_total_chars {
            return Err("total prompt size exceeds limit".to_string());
        }

        let mut cm = Map::new();
        cm.insert("role".into(), Value::String(role.to_string()));
        cm.insert("content".into(), clean_content);
        if let Some(tcs) = cleaned_tcs {
            cm.insert("tool_calls".into(), Value::Array(tcs));
        }
        if role == "tool" {
            let tid = mo
                .get("tool_call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.chars().count() <= 128)
                .ok_or_else(|| {
                    "tool message requires tool_call_id of 1 to 128 characters".to_string()
                })?;
            cm.insert("tool_call_id".into(), Value::String(tid.to_string()));
        }
        clean_msgs.push(Value::Object(cm));
    }
    clean.insert("messages".into(), Value::Array(clean_msgs));

    if let Some(v) = obj.get("tools").filter(|v| !v.is_null()) {
        let arr = v
            .as_array()
            .ok_or_else(|| "tools must be an array".to_string())?;
        if arr.len() > 16 {
            return Err("tools must contain at most 16 items".to_string());
        }
        let mut clean_tools = Vec::with_capacity(arr.len());
        for item in arr {
            let tobj = item
                .as_object()
                .ok_or_else(|| "each tool must be an object".to_string())?;
            if tobj.get("type").and_then(Value::as_str) != Some("function") {
                return Err("tool type must be function".to_string());
            }
            let fobj = tobj
                .get("function")
                .and_then(Value::as_object)
                .ok_or_else(|| "tool function must be an object".to_string())?;
            let name = fobj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| is_safe_tool_name(s))
                .ok_or_else(|| "tool function name is invalid".to_string())?;
            let mut fclean = Map::new();
            fclean.insert("name".into(), Value::String(name.to_string()));
            if let Some(d) = fobj.get("description").filter(|v| !v.is_null()) {
                let ds = d
                    .as_str()
                    .filter(|s| s.chars().count() <= 1024)
                    .ok_or_else(|| {
                        "tool description must be a string up to 1024 characters".to_string()
                    })?;
                fclean.insert("description".into(), Value::String(ds.to_string()));
            }
            if let Some(p) = fobj.get("parameters").filter(|v| !v.is_null()) {
                if !p.is_object() {
                    return Err("tool parameters must be a JSON object".to_string());
                }
                let serialized = serde_json::to_string(p)
                    .map_err(|_| "tool parameters could not be serialized".to_string())?;
                if serialized.len() > 16_384 {
                    return Err("tool parameters exceed 16384 bytes".to_string());
                }
                fclean.insert("parameters".into(), p.clone());
            }
            clean_tools.push(json!({ "type": "function", "function": Value::Object(fclean) }));
        }
        clean.insert("tools".into(), Value::Array(clean_tools));
    }

    if let Some(v) = obj.get("tool_choice").filter(|v| !v.is_null()) {
        match v {
            Value::String(s) if matches!(s.as_str(), "auto" | "none" | "required") => {
                clean.insert("tool_choice".into(), Value::String(s.clone()));
            }
            Value::Object(o) if o.get("type").and_then(Value::as_str) == Some("function") => {
                let name = o
                    .get("function")
                    .and_then(Value::as_object)
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .filter(|n| is_safe_tool_name(n))
                    .ok_or_else(|| "tool_choice function name is invalid".to_string())?;
                clean.insert(
                    "tool_choice".into(),
                    json!({
                        "type": "function",
                        "function": { "name": name }
                    }),
                );
            }
            _ => {
                return Err(
                    "tool_choice must be auto, none, required, or a function object".to_string(),
                );
            }
        }
    }

    if let Some(v) = obj.get("parallel_tool_calls").filter(|v| !v.is_null()) {
        let b = v
            .as_bool()
            .ok_or_else(|| "parallel_tool_calls must be a boolean".to_string())?;
        clean.insert("parallel_tool_calls".into(), Value::Bool(b));
    }

    if let Some(v) = obj.get("response_format").filter(|v| !v.is_null()) {
        let rf_obj = v
            .as_object()
            .ok_or_else(|| "response_format must be a JSON object".to_string())?;
        let rf_type = rf_obj
            .get("type")
            .and_then(Value::as_str)
            .filter(|t| matches!(*t, "json_object" | "json_schema"))
            .ok_or_else(|| "response_format.type must be json_object or json_schema".to_string())?;
        let rf_serialized = serde_json::to_string(v)
            .map_err(|_| "response_format could not be serialized".to_string())?;
        if rf_serialized.len() > 65_536 {
            return Err("response_format exceeds 65536 bytes".to_string());
        }
        let mut clean_rf = Map::new();
        clean_rf.insert("type".into(), Value::String(rf_type.to_string()));
        if rf_type == "json_schema" {
            let js_obj = rf_obj
                .get("json_schema")
                .and_then(Value::as_object)
                .ok_or_else(|| "response_format.json_schema must be an object".to_string())?;
            let name = js_obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| is_safe_tool_name(n))
                .ok_or_else(|| {
                    "response_format.json_schema.name must be 1 to 64 safe characters".to_string()
                })?;
            let schema = js_obj
                .get("schema")
                .filter(|sv| sv.is_object())
                .ok_or_else(|| {
                    "response_format.json_schema.schema must be an object".to_string()
                })?;
            let schema_ser = serde_json::to_string(schema)
                .map_err(|_| "json_schema.schema could not be serialized".to_string())?;
            if schema_ser.len() > 32_768 {
                return Err("json_schema.schema exceeds 32768 bytes".to_string());
            }
            let mut clean_js = Map::new();
            clean_js.insert("name".into(), Value::String(name.to_string()));
            clean_js.insert("schema".into(), schema.clone());
            if let Some(desc) = js_obj.get("description").and_then(Value::as_str) {
                if desc.chars().count() <= 1024 {
                    clean_js.insert("description".into(), Value::String(desc.to_string()));
                }
            }
            if let Some(strict) = js_obj.get("strict").and_then(Value::as_bool) {
                clean_js.insert("strict".into(), Value::Bool(strict));
            }
            clean_rf.insert("json_schema".into(), Value::Object(clean_js));
        }
        clean.insert("response_format".into(), Value::Object(clean_rf));
    }

    let max_tokens = match obj.get("max_tokens") {
        None | Some(Value::Null) => default_max_tokens,
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| "max_tokens must be an integer".to_string())?;
            if n < 1 {
                return Err("max_tokens must be >= 1".to_string());
            }
            n.min(max_tokens_cap)
        }
    };
    clean.insert("max_tokens".into(), Value::from(max_tokens));

    if let Some(v) = obj.get("temperature").filter(|v| !v.is_null()) {
        let f = v
            .as_f64()
            .filter(|f| f.is_finite() && (0.0..=2.0).contains(f))
            .ok_or_else(|| "temperature must be a number between 0 and 2".to_string())?;
        clean.insert("temperature".into(), Value::from(f));
    }
    if let Some(v) = obj.get("top_p").filter(|v| !v.is_null()) {
        let f = v
            .as_f64()
            .filter(|f| f.is_finite() && *f > 0.0 && *f <= 1.0)
            .ok_or_else(|| "top_p must be greater than 0 and at most 1".to_string())?;
        clean.insert("top_p".into(), Value::from(f));
    }
    if let Some(v) = obj.get("top_k").filter(|v| !v.is_null()) {
        let k = v
            .as_i64()
            .filter(|k| (0..=200).contains(k))
            .ok_or_else(|| "top_k must be an integer between 0 and 200".to_string())?;
        clean.insert("top_k".into(), Value::from(k));
    }
    for field in ["frequency_penalty", "presence_penalty"] {
        if let Some(v) = obj.get(field).filter(|v| !v.is_null()) {
            let f = v
                .as_f64()
                .filter(|f| f.is_finite() && (-2.0..=2.0).contains(f))
                .ok_or_else(|| format!("{field} must be a number between -2 and 2"))?;
            clean.insert(field.into(), Value::from(f));
        }
    }
    if let Some(v) = obj.get("seed").filter(|v| !v.is_null()) {
        let n = v
            .as_u64()
            .filter(|n| *n <= u64::from(u32::MAX))
            .ok_or_else(|| "seed must be a non-negative integer up to 4294967295".to_string())?;
        clean.insert("seed".into(), Value::from(n));
    }
    if let Some(v) = obj.get("stop").filter(|v| !v.is_null()) {
        let items: Vec<String> = match v {
            Value::String(s) => vec![s.clone()],
            Value::Array(arr) => arr
                .iter()
                .map(|x| {
                    x.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| "stop entries must be strings".to_string())
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err("stop must be a string or an array of strings".to_string()),
        };
        if items.is_empty() || items.len() > 4 || items.iter().any(|s| s.is_empty()) {
            return Err("stop must contain 1 to 4 non-empty sequences".to_string());
        }
        if items.iter().any(|s| s.chars().count() > 256) {
            return Err("each stop sequence must be at most 256 characters".to_string());
        }
        clean.insert(
            "stop".into(),
            Value::Array(items.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(v) = obj.get("reasoning_effort").filter(|v| !v.is_null()) {
        let s = v
            .as_str()
            .filter(|s| matches!(*s, "low" | "high" | "xhigh" | "off" | "none"))
            .ok_or_else(|| {
                "reasoning_effort must be one of low, high, xhigh, off, none".to_string()
            })?;
        clean.insert("reasoning_effort".into(), Value::String(s.to_string()));
    }
    if let Some(v) = obj.get("stream_options").filter(|v| !v.is_null()) {
        let so = v
            .as_object()
            .ok_or_else(|| "stream_options must be an object".to_string())?;
        let mut clean_so = Map::new();
        if so.contains_key("include_usage") {
            let b = so
                .get("include_usage")
                .and_then(Value::as_bool)
                .ok_or_else(|| "stream_options.include_usage must be a boolean".to_string())?;
            clean_so.insert("include_usage".into(), Value::Bool(b));
        }
        clean.insert("stream_options".into(), Value::Object(clean_so));
    }
    if let Some(v) = obj.get("stream") {
        if !v.is_boolean() {
            return Err("stream must be a boolean".to_string());
        }
    }
    clean.insert("stream".into(), Value::Bool(true));
    if let Some(v) = obj.get("runId").filter(|v| !v.is_null()) {
        let s = v
            .as_str()
            .ok_or_else(|| "runId must be a string".to_string())?;
        if !(6..=80).contains(&s.len())
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("runId must be 6..80 alphanumeric, '-' or '_' characters".to_string());
        }
        clean.insert("runId".into(), Value::String(s.to_string()));
    }
    if let Some(v) = obj.get("background").filter(|v| !v.is_null()) {
        let b = v
            .as_bool()
            .ok_or_else(|| "background must be a boolean".to_string())?;
        clean.insert("background".into(), Value::Bool(b));
    }
    if let Some(v) = obj.get("schemaStrict").filter(|v| !v.is_null()) {
        let b = v
            .as_bool()
            .ok_or_else(|| "schemaStrict must be a boolean".to_string())?;
        clean.insert("schemaStrict".into(), Value::Bool(b));
    }
    Ok(Value::Object(clean))
}

fn sse_error_bytes(message: &str) -> Bytes {
    let payload = json!({
        "error": {
            "message": message,
            "type": "upstream_error",
            "param": Value::Null,
            "code": "stream_interrupted",
        }
    })
    .to_string();
    Bytes::from(format!("data: {}\n\n", payload))
}

struct StreamState {
    stream: futures::stream::BoxStream<'static, Result<Bytes, reqwest::Error>>,
    idle_timeout: Duration,
    deadline: Instant,
    finished: bool,
    _global_permit: tokio::sync::OwnedSemaphorePermit,
    _caller_permit: tokio::sync::OwnedSemaphorePermit,
}

async fn chat_proxy(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    let Some(caller) = caller_identity(&cfg, req.headers()).await else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Authentication required",
            "unauthorized",
        );
    };
    let rate_key = format!("chat:{}", caller.sem_key);
    if rate_limited(&cfg, &rate_key, cfg.chat_rate_limit) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Request rate limit exceeded, try again shortly",
            "rate_limited",
        );
    }

    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !content_type.starts_with("application/json") {
        return error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
            "unsupported_media_type",
        );
    }

    let global_permit = match cfg.global_sem.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            return error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "Server is at maximum concurrent generations, try again shortly",
                "concurrency_limit",
            );
        }
    };
    let caller_sem = caller_semaphore(&cfg, &caller.sem_key);
    let caller_permit = match caller_sem.try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            return error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many concurrent generations for this user, try again shortly",
                "concurrency_limit",
            );
        }
    };

    let traceparent_header = ensure_traceparent_header(req.headers());
    let body_bytes = match to_bytes(req.into_body(), MAX_CHAT_BODY).await {
        Ok(b) => b,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Request body is too large or invalid",
                "body_too_large",
            );
        }
    };
    let parsed: Value = match serde_json::from_slice(&body_bytes) {
        Ok(v) => v,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Request body must be valid JSON",
                "invalid_json",
            );
        }
    };
    let payload = match build_allowlisted_payload(
        &parsed,
        &cfg.default_model,
        cfg.max_messages,
        cfg.max_message_chars,
        cfg.max_total_chars,
        cfg.max_tokens_cap,
        cfg.default_max_tokens,
    ) {
        Ok(p) => p,
        Err(msg) => return error_response(StatusCode::BAD_REQUEST, &msg, "invalid_request"),
    };

    let fut = cfg
        .client
        .post(format!("{}/openai/v1/chat/completions", cfg.api_base))
        .bearer_auth(&caller.key)
        .header("traceparent", &traceparent_header)
        .json(&payload)
        .send();
    let resp = match tokio::time::timeout(cfg.chat_header_timeout, fut).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "chat proxy upstream transport error");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "Model service unavailable",
                "upstream_unreachable",
            );
        }
        Err(_) => {
            tracing::warn!("chat proxy upstream header acquisition timed out");
            return error_response(
                StatusCode::GATEWAY_TIMEOUT,
                "Model service timed out before starting response",
                "upstream_timeout",
            );
        }
    };

    let status = resp.status();
    if !status.is_success() {
        tracing::warn!(status = %status, "chat proxy upstream non-success status");
        let read_fut = read_body_bounded(resp, MAX_ERROR_BODY);
        let raw = tokio::time::timeout(Duration::from_secs(5), read_fut)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let body = sanitize_error_body(status, &raw, &cfg.api_base);
        return json_response(status, body);
    }

    let stream_state = StreamState {
        stream: resp.bytes_stream().boxed(),
        idle_timeout: cfg.stream_idle_timeout,
        deadline: Instant::now() + cfg.stream_max_duration,
        finished: false,
        _global_permit: global_permit,
        _caller_permit: caller_permit,
    };

    let out_stream = unfold(stream_state, |mut st| async move {
        if st.finished {
            return None;
        }
        let now = Instant::now();
        if now >= st.deadline {
            st.finished = true;
            return Some((
                Ok::<Bytes, Infallible>(sse_error_bytes("Response deadline exceeded")),
                st,
            ));
        }
        let remaining = st.deadline.saturating_duration_since(now);
        let wait = st.idle_timeout.min(remaining);
        match tokio::time::timeout(wait, st.stream.next()).await {
            Ok(Some(Ok(chunk))) => Some((Ok(chunk), st)),
            Ok(Some(Err(err))) => {
                tracing::warn!(error = %err, "chat proxy upstream stream read error");
                st.finished = true;
                Some((
                    Ok(sse_error_bytes(
                        "Upstream stream interrupted before completion",
                    )),
                    st,
                ))
            }
            Ok(None) => None,
            Err(_) => {
                st.finished = true;
                if remaining <= st.idle_timeout {
                    tracing::warn!("chat proxy stream exceeded overall deadline");
                    Some((Ok(sse_error_bytes("Response deadline exceeded")), st))
                } else {
                    tracing::warn!("chat proxy stream idle timeout");
                    Some((
                        Ok(sse_error_bytes("Upstream stream stalled (idle timeout)")),
                        st,
                    ))
                }
            }
        }
    });

    let mut resp_out = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(out_stream))
        .unwrap_or_else(|_| {
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to start response stream",
                "internal_error",
            )
        });
    resp_out.headers_mut().remove("content-length");
    resp_out
}

pub fn default_bind_addr(raw: Option<String>) -> String {
    raw.unwrap_or_else(|| "127.0.0.1:3000".to_string())
}

pub async fn serve_from_env() {
    init_tracing();
    let cfg = Arc::new(AppCfg::from_env());
    let bind_addr = default_bind_addr(env::var("COWABUNGA_UI_BIND").ok());
    let app = build_router(cfg);
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .expect("failed to bind UI listener");
    let local = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| bind_addr.clone());
    tracing::info!("CowabungaAI Rust WebUI listening on {}", local);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .expect("UI server error");
}

const CSS: &str = include_str!("style.css");
const JS: &str = include_str!("app.js");
const PACK3_LOGIC_JS: &str = include_str!("pack3_logic.js");
const PACK3_CHAT_JS: &str = include_str!("pack3_chat.js");
const PACK3_ADMIN_JS: &str = include_str!("pack3_admin.js");
const SHARED_JS: &str = include_str!("shared.js");
const PACK4_SECURITY_CSS: &str = include_str!("pack4_security.css");
const PACK4_RUNS_CSS: &str = include_str!("pack4_runs.css");
const PACK4_OBSERVABILITY_CSS: &str = include_str!("pack4_observability.css");

const MANIFEST_JSON: &str = r##"{"name":"CowabungaAI","short_name":"CowabungaAI","start_url":"/","scope":"/","display":"standalone","background_color":"#0f1117","theme_color":"#0f1117","description":"Local-first AI chat with branching, tools, and multi-model orchestration","icons":[{"src":"/icon.svg","sizes":"any","type":"image/svg+xml","purpose":"any maskable"}]}"##;

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" role="img" aria-label="CowabungaAI">
  <rect width="512" height="512" rx="112" fill="#0f1117"/>
  <path d="M96 248c40-48 80-48 120 0s80 48 120 0 64-40 80-16" fill="none" stroke="#4fd1c5" stroke-width="36" stroke-linecap="round"/>
  <path d="M96 316c40-48 80-48 120 0s80 48 120 0 64-40 80-16" fill="none" stroke="#38bdf8" stroke-width="36" stroke-linecap="round"/>
  <circle cx="256" cy="160" r="26" fill="#4fd1c5"/>
</svg>"##;

const SERVICE_WORKER_JS: &str = r#"var CACHE_NAME = 'cowabunga-shell-v3';
var PRECACHE_URLS = [
  '/style.css',
  '/icon.svg',
  '/app.js',
  '/pack3_logic.js',
  '/pack3_chat.js',
  '/pack3_admin.js',
  '/manifest.webmanifest'
];
var BYPASS_PREFIXES = ['/ui-api/', '/api/', '/login', '/logout', '/openai/'];

self.addEventListener('install', function (event) {
  event.waitUntil(
    caches.open(CACHE_NAME).then(function (cache) {
      return Promise.all(PRECACHE_URLS.map(function (url) {
        return cache.add(url).catch(function () {});
      }));
    }).then(function () { return self.skipWaiting(); })
  );
});

self.addEventListener('activate', function (event) {
  event.waitUntil(
    caches.keys().then(function (keys) {
      return Promise.all(keys.map(function (key) {
        if (key !== CACHE_NAME) return caches.delete(key);
        return Promise.resolve(false);
      }));
    }).then(function () { return self.clients.claim(); })
  );
});

function isBypassed(url, request) {
  for (var i = 0; i < BYPASS_PREFIXES.length; i++) {
    if (url.pathname.indexOf(BYPASS_PREFIXES[i]) === 0) return true;
  }
  var accept = request.headers.get('accept') || '';
  if (accept.indexOf('text/event-stream') !== -1) return true;
  return false;
}

function networkFirstNavigation(request) {
  return fetch(request).then(function (response) {
    if (response && response.ok) {
      var clone = response.clone();
      caches.open(CACHE_NAME).then(function (cache) {
        cache.put('/', clone);
      }).catch(function () {});
    }
    return response;
  }).catch(function () {
    return caches.match('/').then(function (cached) {
      return cached || new Response('Offline', { status: 503, statusText: 'Offline' });
    });
  });
}

function networkFirstStatic(request) {
  return fetch(request).then(function (response) {
    if (response && response.ok) {
      var clone = response.clone();
      caches.open(CACHE_NAME).then(function (cache) {
        cache.put(request, clone);
      }).catch(function () {});
    }
    return response;
  }).catch(function () {
    return caches.match(request).then(function (cached) {
      return cached || Response.error();
    });
  });
}

self.addEventListener('fetch', function (event) {
  var request = event.request;
  if (!request || request.method !== 'GET') return;
  var url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  if (isBypassed(url, request)) return;

  if (request.mode === 'navigate') {
    event.respondWith(networkFirstNavigation(request));
    return;
  }
  if (PRECACHE_URLS.indexOf(url.pathname) !== -1) {
    event.respondWith(networkFirstStatic(request));
  }
});
"#;

const LOGIN_HTML: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8"/>
  <meta name="viewport" content="width=device-width, initial-scale=1"/>
  <title>Sign in - CowabungaAI</title>
  <link rel="stylesheet" href="/style.css"/>
</head>
<body class="login-body">
  <main class="login-card">
    <h1>CowabungaAI</h1>
    <p class="sub">Sign in with your CowabungaAI API key to start chatting.</p>
    <form id="login-form" method="post" action="/login">
      <label for="api-key">API key</label>
      <input id="api-key" name="api_key" type="password" autocomplete="current-password" required minlength="1" maxlength="512" placeholder="cb-... or your API key"/>
      <button id="login-submit" type="submit">Sign in</button>
      <p id="login-error" class="login-error" role="alert" hidden></p>
    </form>
    <p class="hint">Your key is verified with the CowabungaAI API and stored only in server memory for this session.</p>
  </main>
  <footer class="login-footer">© 2026 CowauingaAI</footer>
  <script>
    (function () {
      const form = document.getElementById('login-form');
      const input = document.getElementById('api-key');
      const btn = document.getElementById('login-submit');
      const errEl = document.getElementById('login-error');
      form.addEventListener('submit', async function (e) {
        e.preventDefault();
        if (btn.disabled) return;
        let navigating = false;
        errEl.hidden = true;
        btn.disabled = true;
        btn.textContent = 'Signing in...';
        form.setAttribute('aria-busy', 'true');
        try {
          const r = await fetch('/login', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ api_key: input.value.trim() })
          });
          if (r.ok) {
            navigating = true;
            window.location.assign('/');
            return;
          }
          const data = await r.json().catch(function () { return null; });
          errEl.textContent = (data && data.error && data.error.message) || ('Sign in failed (HTTP ' + r.status + ')');
          errEl.hidden = false;
        } catch (err) {
          errEl.textContent = 'Could not reach the server. Try again.';
          errEl.hidden = false;
        } finally {
          if (!navigating) {
            btn.disabled = false;
            btn.textContent = 'Sign in';
            form.setAttribute('aria-busy', 'false');
          }
        }
      });
    })();
  </script>
</body>
</html>"##;

#[cfg(test)]
mod unit_tests {
    use super::*;

    fn session_with_key(key: &str, offset: Duration, past: bool) -> Session {
        let now = tokio::time::Instant::now();
        let exp = if past { now - offset } else { now + offset };
        Session {
            api_key: key.to_string(),
            expires_at: exp,
        }
    }

    #[test]
    fn sha256_known_vectors_and_key_sem_key_format() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_ne!(sha256_hex(b"user-a-key"), sha256_hex(b"user-b-key"));
        assert_eq!(sha256_hex(b"same-key"), sha256_hex(b"same-key"));
    }

    #[test]
    fn cidr_parsing_and_rightmost_untrusted_xff_walk() {
        assert_eq!(
            parse_cidr_list("10.0.0.0/8, 192.168.1.0/24, ::1/128").len(),
            3
        );
        assert!(CidrBlock::parse("10.0.0.0/33").is_none());
        let c = CidrBlock::parse("10.0.0.0/8").unwrap();
        assert!(c.contains("10.1.2.3".parse().unwrap()));
        assert!(!c.contains("11.0.0.1".parse().unwrap()));

        let trusted = parse_cidr_list("10.0.0.0/8");
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("198.51.100.99, 203.0.113.7, 10.0.0.2"),
        );
        let resolved = resolve_client_ip("10.0.0.1".parse().unwrap(), &headers, &trusted);
        assert_eq!(
            resolved.to_string(),
            "203.0.113.7",
            "walk from rightmost untrusted hop skipping leftmost spoof"
        );

        // Untrusted direct peer never consults XFF even with trusted list non-empty.
        let untrusted_headers = HeaderMap::new();
        let mut h2 = untrusted_headers.clone();
        h2.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));
        let direct = resolve_client_ip("203.0.113.200".parse().unwrap(), &h2, &trusted);
        assert_eq!(direct.to_string(), "203.0.113.200");
        assert_eq!(
            resolve_client_ip("203.0.113.200".parse().unwrap(), &untrusted_headers, &[])
                .to_string(),
            "203.0.113.200"
        );
    }

    #[test]
    fn session_bounded_insert_cap_sweep_and_eviction_order() {
        let cap = 20usize;
        let mut map = HashMap::new();
        for i in 0..(cap + 50) {
            let s = session_with_key("k", Duration::from_secs(3600 + i as u64), false);
            insert_session_bounded(&mut map, format!("tok-{i}"), s, cap);
            assert!(map.len() <= cap);
        }

        // Abandoned expired sessions never presented are swept by insert.
        let mut map2 = HashMap::new();
        for i in 0..30 {
            map2.insert(
                format!("exp-{i}"),
                session_with_key("old", Duration::from_secs(60), true),
            );
        }
        for i in 0..5 {
            map2.insert(
                format!("live-{i}"),
                session_with_key("active-key", Duration::from_secs(3600), false),
            );
        }
        insert_session_bounded(
            &mut map2,
            "fresh".to_string(),
            session_with_key("fresh-key", Duration::from_secs(3600), false),
            100,
        );
        assert!(
            !map2.keys().any(|k| k.starts_with("exp-")),
            "all expired abandoned sessions removed by insert-time sweep"
        );
        assert!(map2.keys().all(|k| k.starts_with("live-") || k == "fresh"));

        // When full of active sessions, oldest-expiry sessions are evicted first.
        let mut map3 = HashMap::new();
        for i in 0..5 {
            let ttl = Duration::from_secs((i + 1) * 1000);
            map3.insert(format!("sess-{i}"), session_with_key("k", ttl, false));
        }
        let shortest_exp = map3["sess-0"].expires_at;
        insert_session_bounded(
            &mut map3,
            "new-sess".to_string(),
            session_with_key("k", Duration::from_secs(99_000), false),
            5,
        );
        assert_eq!(map3.len(), 5);
        assert!(
            !map3.contains_key("sess-0"),
            "oldest-expiry session evicted first"
        );
        assert!(map3.contains_key("sess-4") && map3.contains_key("new-sess"));
        let _ = shortest_exp;

        // Per-key session pruning keeps newest sessions per API key.
        let mut map4 = HashMap::new();
        for i in 0..10 {
            map4.insert(
                format!("ka-{i}"),
                session_with_key("keyA", Duration::from_secs(1000 + i * 100), false),
            );
        }
        map4.insert(
            "kb-0".to_string(),
            session_with_key("keyB", Duration::from_secs(500), false),
        );
        prune_key_sessions(&mut map4, "keyA", 3);
        assert_eq!(map4.keys().filter(|k| k.starts_with("ka-")).count(), 2);
        assert!(map4.contains_key("ka-9") && map4.contains_key("ka-8"));
        assert!(map4.contains_key("kb-0"));
    }

    #[test]
    fn session_expiry_sweep_with_simulated_clock_without_presenting_tokens() {
        let base_now = tokio::time::Instant::now();
        let mut map = HashMap::new();
        for i in 0..40 {
            map.insert(
                format!("expired-{i}"),
                Session {
                    api_key: "abandoned".to_string(),
                    expires_at: base_now + Duration::from_secs(SESSION_TTL_SECS),
                },
            );
        }
        map.insert(
            "still-active".to_string(),
            Session {
                api_key: "active-user".to_string(),
                expires_at: base_now + Duration::from_secs(SESSION_TTL_SECS * 3),
            },
        );
        let later_now = base_now + Duration::from_secs(SESSION_TTL_SECS + 60);
        insert_session_bounded_at(
            &mut map,
            "fresh-login".to_string(),
            Session {
                api_key: "new-user".to_string(),
                expires_at: later_now + Duration::from_secs(3600),
            },
            1000,
            later_now,
        );
        assert_eq!(
            map.len(),
            2,
            "expired sessions removed by insert sweep without presenting their tokens"
        );
        assert!(!map.contains_key("expired-0") && !map.contains_key("expired-39"));
        assert!(map.contains_key("still-active") && map.contains_key("fresh-login"));
    }

    #[tokio::test]
    async fn session_short_ttl_lazy_validation_real_clock() {
        let cfg = AppCfg::new("http://127.0.0.1:1".to_string(), "m".to_string());
        lock_map(&cfg.sessions).insert(
            "short-ttl".to_string(),
            Session {
                api_key: "k".to_string(),
                expires_at: tokio::time::Instant::now() + Duration::from_millis(40),
            },
        );
        assert!(valid_session_for_key(&cfg, "short-ttl").is_some());
        tokio::time::sleep(Duration::from_millis(90)).await;
        assert!(
            valid_session_for_key(&cfg, "short-ttl").is_none(),
            "expired token rejected and removed on lookup"
        );
        assert!(!lock_map(&cfg.sessions).contains_key("short-ttl"));
    }

    #[tokio::test]
    async fn logout_removes_exact_token_only() {
        let cfg = Arc::new(AppCfg::new(
            "http://127.0.0.1:1".to_string(),
            "m".to_string(),
        ));
        lock_map(&cfg.sessions).insert(
            "tok-keep".to_string(),
            session_with_key("k1", Duration::from_secs(3600), false),
        );
        lock_map(&cfg.sessions).insert(
            "tok-remove".to_string(),
            session_with_key("k2", Duration::from_secs(3600), false),
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("cb_session=tok-remove"),
        );
        let resp = logout_handler(State(cfg.clone()), headers).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let map = lock_map(&cfg.sessions);
        assert!(!map.contains_key("tok-remove"));
        assert!(map.contains_key("tok-keep"));
    }

    #[tokio::test]
    async fn rate_buckets_hard_cap_on_25000_distinct_keys_and_window_reset() {
        let mut cfg = AppCfg::new("http://127.0.0.1:1".to_string(), "m".to_string());
        cfg.max_rate_buckets = 64;
        cfg.rate_window = Duration::from_secs(60);
        for i in 0..25_000usize {
            let _ = rate_limited(&cfg, &format!("bucket-{i}"), 5);
            if i % 500 == 0 {
                assert!(
                    lock_map(&cfg.rate_buckets).len() <= 64,
                    "rate_buckets capped mid-loop at i={i}"
                );
            }
        }
        assert!(lock_map(&cfg.rate_buckets).len() <= 64);

        // Same key respects max_hits then resets after window expiry.
        let mut cfg2 = AppCfg::new("http://127.0.0.1:1".to_string(), "m".to_string());
        cfg2.rate_window = Duration::from_secs(60);
        assert!(!rate_limited(&cfg2, "same", 2));
        assert!(!rate_limited(&cfg2, "same", 2));
        assert!(rate_limited(&cfg2, "same", 2));
    }

    #[test]
    fn default_limits_and_context_window_values() {
        let cfg = AppCfg::new("http://127.0.0.1:1".to_string(), "m".to_string());
        assert_eq!(cfg.login_rate_limit, 15, "login rate limit value preserved");
        assert_eq!(cfg.max_sessions, MAX_SESSIONS);
        assert_eq!(cfg.global_sem.available_permits(), 8);
        assert_eq!(cfg.per_caller_concurrency, 6);
        assert_eq!(cfg.chat_rate_limit, 90);
        assert_eq!(cfg.context_window, DEFAULT_CONTEXT_WINDOW);
        assert!(cfg.trusted_proxies.is_empty());
    }

    #[test]
    fn response_format_allowlist_accepts_valid_and_rejects_invalid() {
        let base = |rf: Value| {
            json!({
                "model": "m",
                "messages": [{"role": "user", "content": "hi"}],
                "response_format": rf
            })
        };
        let obj_ok = build_allowlisted_payload(
            &base(json!({"type": "json_object"})),
            "m",
            100,
            32_000,
            128_000,
            32_768,
            4096,
        )
        .expect("json_object response_format valid");
        assert_eq!(obj_ok["response_format"]["type"], "json_object");

        let schema_rf = json!({
            "type": "json_schema",
            "json_schema": {
                "name": "summary_v1",
                "description": "summary schema",
                "strict": true,
                "schema": {"type": "object", "properties": {"summary": {"type": "string"}}, "required": ["summary"]}
            }
        });
        let js_ok =
            build_allowlisted_payload(&base(schema_rf), "m", 100, 32_000, 128_000, 32_768, 4096)
                .expect("json_schema response_format valid");
        assert_eq!(
            js_ok["response_format"]["json_schema"]["name"],
            "summary_v1"
        );
        assert_eq!(
            js_ok["response_format"]["json_schema"]["schema"]["type"],
            "object"
        );

        for bad in [
            json!("json_object"),
            json!({"type": "text"}),
            json!({"type": "json_schema"}),
            json!({"type": "json_schema", "json_schema": {"name": "bad name!", "schema": {"type": "object"}}}),
            json!({"type": "json_schema", "json_schema": {"name": "", "schema": {"type": "object"}}}),
            json!({"type": "json_schema", "json_schema": {"name": "a".repeat(65), "schema": {"type": "object"}}}),
            json!({"type": "json_schema", "json_schema": {"name": "ok", "schema": "not-object"}}),
            json!({"type": "json_schema", "json_schema": {"name": "ok", "schema": {"data": "x".repeat(33_000)}}}),
        ] {
            assert!(
                build_allowlisted_payload(
                    &base(bad.clone()),
                    "m",
                    100,
                    32_000,
                    128_000,
                    32_768,
                    4096,
                )
                .is_err(),
                "expected response_format rejection for {bad}"
            );
        }
    }

    #[test]
    fn shared_html_escapes_token_messages_and_comments() {
        let data = json!({
            "title": "<script>alert(1)</script>",
            "model": "m1",
            "live": true,
            "messages": [{"role": "user", "content": "<script>x</script>"}],
            "comments": [{"author": "<b>eve</b>", "body": "<script>c</script>", "created_at": 1_700_000_000_000i64}]
        });
        let html = render_shared_html(&data, "a\"b");
        assert!(html.contains("data-share-token=\"a&quot;b\""));
        assert!(html.contains("data-live=\"true\""));
        assert!(html.contains("id=\"shared-messages\""));
        assert!(html.contains("id=\"shared-live-badge\""));
        assert!(html.contains("id=\"shared-comments-list\""));
        assert!(html.contains("<script src=\"/shared.js\" defer></script>"));
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(!html.contains("<script>x</script>"));
        assert!(!html.contains("<script>c</script>"));
        assert!(!html.contains("<b>eve</b>"));
        assert!(html.contains("&lt;script&gt;c&lt;/script&gt;"));
    }
}
