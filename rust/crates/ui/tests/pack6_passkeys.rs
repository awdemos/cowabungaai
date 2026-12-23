//! End-to-end Pack 6 passkey and workspace proxy tests using a software P-256 authenticator.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use cowabunga_ui::server::{AppCfg, SESSION_COOKIE, build_router};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;
use webauthn_rs::prelude::Passkey;

const INTERNAL_SECRET: &str = "test-internal-secret";
const USER1_KEY: &str = "test-user-key";
const USER1_ID: &str = "user-passkey-test";
const USER2_KEY: &str = "second-user-key";
const USER2_ID: &str = "user-other-1";
const SEED_1: u8 = 7;
const SEED_2: u8 = 11;

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Default)]
struct MockHandles {
    user_by_key: Arc<Mutex<HashMap<String, String>>>,
    active_keys: Arc<Mutex<HashSet<String>>>,
    sessions: Arc<Mutex<HashMap<String, Value>>>,
    creds: Arc<Mutex<HashMap<String, Value>>>,
    minted_keys: Arc<Mutex<Vec<String>>>,
    models_bearers: Arc<Mutex<Vec<String>>>,
    workspace_calls: Arc<Mutex<Vec<(String, String, String)>>>,
    seq: Arc<AtomicUsize>,
}

fn bearer_of(headers: &HeaderMap) -> String {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

fn secret_ok(headers: &HeaderMap) -> bool {
    headers
        .get("x-cowabunga-internal-secret")
        .and_then(|v| v.to_str().ok())
        == Some(INTERNAL_SECRET)
}

async fn mock_models(State(st): State<MockHandles>, headers: HeaderMap) -> Response {
    let bearer = bearer_of(&headers);
    lock(&st.models_bearers).push(bearer.clone());
    if lock(&st.active_keys).contains(&bearer) {
        Json(json!({
            "object": "list",
            "data": [{"id": "test-model", "object": "model", "created": 0, "owned_by": "test"}]
        }))
        .into_response()
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "invalid key"})),
        )
            .into_response()
    }
}

async fn mock_me(State(st): State<MockHandles>, headers: HeaderMap) -> Response {
    let bearer = bearer_of(&headers);
    if !lock(&st.active_keys).contains(&bearer) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "invalid key"})),
        )
            .into_response();
    }
    let uid = lock(&st.user_by_key)
        .get(&bearer)
        .cloned()
        .unwrap_or_else(|| USER1_ID.to_string());
    Json(json!({
        "userId": uid,
        "keyId": "key-mock",
        "keyName": "mock",
        "isAdmin": false,
        "scopes": [],
        "allowedModels": [],
        "allowedCidrs": [],
        "workspaceId": null
    }))
    .into_response()
}

async fn mock_pk_put(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !secret_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(cred_id) = body.get("credId").and_then(Value::as_str) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(user_id) = body.get("userId").and_then(Value::as_str) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let passkey_json = body
        .get("passkeyJson")
        .and_then(Value::as_str)
        .unwrap_or("");
    let label = body
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("Passkey");
    let mut creds = lock(&st.creds);
    if let Some(existing) = creds.get(cred_id) {
        if existing.get("userId").and_then(Value::as_str) != Some(user_id) {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": "credential already registered"})),
            )
                .into_response();
        }
        let mut row = existing.clone();
        row["label"] = json!(label);
        row["passkeyJson"] = json!(passkey_json);
        creds.insert(cred_id.to_string(), row);
        return Json(json!({"ok": true})).into_response();
    }
    let count_for_user = creds
        .values()
        .filter(|r| r.get("userId").and_then(Value::as_str) == Some(user_id))
        .count();
    if count_for_user >= 20 {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": "Maximum 20 passkeys per user"})),
        )
            .into_response();
    }
    creds.insert(
        cred_id.to_string(),
        json!({
            "credId": cred_id,
            "userId": user_id,
            "label": label,
            "passkeyJson": passkey_json,
            "createdAt": body.get("createdAt").and_then(Value::as_i64).unwrap_or_else(now_unix_ms),
            "lastUsedAt": null
        }),
    );
    Json(json!({"ok": true})).into_response()
}

async fn mock_pk_get(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !secret_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let cred_id = body.get("credId").and_then(Value::as_str).unwrap_or("");
    let row = lock(&st.creds).get(cred_id).cloned().unwrap_or(Value::Null);
    Json(json!({"credential": row})).into_response()
}

async fn mock_pk_list(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !secret_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let uid = body.get("userId").and_then(Value::as_str).unwrap_or("");
    let rows: Vec<Value> = lock(&st.creds)
        .values()
        .filter(|r| r.get("userId").and_then(Value::as_str) == Some(uid))
        .cloned()
        .collect();
    Json(json!({"credentials": rows})).into_response()
}

