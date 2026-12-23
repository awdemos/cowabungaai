use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine as _;
use cowabunga_ui::server::{
    AppCfg, OidcConfig, SESSION_COOKIE, audience_contains, build_router, s256_challenge,
    sha256_hex, valid_oidc_issuer,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};
use tower::ServiceExt;

const TEST_SECRET: &str = "test-internal-secret";
const CLIENT_ID: &str = "test-client";
const DER_HEX: &str = "308187020100301306072a8648ce3d020106082a8648ce3d030107046d306b020101042004a09f81cfa7bc9fc2d77d0f8692b80f3ab148f0d32f7f3f7350c1008c5712f9a14403420004eb54fc3e1069f5019544bb717d52f3770e930b415f7c7d89a8ffd6ae532582dacb7767b3982fb8bdb9bcb7e460757652906d456859d9a569f4aa18db7f7b3c7e";
const JWK_X: &str = "61T8PhBp9QGVRLtxfVLzdw6TC0FffH2JqP_WrlMlgto";
const JWK_Y: &str = "y3dns5gvuL25vLfkYHV2UpBtRWhZ2aVp9KoY2397PH4";

fn hex_bytes(h: &str) -> Vec<u8> {
    let b = h.as_bytes();
    let val = |c: u8| -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => 0,
        }
    };
    (0..b.len() / 2)
        .map(|i| (val(b[2 * i]) << 4) | val(b[2 * i + 1]))
        .collect()
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn now_unix_ms() -> i64 {
    now_unix_secs() * 1000
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
struct MockApiHandles {
    base: String,
    active_keys: Arc<Mutex<HashSet<String>>>,
    sessions: Arc<Mutex<HashMap<String, Value>>>,
    seq: Arc<AtomicUsize>,
}

async fn mock_api_models(State(st): State<MockApiHandles>, headers: HeaderMap) -> Response {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if !bearer.is_empty() && lock(&st.active_keys).contains(bearer) {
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

fn check_secret(headers: &HeaderMap) -> bool {
    headers
        .get("x-cowabunga-internal-secret")
        .and_then(|v| v.to_str().ok())
        == Some(TEST_SECRET)
}

async fn mock_sessions_put(
    State(st): State<MockApiHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !check_secret(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(hash) = body.get("tokenHash").and_then(Value::as_str) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    lock(&st.sessions).insert(hash.to_string(), body);
    Json(json!({"ok": true})).into_response()
}

async fn mock_sessions_lookup(
    State(st): State<MockApiHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !check_secret(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(hash) = body.get("tokenHash").and_then(Value::as_str) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if let Some(row) = lock(&st.sessions).get(hash).cloned() {
        if row.get("expiresAt").and_then(Value::as_i64).unwrap_or(0) > now_unix_ms() {
            return Json(row).into_response();
        }
    }
    (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response()
}

async fn mock_sessions_delete(
    State(st): State<MockApiHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !check_secret(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(hash) = body.get("tokenHash").and_then(Value::as_str) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let removed = lock(&st.sessions).remove(hash);
    if let Some(row) = removed {
        if row.get("revokeOnLogout").and_then(Value::as_bool) == Some(true) {
            if let Some(key) = row.get("apiKey").and_then(Value::as_str) {
                lock(&st.active_keys).remove(key);
            }
        }
        return Json(json!({"deleted": true})).into_response();
    }
    Json(json!({"deleted": false})).into_response()
}

async fn mock_oidc_session(
    State(st): State<MockApiHandles>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !check_secret(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let n = st.seq.fetch_add(1, Ordering::SeqCst) + 1;
    let api_key = format!("cb-test-oidc-minted-{n:04}");
    let key_id = format!("key-{n:024x}");
    lock(&st.active_keys).insert(api_key.clone());
    let user_id = body
        .get("userId")
        .and_then(Value::as_str)
        .unwrap_or("user-oidc")
        .to_string();
    Json(json!({
        "apiKey": api_key,
        "apiKeyId": key_id,
        "userId": user_id,
        "isAdmin": body.get("isAdmin").and_then(Value::as_bool).unwrap_or(false)
    }))
    .into_response()
}

async fn start_mock_api() -> MockApiHandles {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut keys = HashSet::new();
    keys.insert("test-key".to_string());
    let handles = MockApiHandles {
        base: format!("http://{addr}"),
        active_keys: Arc::new(Mutex::new(keys)),
        sessions: Arc::new(Mutex::new(HashMap::new())),
        seq: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/openai/v1/models", get(mock_api_models))
        .route("/internal/sessions/put", post(mock_sessions_put))
        .route("/internal/sessions/lookup", post(mock_sessions_lookup))
        .route("/internal/sessions/delete", post(mock_sessions_delete))
        .route("/internal/oidc/session", post(mock_oidc_session))
        .with_state(handles.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    handles
}

#[derive(Clone)]
struct TokenConfig {
    nonce_override: Option<String>,
    iss_override: Option<String>,
    aud: Value,
    exp_offset: i64,
    alg: Algorithm,
    kid: String,
    code: String,
    tamper_signature: bool,
}

impl Default for TokenConfig {
    fn default() -> Self {
        Self {
            nonce_override: None,
            iss_override: None,
            aud: json!(CLIENT_ID),
            exp_offset: 300,
            alg: Algorithm::ES256,
            kid: "kid-1".to_string(),
            code: "good-code".to_string(),
            tamper_signature: false,
        }
    }
}

#[derive(Clone)]
struct MockIdpHandles {
    base: String,
    token_cfg: Arc<Mutex<TokenConfig>>,
    nonce: Arc<Mutex<String>>,
    expected_challenge: Arc<Mutex<String>>,
    expected_redirect_uri: Arc<Mutex<String>>,
    discovery_issuer_override: Arc<Mutex<Option<String>>>,
    discovery_bad_jwks: Arc<Mutex<bool>>,
}

async fn mock_discovery(State(st): State<MockIdpHandles>) -> Response {
    let iss = lock(&st.discovery_issuer_override)
        .clone()
        .unwrap_or_else(|| format!("{}/oidc", st.base));
    let jwks_uri = if *lock(&st.discovery_bad_jwks) {
        "http://169.254.169.254/jwks".to_string()
    } else {
        format!("{}/oidc/jwks", st.base)
    };
    Json(json!({
        "issuer": iss,
        "authorization_endpoint": format!("{}/oidc/authorize", st.base),
        "token_endpoint": format!("{}/oidc/token", st.base),
        "jwks_uri": jwks_uri
    }))
    .into_response()
}

async fn mock_jwks() -> Response {
    Json(json!({
        "keys": [{
            "kty": "EC",
            "crv": "P-256",
            "kid": "kid-1",
            "x": JWK_X,
            "y": JWK_Y
        }]
    }))
    .into_response()
}

async fn mock_token(State(st): State<MockIdpHandles>, body: axum::body::Bytes) -> Response {
    let pairs: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let cfg = lock(&st.token_cfg).clone();
    let verifier = pairs.get("code_verifier").map(String::as_str).unwrap_or("");
    let computed_challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(hex_bytes(&sha256_hex(verifier.as_bytes())));
    let checks_ok = verifier.len() >= 43
        && pairs.get("grant_type").map(String::as_str) == Some("authorization_code")
        && pairs.get("code").map(String::as_str) == Some(cfg.code.as_str())
        && pairs.get("client_id").map(String::as_str) == Some(CLIENT_ID)
        && pairs.get("redirect_uri") == Some(&*lock(&st.expected_redirect_uri))
        && computed_challenge == *lock(&st.expected_challenge);
    if !checks_ok {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant"})),
        )
            .into_response();
    }

    let nonce = cfg
        .nonce_override
        .clone()
        .unwrap_or_else(|| lock(&st.nonce).clone());
    let iss = cfg
        .iss_override
        .clone()
        .unwrap_or_else(|| format!("{}/oidc", st.base));
    let exp = now_unix_secs() + cfg.exp_offset;
    let claims = json!({
        "iss": iss,
        "sub": "oidc-sub-123",
        "aud": cfg.aud,
        "exp": exp,
        "nonce": nonce,
        "email": "alice@example.com",
        "email_verified": true
    });
    let header = Header {
        alg: cfg.alg,
        kid: Some(cfg.kid.clone()),
        ..Header::default()
    };
    let mut jwt = if cfg.alg == Algorithm::HS256 {
        encode(
            &header,
            &claims,
            &EncodingKey::from_secret(b"hs-only-secret"),
        )
        .unwrap()
    } else {
        encode(
            &header,
            &claims,
            &EncodingKey::from_ec_der(&hex_bytes(DER_HEX)),
        )
        .unwrap()
    };
    if cfg.tamper_signature {
        let dot = jwt.rfind('.').unwrap();
        let sig = &jwt[dot + 1..];
        let mid = dot + 1 + sig.len() / 2;
        let replacement = if &jwt[mid..mid + 1] == "A" { "B" } else { "A" };
        jwt = format!("{}{}{}", &jwt[..mid], replacement, &jwt[mid + 1..]);
    }
    Json(json!({
        "id_token": jwt,
        "token_type": "Bearer",
        "expires_in": 3600,
        "access_token": "unused"
    }))
    .into_response()
}

async fn start_mock_idp() -> MockIdpHandles {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handles = MockIdpHandles {
        base: format!("http://{addr}"),
        token_cfg: Arc::new(Mutex::new(TokenConfig::default())),
        nonce: Arc::new(Mutex::new(String::new())),
        expected_challenge: Arc::new(Mutex::new(String::new())),
        expected_redirect_uri: Arc::new(Mutex::new(String::new())),
        discovery_issuer_override: Arc::new(Mutex::new(None)),
        discovery_bad_jwks: Arc::new(Mutex::new(false)),
    };
    let app = Router::new()
        .route(
            "/oidc/.well-known/openid-configuration",
            get(mock_discovery),
        )
        .route("/oidc/jwks", get(mock_jwks))
        .route("/oidc/token", post(mock_token))
        .with_state(handles.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    handles
}

fn make_ui_cfg(api_base: &str, issuer: Option<String>) -> AppCfg {
    let mut cfg = AppCfg::new(api_base.to_string(), "test-model".to_string());
    cfg.internal_session_secret = Some(TEST_SECRET.to_string());
    cfg.oidc = issuer.map(|iss| OidcConfig {
        issuer: iss,
        client_id: CLIENT_ID.to_string(),
        client_secret: Some("test-client-secret".to_string()),
        redirect_url: None,
        provider_name: "TestIdP".to_string(),
        admin_emails: vec!["admin@example.com".to_string()],
        token_auth_method: "basic".to_string(),
    });
    cfg
}

fn req(method: &str, uri: &str) -> axum::http::request::Builder {
    axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1")
}

async fn body_text(resp: Response) -> String {
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn extract_session_cookie(resp: &Response) -> Option<String> {
    let raw = resp.headers().get(header::SET_COOKIE)?.to_str().ok()?;
    let pair = raw.split(';').next()?.trim();
    let val = pair.strip_prefix("cb_session=")?;
    if val.is_empty() {
        return None;
    }
    Some(val.to_string())
}

fn cookie_header(token: &str) -> String {
    format!("{SESSION_COOKIE}={token}")
}

async fn start_flow(
    router: &Router,
    idp: &MockIdpHandles,
    extra_https: bool,
) -> (String, HashMap<String, String>) {
    let mut b = req("GET", "/login/oidc/start");
    if extra_https {
        b = b.header("x-forwarded-proto", "HTTPS");
    }
    let resp = router
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(
        resp.status().is_redirection(),
        "start status {}",
        resp.status()
    );
    let loc = resp
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let url = url::Url::parse(&loc).unwrap();
    let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
    assert_eq!(
        params.get("response_type").map(String::as_str),
        Some("code")
    );
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(params.get("client_id").map(String::as_str), Some(CLIENT_ID));
    let verifier_like_state = &params["state"];
    assert_eq!(verifier_like_state.len(), 64);
    *lock(&idp.nonce) = params["nonce"].clone();
    *lock(&idp.expected_challenge) = params["code_challenge"].clone();
    *lock(&idp.expected_redirect_uri) = params["redirect_uri"].clone();
    (params["state"].clone(), params)
}

async fn callback(router: &Router, code: &str, state: &str) -> Response {
    let uri = format!(
        "/login/oidc/callback?code={}&state={}",
        url::form_urlencoded::byte_serialize(code.as_bytes()).collect::<String>(),
        url::form_urlencoded::byte_serialize(state.as_bytes()).collect::<String>()
    );
    router
        .clone()
        .oneshot(req("GET", &uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

fn location(resp: &Response) -> String {
    resp.headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

async fn full_login(router: &Router, idp: &MockIdpHandles) -> String {
    let (state, _params) = start_flow(router, idp, false).await;
    let resp = callback(router, "good-code", &state).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/");
    extract_session_cookie(&resp).expect("session cookie set")
}

#[test]
fn fixture_jwk_decodes_to_decoding_key() {
    let jwk: jsonwebtoken::jwk::Jwk = serde_json::from_value(json!({
        "kty": "EC", "crv": "P-256", "kid": "kid-1", "x": JWK_X, "y": JWK_Y
    }))
    .unwrap();
    jsonwebtoken::DecodingKey::from_jwk(&jwk).expect("fixture JWK decodes");
}

#[tokio::test]
async fn oidc_disabled_by_default_login_form_intact_and_routes_404() {
    let api = start_mock_api().await;
    let mut cfg = AppCfg::new(api.base.clone(), "test-model".to_string());
    cfg.oidc = None;
    cfg.internal_session_secret = None;
    let router = build_router(Arc::new(cfg));

    let page = router
        .clone()
        .oneshot(req("GET", "/login").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html = body_text(page).await;
    assert!(html.contains("id=\"login-form\""));
    assert!(html.contains("id=\"api-key\""));
    assert!(html.contains("id=\"login-submit\""));
    assert!(html.contains("id=\"login-error\""));
    assert!(html.contains("© 2026 CowauingaAI"));
    assert!(!html.contains("/login/oidc/start"));
    assert!(!html.contains("oidc-error-message"));

    for path in ["/login/oidc/start", "/login/oidc/callback?code=x&state=y"] {
        let resp = router
            .clone()
            .oneshot(req("GET", path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn oidc_happy_flow_persists_across_fresh_router_and_logout_revokes_minted_key() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let issuer = format!("{}/oidc", idp.base);
    let cfg1 = make_ui_cfg(&api.base, Some(issuer.clone()));
    let router1 = build_router(Arc::new(cfg1));

    let page = router1
        .clone()
        .oneshot(req("GET", "/login").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html = body_text(page).await;
    assert!(html.contains("Sign in with TestIdP"));
    assert!(html.contains("href=\"/login/oidc/start\""));
    assert!(html.contains("id=\"login-form\""));
    assert!(html.contains("© 2026 CowauingaAI"));

    let token = full_login(&router1, &idp).await;
    let home = router1
        .clone()
        .oneshot(
            req("GET", "/")
                .header(header::COOKIE, cookie_header(&token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(home.status(), StatusCode::OK);
    let models = router1
        .clone()
        .oneshot(
            req("GET", "/ui-api/models")
                .header(header::COOKIE, cookie_header(&token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models.status(), StatusCode::OK);

    let minted_key = {
        let keys = lock(&api.active_keys);
        assert_eq!(keys.len(), 2);
        keys.iter()
            .find(|k| k.starts_with("cb-test-oidc-minted-"))
            .cloned()
            .unwrap()
    };

    // Fresh AppCfg with empty local session map simulates UI restart.
    let cfg2 = make_ui_cfg(&api.base, None);
    assert!(lock(&cfg2.sessions).is_empty());
    let router2 = build_router(Arc::new(cfg2));
    let home2 = router2
        .clone()
        .oneshot(
            req("GET", "/")
                .header(header::COOKIE, cookie_header(&token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(home2.status(), StatusCode::OK, "restored session serves /");
    let models2 = router2
        .clone()
        .oneshot(
            req("GET", "/ui-api/models")
                .header(header::COOKIE, cookie_header(&token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        models2.status(),
        StatusCode::OK,
        "restored api key calls models"
    );

    let logout = router2
        .clone()
        .oneshot(
            req("POST", "/logout")
                .header(header::COOKIE, cookie_header(&token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    assert!(lock(&api.sessions).is_empty());

    let cfg3 = make_ui_cfg(&api.base, None);
    let router3 = build_router(Arc::new(cfg3));
    let after_logout = router3
        .clone()
        .oneshot(
            req("GET", "/ui-api/models")
                .header(header::COOKIE, cookie_header(&token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after_logout.status(), StatusCode::UNAUTHORIZED);

    let direct = reqwest::Client::new()
        .get(format!("{}/openai/v1/models", api.base))
        .bearer_auth(&minted_key)
        .send()
        .await
        .unwrap();
    assert_eq!(
        direct.status(),
        StatusCode::UNAUTHORIZED,
        "revokeOnLogout OIDC key revoked upstream"
    );
}

#[tokio::test]
async fn api_key_login_persists_and_logout_does_not_revoke_user_key() {
    let api = start_mock_api().await;
    let cfg1 = make_ui_cfg(&api.base, None);
    let router1 = build_router(Arc::new(cfg1));

    let login = router1
        .clone()
        .oneshot(
            req("POST", "/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"api_key": "test-key"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    let token = extract_session_cookie(&login).unwrap();
    assert!(
        lock(&api.sessions)
            .values()
            .any(|r| r["revokeOnLogout"] == json!(false))
    );

    let cfg2 = make_ui_cfg(&api.base, None);
    let router2 = build_router(Arc::new(cfg2));
    let models2 = router2
        .clone()
        .oneshot(
            req("GET", "/ui-api/models")
                .header(header::COOKIE, cookie_header(&token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models2.status(), StatusCode::OK);

    let logout = router2
        .clone()
        .oneshot(
            req("POST", "/logout")
                .header(header::COOKIE, cookie_header(&token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    assert!(lock(&api.sessions).is_empty());

    let cfg3 = make_ui_cfg(&api.base, None);
    let router3 = build_router(Arc::new(cfg3));
    let after = router3
        .clone()
        .oneshot(
            req("GET", "/ui-api/models")
                .header(header::COOKIE, cookie_header(&token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);

    let direct = reqwest::Client::new()
        .get(format!("{}/openai/v1/models", api.base))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap();
    assert_eq!(direct.status(), StatusCode::OK, "test-key must stay active");
}

#[tokio::test]
async fn secure_cookie_suffix_added_only_for_forwarded_https() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let issuer = format!("{}/oidc", idp.base);

    let mut cfg_http = make_ui_cfg(&api.base, Some(issuer.clone()));
    cfg_http.oidc.as_mut().unwrap().token_auth_method = "post".to_string();
    let router_http = build_router(Arc::new(cfg_http));
    let token = full_login(&router_http, &idp).await;
    assert!(!token.is_empty());

    let cfg_https = make_ui_cfg(&api.base, Some(issuer));
    let router_https = build_router(Arc::new(cfg_https));
    let (state, _params) = start_flow(&router_https, &idp, true).await;
    let cb = router_https
        .clone()
        .oneshot(
            req(
                "GET",
                &format!("/login/oidc/callback?code=good-code&state={state}"),
            )
            .header("x-forwarded-proto", "https")
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    let sc = cb
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(sc.ends_with("; Secure"), "https cookie has Secure: {sc}");

    let login_https = router_https
        .clone()
        .oneshot(
            req("POST", "/login")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-forwarded-proto", "https")
                .body(Body::from(json!({"api_key": "test-key"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login_https.status(), StatusCode::OK);
    let sc2 = login_https
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        sc2.ends_with("; Secure"),
        "https login cookie Secure: {sc2}"
    );

    let login_plain = router_http
        .clone()
        .oneshot(
            req("POST", "/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"api_key": "test-key"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let sc3 = login_plain
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        !sc3.contains("Secure"),
        "plain http cookie no Secure: {sc3}"
    );
}

#[tokio::test]
async fn oidc_state_replay_rejected_without_cookie() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let issuer = format!("{}/oidc", idp.base);
    let router = build_router(Arc::new(make_ui_cfg(&api.base, Some(issuer))));
    let (state, _params) = start_flow(&router, &idp, false).await;
    let first = callback(&router, "good-code", &state).await;
    assert_eq!(first.status(), StatusCode::SEE_OTHER);
    assert!(extract_session_cookie(&first).is_some());

    let replay = callback(&router, "good-code", &state).await;
    assert!(replay.status().is_redirection());
    assert!(location(&replay).contains("oidc_error=expired"));
    assert!(replay.headers().get(header::SET_COOKIE).is_none());
}

async fn assert_callback_rejected(router: &Router, idp: &MockIdpHandles, expected_err: &str) {
    let (state, _params) = start_flow(router, idp, false).await;
    let resp = callback(router, "good-code", &state).await;
    assert!(resp.status().is_redirection(), "expected error redirect");
    let loc = location(&resp);
    assert!(
        loc.contains(&format!("oidc_error={expected_err}")),
        "expected oidc_error={expected_err}, got {loc}"
    );
    assert!(
        resp.headers().get(header::SET_COOKIE).is_none(),
        "no session cookie"
    );
}

#[tokio::test]
async fn oidc_wrong_nonce_rejected() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let router = build_router(Arc::new(make_ui_cfg(
        &api.base,
        Some(format!("{}/oidc", idp.base)),
    )));
    lock(&idp.token_cfg).nonce_override = Some("wrong-nonce-value".to_string());
    assert_callback_rejected(&router, &idp, "invalid").await;
}

#[tokio::test]
async fn oidc_tampered_signature_rejected() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let router = build_router(Arc::new(make_ui_cfg(
        &api.base,
        Some(format!("{}/oidc", idp.base)),
    )));
    lock(&idp.token_cfg).tamper_signature = true;
    assert_callback_rejected(&router, &idp, "invalid").await;
}

#[tokio::test]
async fn oidc_expired_token_rejected() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let router = build_router(Arc::new(make_ui_cfg(
        &api.base,
        Some(format!("{}/oidc", idp.base)),
    )));
    lock(&idp.token_cfg).exp_offset = -3600;
    assert_callback_rejected(&router, &idp, "invalid").await;
}

#[tokio::test]
async fn oidc_wrong_audience_rejected() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let router = build_router(Arc::new(make_ui_cfg(
        &api.base,
        Some(format!("{}/oidc", idp.base)),
    )));
    lock(&idp.token_cfg).aud = json!("other-client");
    assert_callback_rejected(&router, &idp, "invalid").await;
}

#[tokio::test]
async fn oidc_wrong_issuer_claim_rejected() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let router = build_router(Arc::new(make_ui_cfg(
        &api.base,
        Some(format!("{}/oidc", idp.base)),
    )));
    lock(&idp.token_cfg).iss_override = Some("https://evil-issuer.example.com/oidc".to_string());
    assert_callback_rejected(&router, &idp, "invalid").await;
}

#[tokio::test]
async fn oidc_hs256_algorithm_rejected() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let router = build_router(Arc::new(make_ui_cfg(
        &api.base,
        Some(format!("{}/oidc", idp.base)),
    )));
    lock(&idp.token_cfg).alg = Algorithm::HS256;
    assert_callback_rejected(&router, &idp, "invalid").await;
}

#[tokio::test]
async fn oidc_error_query_param_redirects_access_denied() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let router = build_router(Arc::new(make_ui_cfg(
        &api.base,
        Some(format!("{}/oidc", idp.base)),
    )));
    let resp = router
        .clone()
        .oneshot(
            req("GET", "/login/oidc/callback?error=access_denied")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(location(&resp).contains("oidc_error=access_denied"));
    assert!(resp.headers().get(header::SET_COOKIE).is_none());
}

#[tokio::test]
async fn discovery_issuer_mismatch_and_ssrf_endpoint_rejected() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let issuer = format!("{}/oidc", idp.base);

    let idp_mismatch = start_mock_idp().await;
    *lock(&idp_mismatch.discovery_issuer_override) =
        Some(format!("{}/different-issuer", idp_mismatch.base));
    let router_mm = build_router(Arc::new(make_ui_cfg(
        &api.base,
        Some(format!("{}/oidc", idp_mismatch.base)),
    )));
    let resp = router_mm
        .clone()
        .oneshot(req("GET", "/login/oidc/start").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(location(&resp).contains("oidc_error=unavailable"));

    *lock(&idp.discovery_bad_jwks) = true;
    let router_ssrf = build_router(Arc::new(make_ui_cfg(&api.base, Some(issuer))));
    let resp2 = router_ssrf
        .clone()
        .oneshot(req("GET", "/login/oidc/start").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(location(&resp2).contains("oidc_error=unavailable"));
}

#[tokio::test]
async fn oidc_array_audience_containing_client_accepted() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    lock(&idp.token_cfg).aud = json!(["other-client", CLIENT_ID]);
    let router = build_router(Arc::new(make_ui_cfg(
        &api.base,
        Some(format!("{}/oidc", idp.base)),
    )));
    let token = full_login(&router, &idp).await;
    let models = router
        .clone()
        .oneshot(
            req("GET", "/ui-api/models")
                .header(header::COOKIE, cookie_header(&token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models.status(), StatusCode::OK);
}

#[tokio::test]
async fn login_page_oidc_error_messages_fixed_and_xss_safe() {
    let api = start_mock_api().await;
    let idp = start_mock_idp().await;
    let router = build_router(Arc::new(make_ui_cfg(
        &api.base,
        Some(format!("{}/oidc", idp.base)),
    )));

    let denied = router
        .clone()
        .oneshot(
            req("GET", "/login?oidc_error=access_denied")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html = body_text(denied).await;
    assert!(html.contains("id=\"oidc-error-message\""));
    assert!(html.contains("Single sign-on was cancelled or denied."));
    assert!(html.contains("id=\"login-error\""));

    let xss = router
        .clone()
        .oneshot(
            req("GET", "/login?oidc_error=%3Cscript%3Ealert(1)%3C/script%3E")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html2 = body_text(xss).await;
    assert!(!html2.contains("<script>alert(1)</script>"));
    assert!(!html2.contains("oidc_error="));
    assert!(html2.contains("Single sign-on could not be verified."));
}

#[test]
fn valid_oidc_issuer_rules() {
    assert!(valid_oidc_issuer("https://issuer.example.com"));
    assert!(valid_oidc_issuer("https://issuer.example.com/realms/x"));
    assert!(valid_oidc_issuer("http://127.0.0.1:8080/oidc"));
    assert!(valid_oidc_issuer("http://localhost:9000/oidc"));
    assert!(valid_oidc_issuer("http://[::1]:8080/oidc"));
    assert!(!valid_oidc_issuer("http://evil.com"));
    assert!(!valid_oidc_issuer("http://192.168.1.10/oidc"));
    assert!(!valid_oidc_issuer("http://169.254.169.254/latest"));
    assert!(!valid_oidc_issuer("ftp://example.com/oidc"));
    assert!(!valid_oidc_issuer("https://user:pass@issuer.example.com"));
    assert!(!valid_oidc_issuer("https://user@issuer.example.com"));
    assert!(!valid_oidc_issuer("https://issuer.example.com?x=1"));
    assert!(!valid_oidc_issuer("not a url"));
    assert!(!valid_oidc_issuer(""));
}

#[test]
fn audience_contains_string_array_and_negative() {
    assert!(audience_contains(&json!("test-client"), "test-client"));
    assert!(!audience_contains(&json!("other"), "test-client"));
    assert!(audience_contains(
        &json!(["other", "test-client"]),
        "test-client"
    ));
    assert!(!audience_contains(
        &json!(["other", "third"]),
        "test-client"
    ));
    assert!(!audience_contains(&json!(123), "test-client"));
    assert!(!audience_contains(&Value::Null, "test-client"));
}

#[test]
fn pkce_s256_rfc7636_appendix_b_vector() {
    assert_eq!(
        s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn oidc_config_from_lookup_pure_parsing() {
    let mut vars = HashMap::new();
    vars.insert(
        "OIDC_ISSUER_URL".to_string(),
        "https://idp.example.com/".to_string(),
    );
    vars.insert("OIDC_CLIENT_ID".to_string(), "my-client".to_string());
    vars.insert("OIDC_PROVIDER_NAME".to_string(), "  My IdP  ".to_string());
    vars.insert(
        "OIDC_ADMIN_EMAILS".to_string(),
        " A@Example.com, b@EXAMPLE.COM ".to_string(),
    );
    vars.insert("OIDC_TOKEN_AUTH_METHOD".to_string(), "POST".to_string());

    assert!(OidcConfig::from_lookup(false, |k| vars.get(k).cloned()).is_none());
    let cfg = OidcConfig::from_lookup(true, |k| vars.get(k).cloned()).unwrap();
    assert_eq!(cfg.issuer, "https://idp.example.com");
    assert_eq!(cfg.client_id, "my-client");
    assert_eq!(cfg.provider_name, "My IdP");
    assert_eq!(cfg.admin_emails, vec!["a@example.com", "b@example.com"]);
    assert_eq!(cfg.token_auth_method, "post");

    let defaults = OidcConfig::from_lookup(true, |k| match k {
        "OIDC_ISSUER_URL" => Some("http://127.0.0.1:7777".to_string()),
        "OIDC_CLIENT_ID" => Some("c".to_string()),
        _ => None,
    })
    .unwrap();
    assert_eq!(defaults.provider_name, "Single Sign-On");
    assert_eq!(defaults.token_auth_method, "basic");
    assert!(defaults.admin_emails.is_empty());

    assert!(
        OidcConfig::from_lookup(true, |k| match k {
            "OIDC_ISSUER_URL" => Some("http://evil.com".to_string()),
            "OIDC_CLIENT_ID" => Some("c".to_string()),
            _ => None,
        })
        .is_none()
    );
}
