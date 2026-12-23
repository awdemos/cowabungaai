//! Passkey (WebAuthn) login and registration handlers plus security UI asset.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use base64::{
    Engine as _,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{Algorithm, DecodingKey};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use webauthn_rs::prelude::{
    CredentialID, Passkey, PasskeyRegistration, PublicKeyCredential, RegisterPublicKeyCredential,
    Webauthn, WebauthnBuilder,
};

use crate::server::AppCfg;

const FLOW_TTL_SECS: u64 = 300;
const MAX_PENDING_FLOWS: usize = 4096;
const RATE_WINDOW_SECS: u64 = 60;
const RATE_MAX_HITS: usize = 30;
const MAX_RATE_KEYS: usize = 4096;

struct PendingReg {
    state: PasskeyRegistration,
    user_id: String,
    label: String,
    expires_at: Instant,
}

struct PendingAuth {
    challenge: String,
    expires_at: Instant,
}

static PENDING_REG: OnceLock<Mutex<HashMap<String, PendingReg>>> = OnceLock::new();
static PENDING_AUTH: OnceLock<Mutex<HashMap<String, PendingAuth>>> = OnceLock::new();
static RATE_BUCKETS: OnceLock<Mutex<HashMap<String, VecDeque<Instant>>>> = OnceLock::new();

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn new_flow_id() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn internal_secret_ready(cfg: &AppCfg) -> bool {
    cfg.internal_session_secret
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
}

fn secret_unavailable_response() -> Response {
    crate::server::json_response(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error": "Passkey login requires persistent sessions to be enabled on the server"}),
    )
}

fn insert_pending_auth(flow_id: &str, entry: PendingAuth) {
    let map = PENDING_AUTH.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    guard.retain(|_, v| v.expires_at > now);
    while guard.len() >= MAX_PENDING_FLOWS {
        let oldest = guard
            .iter()
            .min_by_key(|(_, v)| v.expires_at)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                guard.remove(&k);
            }
            None => break,
        }
    }
    guard.insert(flow_id.to_string(), entry);
}

fn pop_pending_auth(flow_id: &str) -> Option<PendingAuth> {
    let map = PENDING_AUTH.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    guard.retain(|_, v| v.expires_at > now);
    guard.remove(flow_id)
}

fn insert_pending_reg(flow_id: &str, entry: PendingReg) {
    let map = PENDING_REG.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    guard.retain(|_, v| v.expires_at > now);
    while guard.len() >= MAX_PENDING_FLOWS {
        let oldest = guard
            .iter()
            .min_by_key(|(_, v)| v.expires_at)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                guard.remove(&k);
            }
            None => break,
        }
    }
    guard.insert(flow_id.to_string(), entry);
}

fn pop_pending_reg(flow_id: &str) -> Option<PendingReg> {
    let map = PENDING_REG.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    guard.retain(|_, v| v.expires_at > now);
    guard.remove(flow_id)
}

fn client_rate_key(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .unwrap_or("local")
        .to_string()
}

fn rate_limited(bucket_kind: &str, headers: &HeaderMap) -> bool {
    let key = format!("{bucket_kind}:{}", client_rate_key(headers));
    let map = RATE_BUCKETS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let window = Duration::from_secs(RATE_WINDOW_SECS);
    if guard.len() >= MAX_RATE_KEYS {
        guard.retain(|_, times| {
            times.retain(|t| now.duration_since(*t) < window);
            !times.is_empty()
        });
        while guard.len() >= MAX_RATE_KEYS {
            let oldest = guard
                .iter()
                .min_by_key(|(_, times)| times.front().copied())
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    guard.remove(&k);
                }
                None => break,
            }
        }
    }
    let times = guard.entry(key).or_default();
    times.retain(|t| now.duration_since(*t) < window);
    if times.len() >= RATE_MAX_HITS {
        return true;
    }
    times.push_back(now);
    false
}