async fn mock_pk_touch(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !secret_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let cred_id = body.get("credId").and_then(Value::as_str).unwrap_or("");
    let pj = body
        .get("passkeyJson")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut creds = lock(&st.creds);
    match creds.get_mut(cred_id) {
        Some(row) => {
            row["passkeyJson"] = json!(pj);
            row["lastUsedAt"] = json!(now_unix_ms());
            Json(json!({"ok": true})).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn mock_pk_delete(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !secret_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let uid = body.get("userId").and_then(Value::as_str).unwrap_or("");
    let cred_id = body.get("credId").and_then(Value::as_str).unwrap_or("");
    let mut creds = lock(&st.creds);
    let matches_owner = creds
        .get(cred_id)
        .and_then(|r| r.get("userId"))
        .and_then(Value::as_str)
        == Some(uid);
    if matches_owner {
        creds.remove(cred_id);
        return Json(json!({"deleted": true})).into_response();
    }
    Json(json!({"deleted": false})).into_response()
}

async fn mock_oidc_session(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !secret_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let uid = body
        .get("userId")
        .and_then(Value::as_str)
        .unwrap_or(USER1_ID)
        .to_string();
    let n = st.seq.fetch_add(1, Ordering::SeqCst) + 1;
    let api_key = format!("cb-minted-{n:04}");
    let api_key_id = format!("key-minted-{n:04}");
    lock(&st.active_keys).insert(api_key.clone());
    lock(&st.user_by_key).insert(api_key.clone(), uid.clone());
    lock(&st.minted_keys).push(api_key.clone());
    Json(json!({
        "apiKey": api_key,
        "apiKeyId": api_key_id,
        "userId": uid,
        "isAdmin": false
    }))
    .into_response()
}

async fn mock_sessions_put(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !secret_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Some(th) = body.get("tokenHash").and_then(Value::as_str) {
        lock(&st.sessions).insert(th.to_string(), body);
    }
    Json(json!({"ok": true})).into_response()
}

async fn mock_sessions_lookup(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !secret_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let th = body.get("tokenHash").and_then(Value::as_str).unwrap_or("");
    let row = lock(&st.sessions).get(th).cloned();
    match row {
        Some(r)
            if r.get("expiresAt").and_then(Value::as_i64).unwrap_or(0) > now_unix_ms()
                && r.get("apiKey")
                    .and_then(Value::as_str)
                    .is_some_and(|k| lock(&st.active_keys).contains(k)) =>
        {
            Json(r).into_response()
        }
        _ => (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response(),
    }
}

async fn mock_sessions_delete(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !secret_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let th = body.get("tokenHash").and_then(Value::as_str).unwrap_or("");
    if let Some(row) = lock(&st.sessions).remove(th) {
        if row.get("revokeOnLogout").and_then(Value::as_bool) == Some(true) {
            if let Some(k) = row.get("apiKey").and_then(Value::as_str) {
                lock(&st.active_keys).remove(k);
                lock(&st.user_by_key).remove(k);
            }
        }
        return Json(json!({"deleted": true})).into_response();
    }
    Json(json!({"deleted": false})).into_response()
}

fn mock_bearer_authorized(st: &MockHandles, headers: &HeaderMap) -> bool {
    lock(&st.active_keys).contains(&bearer_of(headers))
}

async fn mock_ws_list(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    if !mock_bearer_authorized(&st, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let path = uri
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_default();
    lock(&st.workspace_calls).push(("GET".to_string(), path, String::new()));
    Json(json!({"workspaces": [{"id": "ws-1", "name": "Team One", "ownerUserId": USER1_ID, "createdAt": 1}]}))
        .into_response()
}

async fn mock_ws_create(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !mock_bearer_authorized(&st, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    lock(&st.workspace_calls).push((
        "POST".to_string(),
        "/api/v1/workspaces".to_string(),
        body.to_string(),
    ));
    (StatusCode::CREATED, Json(json!({"workspace": {"id": "ws-new", "name": body.get("name").cloned().unwrap_or(Value::Null), "ownerUserId": USER1_ID, "createdAt": 2}}))).into_response()
}

async fn mock_ws_get(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !mock_bearer_authorized(&st, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    lock(&st.workspace_calls).push((
        "GET".to_string(),
        format!("/api/v1/workspaces/{id}"),
        String::new(),
    ));
    Json(json!({"workspace": {"id": id, "name": "Team One", "ownerUserId": USER1_ID, "createdAt": 1}, "members": [], "keys": []})).into_response()
}

async fn mock_ws_delete(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !mock_bearer_authorized(&st, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    lock(&st.workspace_calls).push((
        "DELETE".to_string(),
        format!("/api/v1/workspaces/{id}"),
        String::new(),
    ));
    Json(json!({"deleted": true})).into_response()
}

async fn mock_ws_add_member(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if !mock_bearer_authorized(&st, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    lock(&st.workspace_calls).push((
        "POST".to_string(),
        format!("/api/v1/workspaces/{id}/members"),
        body.to_string(),
    ));
    Json(json!({"ok": true})).into_response()
}

async fn mock_ws_remove_member(
    State(st): State<MockHandles>,
    headers: HeaderMap,
    Path((id, uid)): Path<(String, String)>,
) -> Response {
    if !mock_bearer_authorized(&st, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    lock(&st.workspace_calls).push((
        "DELETE".to_string(),
        format!("/api/v1/workspaces/{id}/members/{uid}"),
        String::new(),
    ));
    Json(json!({"removed": true})).into_response()
}

struct MockServer {
    base: String,
    handles: MockHandles,
}

async fn start_mock_api() -> MockServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut initial_keys = HashSet::new();
    initial_keys.insert(USER1_KEY.to_string());
    initial_keys.insert(USER2_KEY.to_string());
    let mut user_by_key = HashMap::new();
    user_by_key.insert(USER1_KEY.to_string(), USER1_ID.to_string());
    user_by_key.insert(USER2_KEY.to_string(), USER2_ID.to_string());
    let handles = MockHandles {
        active_keys: Arc::new(Mutex::new(initial_keys)),
        user_by_key: Arc::new(Mutex::new(user_by_key)),
        ..MockHandles::default()
    };
    let app = Router::new()
        .route("/openai/v1/models", get(mock_models))
        .route("/api/v1/me", get(mock_me))
        .route("/internal/passkeys/put", post(mock_pk_put))
        .route("/internal/passkeys/get", post(mock_pk_get))
        .route("/internal/passkeys/list", post(mock_pk_list))
        .route("/internal/passkeys/touch", post(mock_pk_touch))
        .route("/internal/passkeys/delete", post(mock_pk_delete))
        .route("/internal/oidc/session", post(mock_oidc_session))
        .route("/internal/sessions/put", post(mock_sessions_put))
        .route("/internal/sessions/lookup", post(mock_sessions_lookup))
        .route("/internal/sessions/delete", post(mock_sessions_delete))
        .route("/api/v1/workspaces", get(mock_ws_list).post(mock_ws_create))
        .route(
            "/api/v1/workspaces/{id}",
            get(mock_ws_get).delete(mock_ws_delete),
        )
        .route("/api/v1/workspaces/{id}/members", post(mock_ws_add_member))
        .route(
            "/api/v1/workspaces/{id}/members/{user_id}",
            delete(mock_ws_remove_member),
        )
        .with_state(handles.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    MockServer {
        base: format!("http://{addr}"),
        handles,
    }
}

fn make_ui_cfg(api_base: &str) -> AppCfg {
    let mut cfg = AppCfg::new(api_base.to_string(), "test-model".to_string());
    cfg.internal_session_secret = Some(INTERNAL_SECRET.to_string());
    cfg.oidc = None;
    cfg
}

fn req_with_host(
    method: &str,
    uri: &str,
    host: &str,
    body: Option<Value>,
) -> axum::http::request::Builder {
    let mut b = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, host);
    if body.is_some() {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    b
}

async fn send(router: &Router, req: axum::http::Request<Body>) -> Response {
    router.clone().oneshot(req).await.unwrap()
}

async fn body_json(resp: Response) -> Value {
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn body_string(resp: Response) -> String {
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn extract_cookie_token(resp: &Response) -> Option<String> {
    for val in resp.headers().get_all(header::SET_COOKIE).iter() {
        let s = val.to_str().ok()?;
        for part in s.split(',') {
            let pair = part.trim().split(';').next().unwrap_or("");
            if let Some(tok) = pair.strip_prefix("cb_session=") {
                if !tok.is_empty() {
                    return Some(tok.to_string());
                }
            }
        }
    }
    None
}

async fn login_api_key(router: &Router, api_key: &str) -> String {
    let mut req = req_with_host(
        "POST",
        "/login",
        "localhost",
        Some(json!({"api_key": api_key})),
    )
    .body(Body::from(json!({"api_key": api_key}).to_string()))
    .unwrap();
    req.headers_mut()
        .insert("x-forwarded-for", "127.0.0.10".parse().unwrap());
    let resp = send(router, req).await;
    assert_eq!(resp.status(), StatusCode::OK, "login failed");
    extract_cookie_token(&resp).expect("session cookie set")
}

fn b64(b: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(b)
}

fn cbor_head(major: u8, value: u64, out: &mut Vec<u8>) {
    let m = major << 5;
    if value < 24 {
        out.push(m | value as u8);
    } else if value <= u8::MAX as u64 {
        out.push(m | 24);
        out.push(value as u8);
    } else if value <= u16::MAX as u64 {
        out.push(m | 25);
        out.extend_from_slice(&(value as u16).to_be_bytes());
    } else {
        out.push(m | 26);
        out.extend_from_slice(&(value as u32).to_be_bytes());
    }
}

fn cbor_int(v: i64, out: &mut Vec<u8>) {
    if v >= 0 {
        cbor_head(0, v as u64, out);
    } else {
        cbor_head(1, (-1 - v) as u64, out);
    }
}

fn cbor_bytes(b: &[u8], out: &mut Vec<u8>) {
    cbor_head(2, b.len() as u64, out);
    out.extend_from_slice(b);
}

fn cbor_text(s: &str, out: &mut Vec<u8>) {
    cbor_head(3, s.len() as u64, out);
    out.extend_from_slice(s.as_bytes());
}

fn cbor_map(n: u64, out: &mut Vec<u8>) {
    cbor_head(5, n, out);
}

struct AssertionSpec<'a> {
    challenge: &'a str,
    origin: &'a str,
    rp_id: &'a str,
    sign_count: u32,
    user_handle: Vec<u8>,
    flags: u8,
}

fn cose_ec2_key(sk: &SigningKey) -> Vec<u8> {
    let point = sk.verifying_key().to_encoded_point(false);
    let x = point.x().expect("x coordinate").as_slice();
    let y = point.y().expect("y coordinate").as_slice();
    let mut out = Vec::new();
    cbor_map(5, &mut out);
    cbor_int(1, &mut out);
    cbor_int(2, &mut out);
    cbor_int(3, &mut out);
    cbor_int(-7, &mut out);
    cbor_int(-1, &mut out);
    cbor_int(1, &mut out);
    cbor_int(-2, &mut out);
    cbor_bytes(x, &mut out);
    cbor_int(-3, &mut out);
    cbor_bytes(y, &mut out);
    out
}

fn build_registration_credential(
    sk: &SigningKey,
    cred_id: &[u8],
    challenge_b64: &str,
    origin: &str,
    rp_id: &str,
    override_origin: Option<&str>,
) -> Value {
    let client_data = json!({
        "type": "webauthn.create",
        "challenge": challenge_b64,
        "origin": override_origin.unwrap_or(origin),
        "crossOrigin": false
    })
    .to_string()
    .into_bytes();

    let rp_hash = Sha256::digest(rp_id.as_bytes());
    let cose = cose_ec2_key(sk);
    let mut auth_data = Vec::new();
    auth_data.extend_from_slice(&rp_hash);
    auth_data.push(0x45); // UP | UV | AT
    auth_data.extend_from_slice(&0u32.to_be_bytes());
    auth_data.extend_from_slice(&[0u8; 16]);
    auth_data.extend_from_slice(&(cred_id.len() as u16).to_be_bytes());
    auth_data.extend_from_slice(cred_id);
    auth_data.extend_from_slice(&cose);

    let mut att_obj = Vec::new();
    cbor_map(3, &mut att_obj);
    cbor_text("fmt", &mut att_obj);
    cbor_text("none", &mut att_obj);
    cbor_text("attStmt", &mut att_obj);
    cbor_map(0, &mut att_obj);
    cbor_text("authData", &mut att_obj);
    cbor_bytes(&auth_data, &mut att_obj);

    json!({
        "id": b64(cred_id),
        "rawId": b64(cred_id),
        "type": "public-key",
        "response": {
            "clientDataJSON": b64(&client_data),
            "attestationObject": b64(&att_obj),
            "transports": ["internal"]
        },
        "clientExtensionResults": {}
    })
}

fn build_assertion_credential(sk: &SigningKey, cred_id: &[u8], spec: &AssertionSpec<'_>) -> Value {
    let client_data = json!({
        "type": "webauthn.get",
        "challenge": spec.challenge,
        "origin": spec.origin,
        "crossOrigin": false
    })
    .to_string()
    .into_bytes();
    let client_hash = Sha256::digest(&client_data);

    let rp_hash = Sha256::digest(spec.rp_id.as_bytes());
    let mut auth_data = Vec::new();
    auth_data.extend_from_slice(&rp_hash);
    auth_data.push(spec.flags);
    auth_data.extend_from_slice(&spec.sign_count.to_be_bytes());

    let mut signed = auth_data.clone();
    signed.extend_from_slice(&client_hash);
    let sig: Signature = sk.sign(&signed);
    let sig_der = sig.to_der();

    json!({
        "id": b64(cred_id),
        "rawId": b64(cred_id),
        "type": "public-key",
        "response": {
            "authenticatorData": b64(&auth_data),
            "clientDataJSON": b64(&client_data),
            "signature": b64(sig_der.as_bytes()),
            "userHandle": b64(&spec.user_handle)
        },
        "clientExtensionResults": {}
    })
}

async fn start_auth(router: &Router, host: &str, xff: &str, https: bool) -> (StatusCode, Value) {
    let mut b = req_with_host("POST", "/login/passkey/auth/start", host, Some(json!({})))
        .body(Body::from("{}"))
        .unwrap();
    b.headers_mut()
        .insert("x-forwarded-for", xff.parse().unwrap());
    if https {
        b.headers_mut()
            .insert("x-forwarded-proto", "https".parse().unwrap());
    }
    let resp = send(router, b).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

async fn finish_auth(router: &Router, flow_id: &str, cred: Value) -> Response {
    let mut b = req_with_host(
        "POST",
        "/login/passkey/auth/finish",
        "localhost",
        Some(json!({"flowId": flow_id, "credential": cred})),
    )
    .body(Body::from(
        json!({"flowId": flow_id, "credential": cred}).to_string(),
    ))
    .unwrap();
    b.headers_mut()
        .insert("x-forwarded-for", "198.51.100.77".parse().unwrap());
    send(router, b).await
}

async fn register_passkey_e2e(
    router: &Router,
    cookie: &str,
    sk: &SigningKey,
    cred_id: &[u8],
    label: &str,
) -> Value {
    let cookie_hdr = format!("{SESSION_COOKIE}={cookie}");
    let mut start_req = req_with_host(
        "POST",
        "/login/passkey/register/start",
        "localhost",
        Some(json!({"label": label})),
    )
    .body(Body::from(json!({"label": label}).to_string()))
    .unwrap();
    start_req
        .headers_mut()
        .insert(header::COOKIE, cookie_hdr.parse().unwrap());
    let start_resp = send(router, start_req).await;
    let start_status = start_resp.status();
    let start_val = body_json(start_resp).await;
    assert_eq!(start_status, StatusCode::OK, "register start: {start_val}");

    let challenge = start_val["options"]["publicKey"]["challenge"]
        .as_str()
        .unwrap()
        .to_string();
    let cred = build_registration_credential(
        sk,
        cred_id,
        &challenge,
        "http://localhost",
        "localhost",
        None,
    );
    let body = json!({"flowId": start_val["flowId"], "credential": cred, "label": label});
    let mut fin_req = req_with_host(
        "POST",
        "/login/passkey/register/finish",
        "localhost",
        Some(body.clone()),
    )
    .body(Body::from(body.to_string()))
    .unwrap();
    fin_req
        .headers_mut()
        .insert(header::COOKIE, cookie_hdr.parse().unwrap());
    let fin_resp = send(router, fin_req).await;
    let fin_status = fin_resp.status();
    let fin_val = body_json(fin_resp).await;
    assert_eq!(fin_status, StatusCode::OK, "register finish: {fin_val}");
    assert_eq!(fin_val["ok"], json!(true));
    fin_val
}

fn user_handle_for(user_id: &str) -> Vec<u8> {
    Uuid::new_v5(&Uuid::NAMESPACE_URL, user_id.as_bytes())
        .as_bytes()
        .to_vec()
}

#[tokio::test]
async fn login_page_decoration_and_security_assets_served() {
    let mock = start_mock_api().await;
    let cfg = make_ui_cfg(&mock.base);
    let router = build_router(Arc::new(cfg));

    let resp = send(
        &router,
        req_with_host("GET", "/login", "localhost", None)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_string(resp).await;
    assert!(html.contains("id=\"passkey-login-btn\""), "{html}");
    assert!(html.contains("/security_ui.js"), "{html}");
    assert!(html.contains("id=\"login-form\""));
    assert!(html.contains("id=\"api-key\""));
    assert!(html.contains("id=\"login-submit\""));
    assert!(html.contains("id=\"login-error\""));
    assert!(html.contains("login-footer"));
    assert!(html.contains("2026"));

    let js_resp = send(
        &router,
        req_with_host("GET", "/security_ui.js", "localhost", None)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(js_resp.status(), StatusCode::OK);
    let js = body_string(js_resp).await;
    assert!(js.contains("SecurityUIPure"));
    assert!(!js.contains("\nexport "));

    let css_resp = send(
        &router,
        req_with_host("GET", "/pack4_security.css", "localhost", None)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(css_resp.status(), StatusCode::OK);
    assert!(body_string(css_resp).await.contains("key-policy-box"));
}

#[tokio::test]
async fn passkey_routes_fail_closed_without_internal_secret() {
    let mock = start_mock_api().await;
    let mut cfg = make_ui_cfg(&mock.base);
    cfg.internal_session_secret = None;
    let router = build_router(Arc::new(cfg));

    for path in [
        "/login/passkey/auth/start",
        "/login/passkey/auth/finish",
        "/login/passkey/register/start",
        "/login/passkey/register/finish",
    ] {
        let resp = send(
            &router,
            req_with_host("POST", path, "localhost", Some(json!({})))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
    }
    assert_eq!(lock(&mock.handles.creds).len(), 0);
}

#[tokio::test]
async fn software_authenticator_registration_discoverable_login_logout_and_listing() {
    let mock = start_mock_api().await;
    let router1 = build_router(Arc::new(make_ui_cfg(&mock.base)));
    let cookie1 = login_api_key(&router1, USER1_KEY).await;

    let sk = SigningKey::from_slice(&[SEED_1; 32]).unwrap();
    let cred_id: Vec<u8> = (0..32u8).collect();
    let cred_id_b64 = b64(&cred_id);
    register_passkey_e2e(&router1, &cookie1, &sk, &cred_id, "MacBook Touch ID").await;

    assert_eq!(lock(&mock.handles.creds).len(), 1);
    let stored_row = lock(&mock.handles.creds)
        .get(&cred_id_b64)
        .cloned()
        .unwrap();
    assert_eq!(stored_row["userId"], json!(USER1_ID));
    let pj = stored_row["passkeyJson"].as_str().unwrap();
    assert!(
        serde_json::from_str::<Passkey>(pj).is_ok(),
        "stored Passkey parses"
    );

    let cookie_hdr = format!("{SESSION_COOKIE}={cookie1}");
    let list_req = req_with_host("GET", "/ui-api/passkeys", "localhost", None)
        .header(header::COOKIE, &cookie_hdr)
        .body(Body::empty())
        .unwrap();
    let list_resp = send(&router1, list_req).await;
    assert_eq!(list_resp.status(), StatusCode::OK);
    let raw_list = body_string(list_resp).await;
    assert!(!raw_list.contains("passkeyJson"), "{raw_list}");
    assert!(
        !raw_list.contains(pj),
        "public listing must not leak credential material"
    );
    let list_val: Value = serde_json::from_str(&raw_list).unwrap();
    assert_eq!(list_val["passkeys"].as_array().unwrap().len(), 1);
    assert_eq!(list_val["passkeys"][0]["label"], json!("MacBook Touch ID"));
    assert_eq!(list_val["passkeys"][0]["credId"], json!(cred_id_b64));

    // Fresh AppCfg / router simulates a separate UI instance without local session cache.
    let router2 = build_router(Arc::new(make_ui_cfg(&mock.base)));
    let (st, start_val) = start_auth(&router2, "localhost", "203.0.113.10", false).await;
    assert_eq!(st, StatusCode::OK, "{start_val}");
    assert_eq!(
        start_val["options"]["publicKey"]["userVerification"],
        json!("required")
    );
    assert!(
        start_val["options"].get("allowCredentials").is_none()
            || start_val["options"]["publicKey"]["allowCredentials"].is_null()
    );
    let challenge = start_val["options"]["publicKey"]["challenge"]
        .as_str()
        .unwrap()
        .to_string();
    let assertion = build_assertion_credential(
        &sk,
        &cred_id,
        &AssertionSpec {
            challenge: &challenge,
            origin: "http://localhost",
            rp_id: "localhost",
            sign_count: 5,
            user_handle: user_handle_for(USER1_ID),
            flags: 0x05,
        },
    );
    let fin_resp = finish_auth(&router2, start_val["flowId"].as_str().unwrap(), assertion).await;
    assert_eq!(fin_resp.status(), StatusCode::OK);
    let set_cookie = fin_resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(set_cookie.contains("cb_session="));
    assert!(set_cookie.contains("HttpOnly"));
    let session_cookie_token = extract_cookie_token(&fin_resp).unwrap();
    let minted_key = lock(&mock.handles.minted_keys).last().cloned().unwrap();
    assert_ne!(minted_key, USER1_KEY);

    // Counter and lastUsedAt persisted via touch.
    let row_after = lock(&mock.handles.creds)
        .get(&cred_id_b64)
        .cloned()
        .unwrap();
    assert_eq!(
        row_after["passkeyJson"].as_str().unwrap(),
        serde_json::to_string(
            &serde_json::from_str::<Passkey>(row_after["passkeyJson"].as_str().unwrap()).unwrap()
        )
        .unwrap()
    );
    let counter_after: Value =
        serde_json::from_str(row_after["passkeyJson"].as_str().unwrap()).unwrap();
    assert_eq!(
        counter_after
            .pointer("/cred/counter")
            .and_then(Value::as_u64),
        Some(5)
    );
    assert!(row_after["lastUsedAt"].as_i64().is_some());

    let new_cookie_hdr = format!("{SESSION_COOKIE}={session_cookie_token}");
    let idx_resp = send(
        &router2,
        req_with_host("GET", "/", "localhost", None)
            .header(header::COOKIE, &new_cookie_hdr)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(idx_resp.status(), StatusCode::OK);

    lock(&mock.handles.models_bearers).clear();
    let models_resp = send(
        &router2,
        req_with_host("GET", "/ui-api/models", "localhost", None)
            .header(header::COOKIE, &new_cookie_hdr)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(models_resp.status(), StatusCode::OK);
    assert_eq!(
        lock(&mock.handles.models_bearers).last().cloned().unwrap(),
        minted_key,
        "models proxy must use passkey-minted session API key"
    );

    // Logout revokes minted session key on upstream.
    let logout_resp = send(
        &router2,
        req_with_host("POST", "/logout", "localhost", None)
            .header(header::COOKIE, &new_cookie_hdr)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(logout_resp.status(), StatusCode::OK);
    assert!(!lock(&mock.handles.active_keys).contains(&minted_key));

    let client = reqwest::Client::new();
    let upstream_check = client
        .get(format!("{}/openai/v1/models", mock.base))
        .bearer_auth(&minted_key)
        .send()
        .await
        .unwrap();
    assert_eq!(upstream_check.status(), StatusCode::UNAUTHORIZED);

    let idx_after = send(
        &router2,
        req_with_host("GET", "/", "localhost", None)
            .header(header::COOKIE, &new_cookie_hdr)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(idx_after.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn passkey_negative_security_cases_and_deletion() {
    let mock = start_mock_api().await;
    let router = build_router(Arc::new(make_ui_cfg(&mock.base)));
    let cookie1 = login_api_key(&router, USER1_KEY).await;
    let cookie2 = login_api_key(&router, USER2_KEY).await;

    let sk1 = SigningKey::from_slice(&[SEED_1; 32]).unwrap();
    let sk_wrong = SigningKey::from_slice(&[SEED_2; 32]).unwrap();
    let cred_id: Vec<u8> = (10..42u8).collect();
    register_passkey_e2e(&router, &cookie1, &sk1, &cred_id, "Primary passkey").await;

    // 1. Replay same flowId after a successful authentication.
    let (st, s1) = start_auth(&router, "localhost", "203.0.113.21", false).await;
    assert_eq!(st, StatusCode::OK);
    let ch1 = s1["options"]["publicKey"]["challenge"]
        .as_str()
        .unwrap()
        .to_string();
    let flow1 = s1["flowId"].as_str().unwrap().to_string();
    let a1 = build_assertion_credential(
        &sk1,
        &cred_id,
        &AssertionSpec {
            challenge: &ch1,
            origin: "http://localhost",
            rp_id: "localhost",
            sign_count: 10,
            user_handle: user_handle_for(USER1_ID),
            flags: 0x05,
        },
    );
    assert_eq!(
        finish_auth(&router, &flow1, a1.clone()).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        finish_auth(&router, &flow1, a1).await.status(),
        StatusCode::UNAUTHORIZED
    );

    // 2. Wrong origin in clientDataJSON.
    let (_, s_wrong_origin) = start_auth(&router, "localhost", "203.0.113.22", false).await;
    let ch_wo = s_wrong_origin["options"]["publicKey"]["challenge"]
        .as_str()
        .unwrap();
    let cred_wo = build_assertion_credential(
        &sk1,
        &cred_id,
        &AssertionSpec {
            challenge: ch_wo,
            origin: "https://evil.example.com",
            rp_id: "localhost",
            sign_count: 11,
            user_handle: user_handle_for(USER1_ID),
            flags: 0x05,
        },
    );
    let r_wo = finish_auth(&router, s_wrong_origin["flowId"].as_str().unwrap(), cred_wo).await;
    assert_eq!(r_wo.status(), StatusCode::UNAUTHORIZED);
    assert!(extract_cookie_token(&r_wo).is_none());

    // 3. Wrong rpIdHash.
    let (_, s_rph) = start_auth(&router, "localhost", "203.0.113.23", false).await;
    let ch_rph = s_rph["options"]["publicKey"]["challenge"].as_str().unwrap();
    let cred_rph = build_assertion_credential(
        &sk1,
        &cred_id,
        &AssertionSpec {
            challenge: ch_rph,
            origin: "http://localhost",
            rp_id: "evil.com",
            sign_count: 11,
            user_handle: user_handle_for(USER1_ID),
            flags: 0x05,
        },
    );
    assert_eq!(
        finish_auth(&router, s_rph["flowId"].as_str().unwrap(), cred_rph)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // 4. Tampered signature byte.
    let (_, s_tam) = start_auth(&router, "localhost", "203.0.113.24", false).await;
    let ch_tam = s_tam["options"]["publicKey"]["challenge"].as_str().unwrap();
    let mut cred_tam = build_assertion_credential(
        &sk1,
        &cred_id,
        &AssertionSpec {
            challenge: ch_tam,
            origin: "http://localhost",
            rp_id: "localhost",
            sign_count: 11,
            user_handle: user_handle_for(USER1_ID),
            flags: 0x05,
        },
    );
    let sig_b64 = cred_tam["response"]["signature"]
        .as_str()
        .unwrap()
        .to_string();
    let mut sig_bytes = URL_SAFE_NO_PAD.decode(sig_b64).unwrap();
    let last = sig_bytes.len() - 1;
    sig_bytes[last] ^= 0x01;
    cred_tam["response"]["signature"] = json!(b64(&sig_bytes));
    assert_eq!(
        finish_auth(&router, s_tam["flowId"].as_str().unwrap(), cred_tam)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // 5. Signature by wrong private key for this credential id.
    let (_, s_wk) = start_auth(&router, "localhost", "203.0.113.25", false).await;
    let ch_wk = s_wk["options"]["publicKey"]["challenge"].as_str().unwrap();
    let cred_wk = build_assertion_credential(
        &sk_wrong,
        &cred_id,
        &AssertionSpec {
            challenge: ch_wk,
            origin: "http://localhost",
            rp_id: "localhost",
            sign_count: 11,
            user_handle: user_handle_for(USER1_ID),
            flags: 0x05,
        },
    );
    assert_eq!(
        finish_auth(&router, s_wk["flowId"].as_str().unwrap(), cred_wk)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // 6. Cross-user userHandle (handle of user B with key of user A).
    let (_, s_xu) = start_auth(&router, "localhost", "203.0.113.26", false).await;
    let ch_xu = s_xu["options"]["publicKey"]["challenge"].as_str().unwrap();
    let cred_xu = build_assertion_credential(
        &sk1,
        &cred_id,
        &AssertionSpec {
            challenge: ch_xu,
            origin: "http://localhost",
            rp_id: "localhost",
            sign_count: 11,
            user_handle: user_handle_for(USER2_ID),
            flags: 0x05,
        },
    );
    assert_eq!(
        finish_auth(&router, s_xu["flowId"].as_str().unwrap(), cred_xu)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // 7. Clone counter: stored counter is 10; equal (10) and lower (7) rejected, higher (11) accepted.
    for bad_count in [10u32, 7u32] {
        let (_, s_cc) = start_auth(&router, "localhost", "203.0.113.27", false).await;
        let ch_cc = s_cc["options"]["publicKey"]["challenge"].as_str().unwrap();
        let cred_cc = build_assertion_credential(
            &sk1,
            &cred_id,
            &AssertionSpec {
                challenge: ch_cc,
                origin: "http://localhost",
                rp_id: "localhost",
                sign_count: bad_count,
                user_handle: user_handle_for(USER1_ID),
                flags: 0x05,
            },
        );
        assert_eq!(
            finish_auth(&router, s_cc["flowId"].as_str().unwrap(), cred_cc)
                .await
                .status(),
            StatusCode::UNAUTHORIZED,
            "counter {bad_count} should be rejected as clone"
        );
    }
    let (_, s_ok11) = start_auth(&router, "localhost", "203.0.113.28", false).await;
    let ch_11 = s_ok11["options"]["publicKey"]["challenge"]
        .as_str()
        .unwrap();
    let cred_11 = build_assertion_credential(
        &sk1,
        &cred_id,
        &AssertionSpec {
            challenge: ch_11,
            origin: "http://localhost",
            rp_id: "localhost",
            sign_count: 11,
            user_handle: user_handle_for(USER1_ID),
            flags: 0x05,
        },
    );
    assert_eq!(
        finish_auth(&router, s_ok11["flowId"].as_str().unwrap(), cred_11)
            .await
            .status(),
        StatusCode::OK
    );

    // 8. Cross-user register_finish: user B tries to complete user A's registration flow.
    let cookie1_hdr = format!("{SESSION_COOKIE}={cookie1}");
    let reg_start_body = json!({"label": "Cross-user attempt"}).to_string();
    let reg_start = send(
        &router,
        req_with_host(
            "POST",
            "/login/passkey/register/start",
            "localhost",
            Some(json!({"label": "Cross-user attempt"})),
        )
        .header(header::COOKIE, &cookie1_hdr)
        .body(Body::from(reg_start_body))
        .unwrap(),
    )
    .await;
    assert_eq!(reg_start.status(), StatusCode::OK);
    let rs_val = body_json(reg_start).await;
    let ch_xreg = rs_val["options"]["publicKey"]["challenge"]
        .as_str()
        .unwrap();
    let reg_cred = build_registration_credential(
        &sk_wrong,
        &[0x55u8; 32],
        ch_xreg,
        "http://localhost",
        "localhost",
        None,
    );
    let fin_body =
        json!({"flowId": rs_val["flowId"], "credential": reg_cred, "label": "Cross-user attempt"});
    let fin_xreg = send(
        &router,
        req_with_host(
            "POST",
            "/login/passkey/register/finish",
            "localhost",
            Some(fin_body.clone()),
        )
        .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie2}"))
        .body(Body::from(fin_body.to_string()))
        .unwrap(),
    )
    .await;
    assert!(
        fin_xreg.status() == StatusCode::UNAUTHORIZED || fin_xreg.status() == StatusCode::FORBIDDEN
    );
    assert!(!lock(&mock.handles.creds).contains_key(&b64(&[0x55u8; 32])));

    // 9. Tampered origin in registration rejected cryptographically.
    let reg_start_bad = send(
        &router,
        req_with_host(
            "POST",
            "/login/passkey/register/start",
            "localhost",
            Some(json!({})),
        )
        .header(header::COOKIE, &cookie1_hdr)
        .body(Body::from("{}"))
        .unwrap(),
    )
    .await;
    let rs_bad_val = body_json(reg_start_bad).await;
    let ch_bad = rs_bad_val["options"]["publicKey"]["challenge"]
        .as_str()
        .unwrap();
    let reg_cred_bad = build_registration_credential(
        &sk1,
        &[0x66u8; 32],
        ch_bad,
        "http://localhost",
        "localhost",
        Some("https://evil.example.com"),
    );
    let fin_bad_body = json!({"flowId": rs_bad_val["flowId"], "credential": reg_cred_bad});
    let fin_bad = send(
        &router,
        req_with_host(
            "POST",
            "/login/passkey/register/finish",
            "localhost",
            Some(fin_bad_body.clone()),
        )
        .header(header::COOKIE, &cookie1_hdr)
        .body(Body::from(fin_bad_body.to_string()))
        .unwrap(),
    )
    .await;
    assert_eq!(fin_bad.status(), StatusCode::UNAUTHORIZED);

    // 10. Unknown credential id on valid flow -> generic 401 without cookie.
    let (_, s_unk) = start_auth(&router, "localhost", "203.0.113.29", false).await;
    let ch_unk = s_unk["options"]["publicKey"]["challenge"].as_str().unwrap();
    let unknown_cred_id: Vec<u8> = (100..132u8).collect();
    let cred_unk = build_assertion_credential(
        &sk1,
        &unknown_cred_id,
        &AssertionSpec {
            challenge: ch_unk,
            origin: "http://localhost",
            rp_id: "localhost",
            sign_count: 1,
            user_handle: user_handle_for(USER1_ID),
            flags: 0x05,
        },
    );
    assert_eq!(
        finish_auth(&router, s_unk["flowId"].as_str().unwrap(), cred_unk)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // 11. Delete passkey via owner endpoint -> subsequent auth with deleted passkey fails 401.
    let cred_id_b64 = b64(&cred_id);
    let del_resp = send(
        &router,
        req_with_host(
            "DELETE",
            &format!("/ui-api/passkeys/{cred_id_b64}"),
            "localhost",
            None,
        )
        .header(header::COOKIE, &cookie1_hdr)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert_eq!(body_json(del_resp).await["deleted"], json!(true));

    let (_, s_del) = start_auth(&router, "localhost", "203.0.113.30", false).await;
    let ch_del = s_del["options"]["publicKey"]["challenge"].as_str().unwrap();
    let cred_del = build_assertion_credential(
        &sk1,
        &cred_id,
        &AssertionSpec {
            challenge: ch_del,
            origin: "http://localhost",
            rp_id: "localhost",
            sign_count: 12,
            user_handle: user_handle_for(USER1_ID),
            flags: 0x05,
        },
    );
    assert_eq!(
        finish_auth(&router, s_del["flowId"].as_str().unwrap(), cred_del)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Cross-user delete: another user cannot delete someone else's passkey (register a second one first).
    let cred2_id: Vec<u8> = (50..82u8).collect();
    register_passkey_e2e(&router, &cookie1, &sk1, &cred2_id, "Second passkey").await;
    let cookie2_hdr = format!("{SESSION_COOKIE}={cookie2}");
    let del_other = send(
        &router,
        req_with_host(
            "DELETE",
            &format!("/ui-api/passkeys/{}", b64(&cred2_id)),
            "localhost",
            None,
        )
        .header(header::COOKIE, &cookie2_hdr)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(del_other.status(), StatusCode::OK);
    assert_eq!(body_json(del_other).await["deleted"], json!(false));
    assert!(lock(&mock.handles.creds).contains_key(&b64(&cred2_id)));
}

#[tokio::test]
async fn passkey_non_secure_origin_and_https_forwarded_ip_rp() {
    let mock = start_mock_api().await;
    let mut cfg = make_ui_cfg(&mock.base);
    cfg.allowed_hosts.push("192.0.2.10".to_string());
    let router = build_router(Arc::new(cfg));

    let (st_http, body_http) = start_auth(&router, "192.0.2.10", "203.0.113.40", false).await;
    assert_eq!(st_http, StatusCode::BAD_REQUEST);
    assert_eq!(
        body_http["error"],
        json!("Passkeys require HTTPS or localhost")
    );

    let (st_https, body_https) = start_auth(&router, "192.0.2.10", "203.0.113.41", true).await;
    assert_eq!(st_https, StatusCode::OK, "{body_https}");
    assert_eq!(
        body_https["options"]["publicKey"]["rpId"],
        json!("192.0.2.10")
    );

    // Full HTTPS registration + login on localhost verifying Secure cookie flag.
    let mut login_req = req_with_host(
        "POST",
        "/login",
        "localhost",
        Some(json!({"api_key": USER1_KEY})),
    )
    .header("x-forwarded-proto", "https")
    .body(Body::from(json!({"api_key": USER1_KEY}).to_string()))
    .unwrap();
    login_req
        .headers_mut()
        .insert("x-forwarded-for", "198.51.100.200".parse().unwrap());
    let login_resp = send(&router, login_req).await;
    assert_eq!(login_resp.status(), StatusCode::OK);
    let https_cookie = extract_cookie_token(&login_resp).unwrap();

    let sk = SigningKey::from_slice(&[SEED_1; 32]).unwrap();
    let cred_id: Vec<u8> = (33..65u8).collect();
    let start_reg = send(
        &router,
        req_with_host(
            "POST",
            "/login/passkey/register/start",
            "localhost",
            Some(json!({})),
        )
        .header("x-forwarded-proto", "https")
        .header(header::COOKIE, format!("{SESSION_COOKIE}={https_cookie}"))
        .body(Body::from("{}"))
        .unwrap(),
    )
    .await;
    assert_eq!(start_reg.status(), StatusCode::OK);
    let rs_val = body_json(start_reg).await;
    let ch = rs_val["options"]["publicKey"]["challenge"]
        .as_str()
        .unwrap();
    let reg_cred =
        build_registration_credential(&sk, &cred_id, ch, "https://localhost", "localhost", None);
    let fin_body = json!({"flowId": rs_val["flowId"], "credential": reg_cred});
    let reg_fin = send(
        &router,
        req_with_host(
            "POST",
            "/login/passkey/register/finish",
            "localhost",
            Some(fin_body.clone()),
        )
        .header("x-forwarded-proto", "https")
        .header(header::COOKIE, format!("{SESSION_COOKIE}={https_cookie}"))
        .body(Body::from(fin_body.to_string()))
        .unwrap(),
    )
    .await;
    assert_eq!(reg_fin.status(), StatusCode::OK);

    let mut auth_start_req = req_with_host(
        "POST",
        "/login/passkey/auth/start",
        "localhost",
        Some(json!({})),
    )
    .header("x-forwarded-proto", "https")
    .header("x-forwarded-for", "203.0.113.42")
    .body(Body::from("{}"))
    .unwrap();
    auth_start_req.headers_mut().remove("origin");
    let auth_start_resp = send(&router, auth_start_req).await;
    assert_eq!(auth_start_resp.status(), StatusCode::OK);
    let auth_opts = body_json(auth_start_resp).await;
    let ch_a = auth_opts["options"]["publicKey"]["challenge"]
        .as_str()
        .unwrap();
    let assertion = build_assertion_credential(
        &sk,
        &cred_id,
        &AssertionSpec {
            challenge: ch_a,
            origin: "https://localhost",
            rp_id: "localhost",
            sign_count: 3,
            user_handle: user_handle_for(USER1_ID),
            flags: 0x05,
        },
    );
    let mut fin_req = req_with_host(
        "POST",
        "/login/passkey/auth/finish",
        "localhost",
        Some(json!({"flowId": auth_opts["flowId"], "credential": assertion})),
    )
    .header("x-forwarded-proto", "https")
    .header("x-forwarded-for", "203.0.113.43")
    .body(Body::from(
        json!({"flowId": auth_opts["flowId"], "credential": assertion}).to_string(),
    ))
    .unwrap();
    fin_req.headers_mut().remove("origin");
    let fin_resp = send(&router, fin_req).await;
    assert_eq!(fin_resp.status(), StatusCode::OK);
    let cookie_val = fin_resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(cookie_val.contains("Secure"), "{cookie_val}");
}

#[tokio::test]
async fn passkey_auth_rate_limit_triggers_429() {
    let mock = start_mock_api().await;
    let router = build_router(Arc::new(make_ui_cfg(&mock.base)));
    let xff = "198.19.77.99";
    let mut last_status = StatusCode::OK;
    for _ in 0..31 {
        let (st, _) = start_auth(&router, "localhost", xff, false).await;
        last_status = st;
    }
    assert_eq!(last_status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn workspace_ui_proxies_forward_auth_and_validate_ids() {
    let mock = start_mock_api().await;
    let router = build_router(Arc::new(make_ui_cfg(&mock.base)));

    let unauth = send(
        &router,
        req_with_host("GET", "/ui-api/workspaces", "localhost", None)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    assert!(lock(&mock.handles.workspace_calls).is_empty());

    let cookie = login_api_key(&router, USER1_KEY).await;
    let cookie_hdr = format!("{SESSION_COOKIE}={cookie}");

    let get_resp = send(
        &router,
        req_with_host("GET", "/ui-api/workspaces", "localhost", None)
            .header(header::COOKIE, &cookie_hdr)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(get_resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(get_resp).await["workspaces"][0]["id"],
        json!("ws-1")
    );

    let create_resp = send(
        &router,
        req_with_host(
            "POST",
            "/ui-api/workspaces",
            "localhost",
            Some(json!({"name": "New Team"})),
        )
        .header(header::COOKIE, &cookie_hdr)
        .body(Body::from(json!({"name": "New Team"}).to_string()))
        .unwrap(),
    )
    .await;
    assert_eq!(create_resp.status(), StatusCode::CREATED);

    for (method, path, body) in [
        ("GET", "/ui-api/workspaces/ws-1", None),
        ("DELETE", "/ui-api/workspaces/ws-1", None),
        (
            "POST",
            "/ui-api/workspaces/ws-1/members",
            Some(json!({"userId": "member-x", "role": "member"})),
        ),
        ("DELETE", "/ui-api/workspaces/ws-1/members/member-x", None),
    ] {
        let mut b = req_with_host(method, path, "localhost", body.clone());
        if body.is_some() {
            b = b.header(header::CONTENT_TYPE, "application/json");
        }
        let resp = send(
            &router,
            b.header(header::COOKIE, &cookie_hdr)
                .body(match body {
                    Some(v) => Body::from(v.to_string()),
                    None => Body::empty(),
                })
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "{method} {path}");
    }

    // Bearer header auth also works through proxy and forwards bearer to API.
    lock(&mock.handles.workspace_calls).clear();
    let bearer_resp = send(
        &router,
        req_with_host("GET", "/ui-api/workspaces", "localhost", None)
            .header(header::AUTHORIZATION, format!("Bearer {USER2_KEY}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(bearer_resp.status(), StatusCode::OK);

    // Invalid workspace id returns 400 without hitting upstream.
    let before_calls = lock(&mock.handles.workspace_calls).len();
    let bad_id = send(
        &router,
        req_with_host("GET", "/ui-api/workspaces/bad$id", "localhost", None)
            .header(header::COOKIE, &cookie_hdr)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(bad_id.status(), StatusCode::BAD_REQUEST);
    assert_eq!(lock(&mock.handles.workspace_calls).len(), before_calls);
}
