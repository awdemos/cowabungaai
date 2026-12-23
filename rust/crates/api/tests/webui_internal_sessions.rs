//! Integration tests for internal session persistence and OIDC session minting.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use cowabunga_api::pack3_runtime::Pack3Runtime;
use cowabunga_api::router::ChatGuardConfig;
use cowabunga_api::router::router_with_chat_config;
use cowabunga_api::state::AppState;
use cowabunga_db::storage::Storage;
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage};
use cowabunga_models::ModelRegistry;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const SECRET: &str = "test-internal-session-secret-0123456789abcdef";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn token_hash(label: &str) -> String {
    sha256_hex(label)
}

async fn build_app_with_storage(
    storage: Arc<dyn Storage>,
    secret: &str,
) -> (Router, Arc<dyn Storage>) {
    let rt = Pack3Runtime {
        internal_session_secret: secret.to_string(),
        ..Pack3Runtime::default()
    };
    let state =
        AppState::new(storage.clone(), Arc::new(ModelRegistry::new())).with_pack3(Arc::new(rt));
    let app = router_with_chat_config(Arc::new(state), ChatGuardConfig::default());
    (app, storage)
}

async fn build_memory_app(secret: &str) -> (Router, Arc<MemoryStorage>) {
    let mem = Arc::new(MemoryStorage::new());
    let dyn_storage: Arc<dyn Storage> = mem.clone();
    let (app, _) = build_app_with_storage(dyn_storage, secret).await;
    (app, mem)
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    secret_header: Option<&str>,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(s) = secret_header {
        builder = builder.header("x-cowabunga-internal-secret", s);
    }
    if let Some(key) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    let req = match body {
        Some(val) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(val.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn internal_post(app: &Router, uri: &str, body: Value) -> (StatusCode, Value) {
    call(app, "POST", uri, Some(SECRET), None, Some(body)).await
}

fn valid_put_body(token: &str) -> Value {
    json!({
        "tokenHash": token_hash(token),
        "userId": "user-session-owner",
        "apiKey": "cb-upstream-key-material",
        "apiKeyId": "key-session-1",
        "revokeOnLogout": false,
        "expiresAt": now_ms() + 60_000,
        "createdAt": now_ms(),
    })
}

#[tokio::test]
async fn internal_endpoints_disabled_and_unauthorized() {
    for disabled_secret in ["", "   "] {
        let (app, _mem) = build_memory_app(disabled_secret).await;
        for (uri, body) in [
            ("/internal/sessions/put", valid_put_body("disabled")),
            (
                "/internal/sessions/lookup",
                json!({"tokenHash": token_hash("disabled")}),
            ),
            (
                "/internal/sessions/delete",
                json!({"tokenHash": token_hash("disabled")}),
            ),
            (
                "/internal/oidc/session",
                json!({"userId": "user-oidc-disabled"}),
            ),
        ] {
            let (st, _) = internal_post(&app, uri, body.clone()).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "disabled {uri}");
            let (st, _) = call(&app, "POST", uri, None, None, Some(body.clone())).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "disabled no-header {uri}");
            let (st, _) = call(&app, "POST", uri, Some(SECRET), None, Some(body)).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "disabled with-secret {uri}");
        }
    }

    let (app, _mem) = build_memory_app(SECRET).await;
    for uri in [
        "/internal/sessions/put",
        "/internal/sessions/lookup",
        "/internal/sessions/delete",
        "/internal/oidc/session",
    ] {
        let (st, body) = call(&app, "POST", uri, None, None, Some(json!({}))).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "missing secret {uri}");
        assert_eq!(body["error"]["type"], json!("authentication_error"));

        let (st, body) = call(
            &app,
            "POST",
            uri,
            Some("wrong-secret-value"),
            None,
            Some(json!({"tokenHash": "bad"})),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::UNAUTHORIZED,
            "wrong secret beats validation {uri}"
        );
        assert_eq!(
            body["error"]["message"],
            json!("Invalid internal session secret")
        );
    }
}