fn rate_limit_response() -> Response {
    crate::server::json_response(
        StatusCode::TOO_MANY_REQUESTS,
        json!({"error": "Too many passkey attempts, try again shortly"}),
    )
}

fn rp_error(status: StatusCode, msg: &str) -> Response {
    crate::server::json_response(status, json!({"error": msg}))
}

fn strip_ipv6_brackets(h: &str) -> &str {
    h.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(h)
}

fn derive_rp_id_from_host(host: &str) -> String {
    let h = host.trim();
    if h.starts_with('[') {
        if let Some(end) = h.find(']') {
            return h[1..end].trim_end_matches('.').to_ascii_lowercase();
        }
    }
    if let Some((before, port)) = h.rsplit_once(':') {
        if !before.is_empty()
            && !before.contains(':')
            && !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
        {
            return before.trim_end_matches('.').to_ascii_lowercase();
        }
    }
    h.trim_end_matches('.').to_ascii_lowercase()
}

fn build_webauthn(rp_id: &str, origin: &url::Url) -> Result<Webauthn, Response> {
    match WebauthnBuilder::new(rp_id, origin) {
        Ok(builder) => builder.rp_name("CowabungaAI").build().map_err(|_| {
            rp_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not initialize WebAuthn",
            )
        }),
        Err(_) => {
            // IP-literal origins have no domain() in url::Url; build a localhost domain
            // Webauthn handle and override rpId in serialized options / verify directly.
            let fallback_origin = url::Url::parse("http://localhost").map_err(|_| {
                rp_error(StatusCode::INTERNAL_SERVER_ERROR, "Invalid fallback origin")
            })?;
            WebauthnBuilder::new("localhost", &fallback_origin)
                .map_err(|_| {
                    rp_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Could not initialize WebAuthn",
                    )
                })?
                .rp_name("CowabungaAI")
                .build()
                .map_err(|_| {
                    rp_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Could not initialize WebAuthn",
                    )
                })
        }
    }
}

fn rp_config_for(headers: &HeaderMap) -> Result<(String, url::Url, Webauthn), Response> {
    let host_raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("localhost");
    if host_raw.is_empty()
        || host_raw.len() > 255
        || host_raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(rp_error(StatusCode::BAD_REQUEST, "Invalid Host header"));
    }

    let rp_id = match std::env::var("WEBAUTHN_RP_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(env_rp) => {
            if env_rp.contains('/')
                || env_rp.chars().any(|c| c.is_control() || c.is_whitespace())
                || (env_rp.contains(':') && !env_rp.starts_with('['))
            {
                return Err(rp_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Invalid WEBAUTHN_RP_ID",
                ));
            }
            strip_ipv6_brackets(&env_rp)
                .trim_end_matches('.')
                .to_ascii_lowercase()
        }
        None => derive_rp_id_from_host(host_raw),
    };
    if rp_id.is_empty() {
        return Err(rp_error(StatusCode::BAD_REQUEST, "Could not derive RP ID"));
    }

    let origin_str = match std::env::var("WEBAUTHN_RP_ORIGIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(env_origin) => env_origin,
        None => {
            let scheme = if crate::server::is_forwarded_https(headers) {
                "https"
            } else {
                "http"
            };
            format!("{scheme}://{host_raw}")
        }
    };
    let origin = url::Url::parse(&origin_str).map_err(|_| {
        rp_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Invalid WebAuthn RP origin",
        )
    })?;
    let origin_host = strip_ipv6_brackets(origin.host_str().unwrap_or(""))
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if origin_host != rp_id
        || !(origin.path() == "/" || origin.path().is_empty())
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return Err(rp_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WebAuthn RP origin does not match RP ID",
        ));
    }

    if origin.scheme() == "http" && !matches!(rp_id.as_str(), "localhost" | "127.0.0.1" | "::1") {
        return Err(rp_error(
            StatusCode::BAD_REQUEST,
            "Passkeys require HTTPS or localhost",
        ));
    }

    let wa = build_webauthn(&rp_id, &origin)?;
    Ok((rp_id, origin, wa))
}

fn b64url_decode_any(s: &str) -> Option<Vec<u8>> {
    let t = s.trim();
    URL_SAFE_NO_PAD
        .decode(t)
        .ok()
        .or_else(|| URL_SAFE.decode(t).ok())
}

fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

fn sha256_bytes(data: &[u8]) -> Vec<u8> {
    let hex_str = crate::server::sha256_hex(data);
    hex_str
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| (hex_nibble(pair[0]) << 4) | hex_nibble(pair[1]))
        .collect()
}

fn read_der_len(der: &[u8], pos: &mut usize, end: usize) -> Option<usize> {
    if *pos >= end || *pos >= der.len() {
        return None;
    }
    let b = der[*pos];
    *pos += 1;
    if b & 0x80 == 0 {
        return Some(b as usize);
    }
    if b == 0x81 {
        if *pos >= end || *pos >= der.len() {
            return None;
        }
        let len = der[*pos] as usize;
        *pos += 1;
        return Some(len);
    }
    None
}

fn der_es256_to_raw(der: &[u8]) -> Option<Vec<u8>> {
    if der.len() < 8 || der[0] != 0x30 {
        return None;
    }
    let mut pos = 1usize;
    let seq_len = read_der_len(der, &mut pos, der.len())?;
    let seq_end = pos.checked_add(seq_len)?;
    if seq_end != der.len() {
        return None;
    }
    let mut raw = Vec::with_capacity(64);
    for _ in 0..2 {
        if pos >= seq_end || der[pos] != 0x02 {
            return None;
        }
        pos += 1;
        let len = read_der_len(der, &mut pos, seq_end)?;
        let int_end = pos.checked_add(len)?;
        if int_end > seq_end || len == 0 {
            return None;
        }
        let mut slice = &der[pos..int_end];
        if slice.len() == 33 && slice[0] == 0 {
            slice = &slice[1..];
        }
        if slice.is_empty() || slice.len() > 32 {
            return None;
        }
        raw.resize(raw.len() + (32 - slice.len()), 0);
        raw.extend_from_slice(slice);
        pos = int_end;
    }
    if pos != seq_end || raw.len() != 64 {
        return None;
    }
    Some(raw)
}