#[tokio::test]
async fn session_put_lookup_delete_roundtrip_and_expiry_and_validation() {
    let (app, _mem) = build_memory_app(SECRET).await;
    let token = token_hash("roundtrip-token");
    let body = valid_put_body("roundtrip-token");

    let (st, resp) = internal_post(&app, "/internal/sessions/put", body.clone()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(resp["ok"], json!(true));

    let (st, got) = internal_post(
        &app,
        "/internal/sessions/lookup",
        json!({"tokenHash": token}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got["userId"], json!("user-session-owner"));
    assert_eq!(got["apiKey"], json!("cb-upstream-key-material"));
    assert_eq!(got["apiKeyId"], json!("key-session-1"));
    assert_eq!(got["revokeOnLogout"], json!(false));
    assert_eq!(got["expiresAt"], body["expiresAt"]);

    let (st, del) = internal_post(
        &app,
        "/internal/sessions/delete",
        json!({"tokenHash": token}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["deleted"], json!(true));

    let (st, del_again) = internal_post(
        &app,
        "/internal/sessions/delete",
        json!({"tokenHash": token}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del_again["deleted"], json!(false));

    let (st, _) = internal_post(
        &app,
        "/internal/sessions/lookup",
        json!({"tokenHash": token}),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let mut expired_put = valid_put_body("already-expired");
    expired_put["expiresAt"] = json!(now_ms() - 5_000);
    let (st, _) = internal_post(&app, "/internal/sessions/put", expired_put).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let mut too_far_put = valid_put_body("too-far-expiry");
    too_far_put["expiresAt"] = json!(now_ms() + 31 * 86_400_000);
    let (st, _) = internal_post(&app, "/internal/sessions/put", too_far_put).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let mut short_lived = valid_put_body("short-lived-session");
    short_lived["expiresAt"] = json!(now_ms() + 200);
    let (st, _) = internal_post(&app, "/internal/sessions/put", short_lived).await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(350)).await;
    let (st, _) = internal_post(
        &app,
        "/internal/sessions/lookup",
        json!({"tokenHash": token_hash("short-lived-session")}),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    for bad_user in ["", "user with space", "bad/char", &"x".repeat(121)] {
        let mut b = valid_put_body("bad-user-check");
        b["userId"] = json!(bad_user);
        let (st, _) = internal_post(&app, "/internal/sessions/put", b).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "userId {bad_user:?}");
    }
    for bad_key_id in ["", "key with space", &"k".repeat(81)] {
        let mut b = valid_put_body("bad-key-id-check");
        b["apiKeyId"] = json!(bad_key_id);
        let (st, _) = internal_post(&app, "/internal/sessions/put", b).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "apiKeyId {bad_key_id:?}");
    }
    for bad_key in [json!(""), json!("bad\nkey"), json!("k".repeat(513))] {
        let mut b = valid_put_body("bad-key-check");
        b["apiKey"] = bad_key;
        let (st, _) = internal_post(&app, "/internal/sessions/put", b).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
    for bad_hash in [json!("abc"), json!("z".repeat(64)), json!("")] {
        let (st, _) = internal_post(
            &app,
            "/internal/sessions/lookup",
            json!({"tokenHash": bad_hash}),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn delete_revoke_on_logout_controls_upstream_bearer_access() {
    let (app, storage) = build_memory_app(SECRET).await;

    let revoke_raw = "cb-revoke-on-logout-user-key-1";
    storage
        .insert_api_key(
            "user-session-owner",
            "key-revoke-1",
            &sha256_hex(revoke_raw),
            "user-own-key",
        )
        .await
        .unwrap();

    assert_eq!(
        call(
            &app,
            "GET",
            "/openai/v1/models",
            None,
            Some(revoke_raw),
            None
        )
        .await
        .0,
        StatusCode::OK
    );

    let mut put_revoke = valid_put_body("revoke-session-token");
    put_revoke["apiKey"] = json!(revoke_raw);
    put_revoke["apiKeyId"] = json!("key-revoke-1");
    put_revoke["revokeOnLogout"] = json!(true);
    assert_eq!(
        internal_post(&app, "/internal/sessions/put", put_revoke)
            .await
            .0,
        StatusCode::OK
    );

    let (st, del) = internal_post(
        &app,
        "/internal/sessions/delete",
        json!({"tokenHash": token_hash("revoke-session-token")}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["deleted"], json!(true));
    assert_eq!(
        call(
            &app,
            "GET",
            "/openai/v1/models",
            None,
            Some(revoke_raw),
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED,
        "revokeOnLogout true must revoke upstream API key"
    );

    let keep_raw = "cb-keep-on-logout-user-key-2";
    storage
        .insert_api_key(
            "user-session-owner",
            "key-keep-2",
            &sha256_hex(keep_raw),
            "user-keep-key",
        )
        .await
        .unwrap();
    let mut put_keep = valid_put_body("keep-session-token");
    put_keep["apiKey"] = json!(keep_raw);
    put_keep["apiKeyId"] = json!("key-keep-2");
    put_keep["revokeOnLogout"] = json!(false);
    assert_eq!(
        internal_post(&app, "/internal/sessions/put", put_keep)
            .await
            .0,
        StatusCode::OK
    );
    let (st, del) = internal_post(
        &app,
        "/internal/sessions/delete",
        json!({"tokenHash": token_hash("keep-session-token")}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["deleted"], json!(true));
    assert_eq!(
        call(&app, "GET", "/openai/v1/models", None, Some(keep_raw), None)
            .await
            .0,
        StatusCode::OK,
        "revokeOnLogout false must leave user API key active"
    );
}

#[tokio::test]
async fn oidc_session_mints_working_key_and_prunes_old_session_keys() {
    let (app, storage) = build_memory_app(SECRET).await;

    let (st, minted) = internal_post(
        &app,
        "/internal/oidc/session",
        json!({"userId": "oidc-admin-user", "email": "alice@example.com", "isAdmin": true}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let raw = minted["apiKey"].as_str().unwrap().to_string();
    assert!(raw.starts_with("cb-") && raw.len() == 67);
    let key_id = minted["apiKeyId"].as_str().unwrap().to_string();
    assert!(key_id.starts_with("key-") && key_id.len() == 28);
    assert_eq!(minted["userId"], json!("oidc-admin-user"));
    assert_eq!(minted["isAdmin"], json!(true));
    assert_eq!(
        call(&app, "GET", "/openai/v1/models", None, Some(&raw), None)
            .await
            .0,
        StatusCode::OK
    );
    assert!(storage.is_admin_user("oidc-admin-user").await.unwrap());

    let (st, non_admin) = internal_post(
        &app,
        "/internal/oidc/session",
        json!({"userId": "oidc-plain-user"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(non_admin["isAdmin"], json!(false));

    let mut raw_keys = Vec::new();
    for i in 0..12 {
        let (st, mint) = internal_post(
            &app,
            "/internal/oidc/session",
            json!({"userId": "oidc-prune-user"}),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "mint {i}");
        raw_keys.push(mint["apiKey"].as_str().unwrap().to_string());
    }
    let last_raw = raw_keys.last().unwrap().clone();

    let keys = storage.list_api_keys("oidc-prune-user").await.unwrap();
    let active_session_keys = keys
        .iter()
        .filter(|k| k.name == "webui-oidc-session" && k.is_active)
        .count();
    let total_active = keys.iter().filter(|k| k.is_active).count();
    assert!(
        active_session_keys <= 8,
        "active session keys {active_session_keys}"
    );
    assert!(active_session_keys <= 12);
    assert!(total_active < 50);

    let mut revoked_count = 0;
    for k in &raw_keys {
        if storage.get_api_key(k).await.is_err() {
            revoked_count += 1;
        }
    }
    assert_eq!(
        revoked_count, 4,
        "4 oldest session keys pruned after 12 mints"
    );
    assert_eq!(
        call(
            &app,
            "GET",
            "/openai/v1/models",
            None,
            Some(&last_raw),
            None
        )
        .await
        .0,
        StatusCode::OK
    );

    let (st, _) = internal_post(
        &app,
        "/internal/oidc/session",
        json!({"userId": "bad user id!"}),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn admin_gating_and_new_key_shares_caller_principal_and_admin_role() {
    let (app, storage) = build_memory_app(SECRET).await;

    let non_admin_key = "cb-non-admin-caller-key-12345";
    storage
        .insert_api_key(
            "non-admin-user-1",
            "key-na-1",
            &sha256_hex(non_admin_key),
            "na-key",
        )
        .await
        .unwrap();
    assert!(!storage.is_admin_user("non-admin-user-1").await.unwrap());

    let (st, body) = call(
        &app,
        "GET",
        "/api/v1/admin/overview",
        None,
        Some(non_admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], json!("admin_required"));

    let (st, body) = call(
        &app,
        "POST",
        "/api/v1/admin/quotas",
        None,
        Some(non_admin_key),
        Some(json!({"keyId": "key-na-1", "dailyRequests": 100})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], json!("admin_required"));

    storage
        .ensure_user("non-admin-user-1", None, true)
        .await
        .unwrap();

    let (st, _) = call(
        &app,
        "GET",
        "/api/v1/admin/overview",
        None,
        Some(non_admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, quota) = call(
        &app,
        "POST",
        "/api/v1/admin/quotas",
        None,
        Some(non_admin_key),
        Some(json!({"keyId": "key-na-1", "dailyRequests": 100})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(quota["ok"], json!(true));

    let (st, created) = call(
        &app,
        "POST",
        "/openai/v1/keys",
        None,
        Some(non_admin_key),
        Some(json!({"name": "admin-secondary-key"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let new_raw = created["key"].as_str().unwrap().to_string();
    let new_id = created["id"].as_str().unwrap().to_string();

    let rec = storage.get_api_key(&new_raw).await.unwrap();
    assert_eq!(rec.user_id, "non-admin-user-1");
    assert_eq!(rec.id, new_id);

    let (st, _) = call(
        &app,
        "GET",
        "/api/v1/admin/overview",
        None,
        Some(&new_raw),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Oidc minted admin session keys work on admin endpoints immediately.
    let (st, oidc_mint) = internal_post(
        &app,
        "/internal/oidc/session",
        json!({"userId": "oidc-admin-2", "isAdmin": true}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let oidc_key = oidc_mint["apiKey"].as_str().unwrap();
    assert_eq!(
        call(
            &app,
            "GET",
            "/api/v1/admin/overview",
            None,
            Some(oidc_key),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn libsql_storage_end_to_end_sessions_and_oidc_mint() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir()
        .join(format!("cb-api-internal-sess-{nanos}.db"))
        .to_string_lossy()
        .to_string();
    let storage = Arc::new(
        LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap(),
    );
    let dyn_storage: Arc<dyn Storage> = storage.clone();
    let (app, _) = build_app_with_storage(dyn_storage, SECRET).await;

    let mut body = valid_put_body("libsql-session-token");
    body["userId"] = json!("libsql-user-1");
    let (st, _) = internal_post(&app, "/internal/sessions/put", body).await;
    assert_eq!(st, StatusCode::OK);

    let (st, got) = internal_post(
        &app,
        "/internal/sessions/lookup",
        json!({"tokenHash": token_hash("libsql-session-token")}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got["userId"], json!("libsql-user-1"));

    let (st, del) = internal_post(
        &app,
        "/internal/sessions/delete",
        json!({"tokenHash": token_hash("libsql-session-token")}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["deleted"], json!(true));

    let mut raw_keys = Vec::new();
    for i in 0..12 {
        let (st, mint) = internal_post(
            &app,
            "/internal/oidc/session",
            json!({"userId": "libsql-oidc-user", "isAdmin": i == 11}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(mint["isAdmin"], json!(i == 11));
        raw_keys.push(mint["apiKey"].as_str().unwrap().to_string());
    }
    let last_key = raw_keys.last().unwrap().clone();
    assert_eq!(
        call(
            &app,
            "GET",
            "/openai/v1/models",
            None,
            Some(&last_key),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut revoked_count = 0;
    for k in &raw_keys {
        if storage.get_api_key(k).await.is_err() {
            revoked_count += 1;
        }
    }
    assert_eq!(revoked_count, 4, "4 oldest session keys pruned on libsql");
    let keys = storage.list_api_keys("libsql-oidc-user").await.unwrap();
    let active_session_keys = keys
        .iter()
        .filter(|k| k.name == "webui-oidc-session" && k.is_active)
        .count();
    assert_eq!(active_session_keys, 8);

    drop(app);
    drop(storage);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}