fn verify_assertion(
    reg: &PublicKeyCredential,
    passkey: &Passkey,
    expected_challenge: &str,
    rp_id: &str,
    origin: &url::Url,
    user_id: &str,
) -> Result<u64, ()> {
    if reg.type_ != "public-key" {
        return Err(());
    }
    let client_data: Value =
        serde_json::from_slice(reg.response.client_data_json.as_ref()).map_err(|_| ())?;
    if client_data.get("type").and_then(Value::as_str) != Some("webauthn.get") {
        return Err(());
    }
    let cd_challenge = client_data
        .get("challenge")
        .and_then(Value::as_str)
        .ok_or(())?;
    let cd_ch_bytes = b64url_decode_any(cd_challenge).ok_or(())?;
    let exp_ch_bytes = b64url_decode_any(expected_challenge).ok_or(())?;
    if cd_ch_bytes != exp_ch_bytes {
        return Err(());
    }
    let cd_origin = client_data
        .get("origin")
        .and_then(Value::as_str)
        .ok_or(())?;
    if cd_origin.trim_end_matches('/') != origin.as_str().trim_end_matches('/') {
        return Err(());
    }
    if client_data
        .get("crossOrigin")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(());
    }

    let auth_data = reg.response.authenticator_data.as_ref();
    if auth_data.len() < 37 {
        return Err(());
    }
    let expected_rp_hash = sha256_bytes(rp_id.as_bytes());
    if auth_data[..32] != expected_rp_hash[..] {
        return Err(());
    }
    let flags = auth_data[32];
    // User presence and user verification required; attestation flag forbidden in assertions.
    if flags & 0x01 == 0 || flags & 0x04 == 0 || flags & 0x40 != 0 {
        return Err(());
    }
    let counter =
        u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]) as u64;

    let expected_handle = Uuid::new_v5(&Uuid::NAMESPACE_URL, user_id.as_bytes());
    match reg.get_user_unique_id() {
        Some(uh) if !uh.is_empty() && uh == expected_handle.as_bytes() => {}
        _ => return Err(()),
    }

    let pk_val = serde_json::to_value(passkey).map_err(|_| ())?;
    let stored_counter = pk_val
        .pointer("/cred/counter")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if stored_counter > 0 && counter <= stored_counter {
        return Err(());
    }

    let ec2 = pk_val.pointer("/cred/cred/key/EC_EC2").ok_or(())?;
    let x_bytes = b64url_decode_any(ec2.get("x").and_then(Value::as_str).ok_or(())?).ok_or(())?;
    let y_bytes = b64url_decode_any(ec2.get("y").and_then(Value::as_str).ok_or(())?).ok_or(())?;
    if x_bytes.len() != 32 || y_bytes.len() != 32 {
        return Err(());
    }
    let mut sec1 = Vec::with_capacity(65);
    sec1.push(0x04);
    sec1.extend_from_slice(&x_bytes);
    sec1.extend_from_slice(&y_bytes);
    let decoding_key = DecodingKey::from_ec_der(&sec1);

    let raw_sig = der_es256_to_raw(reg.response.signature.as_ref()).ok_or(())?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(&raw_sig);
    let client_hash = sha256_bytes(reg.response.client_data_json.as_ref());
    let mut signed = Vec::with_capacity(auth_data.len() + client_hash.len());
    signed.extend_from_slice(auth_data);
    signed.extend_from_slice(&client_hash);

    match jsonwebtoken::crypto::verify(&sig_b64, &signed, &decoding_key, Algorithm::ES256) {
        Ok(true) => Ok(counter),
        _ => Err(()),
    }
}

fn validate_label(raw: Option<&str>) -> Result<String, Response> {
    let Some(s) = raw else {
        return Ok("Passkey".to_string());
    };
    let t = s.trim();
    if t.chars().count() > 80 || t.chars().any(char::is_control) {
        return Err(rp_error(StatusCode::BAD_REQUEST, "Invalid passkey label"));
    }
    if t.is_empty() {
        Ok("Passkey".to_string())
    } else {
        Ok(t.to_string())
    }
}

async fn read_optional_object_body(
    req: Request,
    cap: usize,
) -> Result<Map<String, Value>, Response> {
    let bytes = axum::body::to_bytes(req.into_body(), cap)
        .await
        .map_err(|_| rp_error(StatusCode::BAD_REQUEST, "Request body too large"))?;
    if bytes.is_empty() {
        return Ok(Map::new());
    }
    let val: Value = serde_json::from_slice(&bytes)
        .map_err(|_| rp_error(StatusCode::BAD_REQUEST, "Request body must be valid JSON"))?;
    val.as_object().cloned().ok_or_else(|| {
        rp_error(
            StatusCode::BAD_REQUEST,
            "Request body must be a JSON object",
        )
    })
}

async fn resolve_caller_user_id(cfg: &AppCfg, caller_key: &str) -> Option<String> {
    let url = format!("{}/api/v1/me", cfg.api_base.trim_end_matches('/'));
    let resp = tokio::time::timeout(
        Duration::from_secs(5),
        cfg.client.get(url).bearer_auth(caller_key).send(),
    )
    .await
    .ok()?
    .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = tokio::time::timeout(Duration::from_secs(5), resp.bytes())
        .await
        .ok()?
        .ok()?;
    if bytes.len() > 64 * 1024 {
        return None;
    }
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    val.get("userId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn decorate_login_html(_cfg: &AppCfg, html: String, _headers: &HeaderMap) -> String {
    let block = "<div class=\"passkey-login-box\" style=\"margin-bottom:1rem;text-align:center\"><button id=\"passkey-login-btn\" type=\"button\" style=\"width:100%;padding:0.65rem 1rem;border-radius:8px;background:#0f172a;border:1px solid #2dd4bf;color:#2dd4bf;font-weight:600;cursor:pointer\">Sign in with Passkey (Touch ID)</button><div id=\"passkey-login-status\" role=\"status\" style=\"margin-top:0.5rem;font-size:0.85rem;opacity:0.85\"></div></div>";
    let mut out = if html.contains("id=\"passkey-login-btn\"") {
        html
    } else {
        html.replacen("</form>", &format!("</form>{block}"), 1)
    };
    if !out.contains("/security_ui.js") {
        out = out.replacen(
            "</body>",
            "<script src=\"/security_ui.js\" type=\"module\"></script></body>",
            1,
        );
    }
    out
}

pub async fn security_ui_js() -> Response {
    crate::server::serve_static_js(include_str!("security_ui.js"))
}

pub async fn auth_start(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    if !internal_secret_ready(&cfg) {
        return secret_unavailable_response();
    }
    let headers = req.headers().clone();
    if rate_limited("auth_start", &headers) {
        return rate_limit_response();
    }
    let (rp_id, _origin, wa) = match rp_config_for(&headers) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Ok((rcr, _state)) = wa.start_passkey_authentication(&[]) else {
        return rp_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not start passkey sign-in",
        );
    };
    let Ok(mut options) = serde_json::to_value(&rcr) else {
        return rp_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not encode passkey options",
        );
    };
    if let Some(obj) = options.as_object_mut() {
        obj.insert("mediation".to_string(), Value::Null);
        if let Some(pk) = obj.get_mut("publicKey").and_then(Value::as_object_mut) {
            pk.insert("userVerification".to_string(), json!("required"));
            pk.remove("allowCredentials");
            pk.insert("rpId".to_string(), json!(rp_id));
        }
    }
    let challenge = options
        .pointer("/publicKey/challenge")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if challenge.is_empty() {
        return rp_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not generate passkey challenge",
        );
    }
    let flow_id = new_flow_id();
    insert_pending_auth(
        &flow_id,
        PendingAuth {
            challenge,
            expires_at: Instant::now() + Duration::from_secs(FLOW_TTL_SECS),
        },
    );
    crate::server::json_response(
        StatusCode::OK,
        json!({"flowId": flow_id, "options": options}),
    )
}

pub async fn auth_finish(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    if !internal_secret_ready(&cfg) {
        return secret_unavailable_response();
    }
    let headers = req.headers().clone();
    if rate_limited("auth_finish", &headers) {
        return rate_limit_response();
    }
    let is_https = crate::server::is_forwarded_https(&headers);
    let (_raw, obj) = match crate::server::read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(flow_id) = obj.get("flowId").and_then(Value::as_str) else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Passkey challenge is invalid or expired"}),
        );
    };
    let Some(cred_val) = obj.get("credential").cloned() else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Passkey challenge is invalid or expired"}),
        );
    };
    let Some(pending) = pop_pending_auth(flow_id) else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Passkey challenge is invalid or expired"}),
        );
    };

    let (rp_id, origin, _wa) = match rp_config_for(&headers) {
        Ok(v) => v,
        Err(_) => {
            return crate::server::json_response(
                StatusCode::UNAUTHORIZED,
                json!({"error": "Passkey sign-in failed"}),
            );
        }
    };

    let Ok(reg) = serde_json::from_value::<PublicKeyCredential>(cred_val) else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Invalid passkey assertion format"}),
        );
    };
    let cred_id_b64 = URL_SAFE_NO_PAD.encode(reg.get_credential_id());

    let cred_resp = crate::server::internal_session_call(
        &cfg,
        "/internal/passkeys/get",
        json!({"credId": cred_id_b64}),
    )
    .await;
    let mut passkey = match cred_resp {
        Some((status, val)) if status.is_success() => {
            let cred_obj = val.get("credential").filter(|v| v.is_object());
            let user_id = cred_obj
                .and_then(|c| c.get("userId"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let passkey_str = cred_obj
                .and_then(|c| c.get("passkeyJson"))
                .and_then(Value::as_str);
            match (user_id, passkey_str) {
                (Some(uid), Some(pj)) => match serde_json::from_str::<Passkey>(pj) {
                    Ok(pk) => (uid, pk),
                    Err(_) => {
                        return crate::server::json_response(
                            StatusCode::UNAUTHORIZED,
                            json!({"error": "Passkey sign-in failed"}),
                        );
                    }
                },
                _ => {
                    return crate::server::json_response(
                        StatusCode::UNAUTHORIZED,
                        json!({"error": "Passkey sign-in failed"}),
                    );
                }
            }
        }
        _ => {
            return crate::server::json_response(
                StatusCode::UNAUTHORIZED,
                json!({"error": "Passkey sign-in failed"}),
            );
        }
    };

    let counter = match verify_assertion(
        &reg,
        &passkey.1,
        &pending.challenge,
        &rp_id,
        &origin,
        &passkey.0,
    ) {
        Ok(c) => c,
        Err(_) => {
            return crate::server::json_response(
                StatusCode::UNAUTHORIZED,
                json!({"error": "Passkey sign-in failed"}),
            );
        }
    };
    let user_id = passkey.0.clone();

    if let Ok(mut pv) = serde_json::to_value(&passkey.1) {
        if let Some(c) = pv.pointer_mut("/cred/counter") {
            *c = json!(counter);
        }
        if let Ok(updated_pk) = serde_json::from_value::<Passkey>(pv) {
            passkey.1 = updated_pk;
            if let Ok(pj) = serde_json::to_string(&passkey.1) {
                let touch_res = crate::server::internal_session_call(
                    &cfg,
                    "/internal/passkeys/touch",
                    json!({"credId": cred_id_b64, "passkeyJson": pj}),
                )
                .await;
                if !matches!(&touch_res, Some((s, _)) if s.is_success()) {
                    tracing::warn!("passkey touch update did not confirm persistence");
                }
            }
        }
    }

    let mint = crate::server::internal_session_call(
        &cfg,
        "/internal/oidc/session",
        json!({
            "userId": user_id,
            "isAdmin": false,
            "keyName": "webui-passkey-session",
        }),
    )
    .await;
    let Some((status, val)) = mint else {
        return crate::server::json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "Could not create session credential"}),
        );
    };
    let api_key = val
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let api_key_id = val
        .get("apiKeyId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let (Some(api_key), Some(api_key_id)) = (api_key, api_key_id) else {
        return crate::server::json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "Could not create session credential"}),
        );
    };
    if !status.is_success() {
        return crate::server::json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "Could not create session credential"}),
        );
    }

    crate::server::create_session_cookie_response(
        &cfg,
        api_key.to_string(),
        &user_id,
        api_key_id,
        true,
        is_https,
    )
    .await
}

pub async fn register_start(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    if !internal_secret_ready(&cfg) {
        return secret_unavailable_response();
    }
    let headers = req.headers().clone();
    let caller = match crate::server::require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let Some(user_id) = resolve_caller_user_id(&cfg, &caller.key).await else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Could not resolve user for session"}),
        );
    };
    let (rp_id, _origin, wa) = match rp_config_for(&headers) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let obj = match read_optional_object_body(req, 16 * 1024).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let label = match validate_label(obj.get("label").and_then(Value::as_str)) {
        Ok(l) => l,
        Err(r) => return r,
    };

    let mut exclude: Vec<CredentialID> = Vec::new();
    if let Some((status, val)) = crate::server::internal_session_call(
        &cfg,
        "/internal/passkeys/list",
        json!({"userId": user_id}),
    )
    .await
    {
        if status.is_success() {
            if let Some(items) = val.get("credentials").and_then(Value::as_array) {
                for item in items {
                    if let Some(pj) = item.get("passkeyJson").and_then(Value::as_str) {
                        match serde_json::from_str::<Passkey>(pj) {
                            Ok(pk) => exclude.push(pk.cred_id().clone()),
                            Err(_) => {
                                tracing::warn!(
                                    "skipping unparseable stored passkey during exclude build"
                                )
                            }
                        }
                    }
                }
            }
        }
    }
    let exclude_opt = if exclude.is_empty() {
        None
    } else {
        Some(exclude)
    };
    let user_uuid = Uuid::new_v5(&Uuid::NAMESPACE_URL, user_id.as_bytes());
    let display_name = if label.is_empty() {
        "CowabungaAI User".to_string()
    } else {
        label.clone()
    };
    let Ok((ccr, state)) =
        wa.start_passkey_registration(user_uuid, &user_id, &display_name, exclude_opt)
    else {
        return rp_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not start passkey registration",
        );
    };
    let Ok(mut options) = serde_json::to_value(&ccr) else {
        return rp_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not encode passkey registration options",
        );
    };
    if let Some(pk) = options
        .pointer_mut("/publicKey")
        .and_then(Value::as_object_mut)
    {
        pk.insert("rpId".to_string(), json!(rp_id));
    }
    enforce_discoverable_registration_options(&mut options);

    let flow_id = new_flow_id();
    insert_pending_reg(
        &flow_id,
        PendingReg {
            state,
            user_id,
            label: label.clone(),
            expires_at: Instant::now() + Duration::from_secs(FLOW_TTL_SECS),
        },
    );
    crate::server::json_response(
        StatusCode::OK,
        json!({"flowId": flow_id, "options": options, "label": label}),
    )
}

pub async fn register_finish(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    if !internal_secret_ready(&cfg) {
        return secret_unavailable_response();
    }
    let headers = req.headers().clone();
    let caller = match crate::server::require_caller(&cfg, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let Some(user_id) = resolve_caller_user_id(&cfg, &caller.key).await else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Could not resolve user for session"}),
        );
    };
    let (_raw, obj) = match crate::server::read_json_object_body(req, 64 * 1024).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(flow_id) = obj.get("flowId").and_then(Value::as_str) else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Passkey registration expired or already used"}),
        );
    };
    let Some(pending) = pop_pending_reg(flow_id) else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Passkey registration expired or already used"}),
        );
    };
    if pending.user_id != user_id {
        return crate::server::json_response(
            StatusCode::FORBIDDEN,
            json!({"error": "Passkey registration belongs to a different user"}),
        );
    }

    let (_rp_id, _origin, wa) = match rp_config_for(&headers) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let label = match obj.get("label").and_then(Value::as_str) {
        Some(s) => match validate_label(Some(s)) {
            Ok(l) => l,
            Err(r) => return r,
        },
        None => pending.label.clone(),
    };
    let Some(cred_val) = obj.get("credential").cloned() else {
        return crate::server::json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "Invalid passkey registration format"}),
        );
    };
    let Ok(reg) = serde_json::from_value::<RegisterPublicKeyCredential>(cred_val) else {
        return crate::server::json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "Invalid passkey registration format"}),
        );
    };
    let Ok(passkey) = wa.finish_passkey_registration(&reg, &pending.state) else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Passkey registration verification failed"}),
        );
    };
    let cred_id_b64 = URL_SAFE_NO_PAD.encode(passkey.cred_id().as_ref());
    let Ok(passkey_json) = serde_json::to_string(&passkey) else {
        return crate::server::json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "Could not serialize passkey"}),
        );
    };

    let put = crate::server::internal_session_call(
        &cfg,
        "/internal/passkeys/put",
        json!({
            "credId": cred_id_b64,
            "userId": pending.user_id,
            "label": label,
            "passkeyJson": passkey_json,
            "createdAt": now_unix_ms(),
        }),
    )
    .await;
    match put {
        Some((status, _)) if status == StatusCode::CONFLICT => crate::server::json_response(
            StatusCode::CONFLICT,
            json!({"error": "Passkey is already registered or limit reached"}),
        ),
        Some((status, _)) if status.is_success() => crate::server::json_response(
            StatusCode::OK,
            json!({"ok": true, "credId": cred_id_b64, "label": label}),
        ),
        _ => crate::server::json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "Could not store passkey"}),
        ),
    }
}

pub async fn list_passkeys(State(cfg): State<Arc<AppCfg>>, req: Request) -> Response {
    if !internal_secret_ready(&cfg) {
        return secret_unavailable_response();
    }
    let caller = match crate::server::require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let Some(user_id) = resolve_caller_user_id(&cfg, &caller.key).await else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Could not resolve user for session"}),
        );
    };
    match crate::server::internal_session_call(
        &cfg,
        "/internal/passkeys/list",
        json!({"userId": user_id}),
    )
    .await
    {
        Some((status, val)) if status.is_success() => {
            let items: Vec<Value> = val
                .get("credentials")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let cred_id = c.get("credId")?.as_str()?;
                            Some(json!({
                                "credId": cred_id,
                                "label": c.get("label").and_then(Value::as_str).unwrap_or(""),
                                "createdAt": c.get("createdAt").and_then(Value::as_i64).unwrap_or(0),
                                "lastUsedAt": c.get("lastUsedAt").cloned().unwrap_or(Value::Null),
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default();
            crate::server::json_response(StatusCode::OK, json!({"passkeys": items}))
        }
        _ => crate::server::json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "Could not load passkeys"}),
        ),
    }
}

pub async fn delete_passkey(
    State(cfg): State<Arc<AppCfg>>,
    Path(cred_id): Path<String>,
    req: Request,
) -> Response {
    if !internal_secret_ready(&cfg) {
        return secret_unavailable_response();
    }
    if !(8..=256).contains(&cred_id.len())
        || !cred_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='))
    {
        return crate::server::json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "Invalid passkey id"}),
        );
    }
    let caller = match crate::server::require_caller(&cfg, req.headers()).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let Some(user_id) = resolve_caller_user_id(&cfg, &caller.key).await else {
        return crate::server::json_response(
            StatusCode::UNAUTHORIZED,
            json!({"error": "Could not resolve user for session"}),
        );
    };
    match crate::server::internal_session_call(
        &cfg,
        "/internal/passkeys/delete",
        json!({"userId": user_id, "credId": cred_id}),
    )
    .await
    {
        Some((status, val)) if status.is_success() => crate::server::json_response(
            StatusCode::OK,
            json!({"deleted": val.get("deleted").and_then(Value::as_bool).unwrap_or(true)}),
        ),
        _ => crate::server::json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "Could not delete passkey"}),
        ),
    }
}

pub(crate) fn enforce_discoverable_registration_options(options: &mut Value) {
    if let Some(pk) = options.get_mut("publicKey").and_then(Value::as_object_mut) {
        let sel = pk
            .entry("authenticatorSelection".to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(obj) = sel.as_object_mut() {
            obj.insert("requireResidentKey".to_string(), Value::Bool(true));
            obj.insert(
                "residentKey".to_string(),
                Value::String("required".to_string()),
            );
            obj.insert(
                "userVerification".to_string(),
                Value::String("required".to_string()),
            );
        }
    }
}

#[cfg(test)]
mod passkey_resident_option_tests {
    use super::*;

    #[test]
    fn registration_options_require_resident_and_uv() {
        let mut opts = json!({"publicKey": {"rpId": "localhost", "authenticatorSelection": {"requireResidentKey": false, "userVerification": "preferred"}}});
        enforce_discoverable_registration_options(&mut opts);
        let sel = &opts["publicKey"]["authenticatorSelection"];
        assert_eq!(sel["requireResidentKey"], json!(true));
        assert_eq!(sel["residentKey"], json!("required"));
        assert_eq!(sel["userVerification"], json!("required"));

        let mut bare = json!({"publicKey": {}});
        enforce_discoverable_registration_options(&mut bare);
        assert_eq!(
            bare["publicKey"]["authenticatorSelection"]["requireResidentKey"],
            json!(true)
        );
    }
}
