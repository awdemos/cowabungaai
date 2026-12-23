//! Integration tests for Pack 6 security: API key scopes, CIDR and model allowlists,
//! workspaces RBAC and shared principal, and internal passkey persistence endpoints.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cowabunga_api::auth::{ip_allowed, parse_cidr_or_ip, required_scope};
use cowabunga_api::pack3_runtime::Pack3Runtime;
use cowabunga_api::router::{ChatGuardConfig, router_with_chat_config};
use cowabunga_api::state::AppState;
use cowabunga_db::storage::{KeyPolicy, Storage};
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage};
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

fn registry() -> Arc<ModelRegistry> {
    let mut registry = ModelRegistry::new();
    for name in ["allowed-m", "other-m", "stub-model"] {
        registry.add(Model {
            name: name.to_string(),
            backend: "stub".to_string(),
        });
    }
    Arc::new(registry)
}

fn app_for_store(storage: Arc<dyn Storage>) -> Router {
    router_with_chat_config(
        Arc::new(AppState::new(storage, registry())),
        ChatGuardConfig::default(),
    )
}

fn hash_hex(raw: &str) -> String {
    hex::encode(Sha256::digest(raw.as_bytes()))
}

async fn seed_plain(store: &dyn Storage, raw: &str, user_id: &str, name: &str) -> String {
    let hash = hash_hex(raw);
    let id = format!("key-{}", &hash[..24]);
    store
        .insert_api_key(user_id, &id, &hash, name)
        .await
        .expect("seed key");
    id
}

async fn seed_policy(
    store: &dyn Storage,
    raw: &str,
    user_id: &str,
    name: &str,
    policy: &KeyPolicy,
) -> String {
    let hash = hash_hex(raw);
    let id = format!("key-{}", &hash[..24]);
    store
        .insert_api_key_with_policy(user_id, &id, &hash, name, policy)
        .await
        .expect("seed policy key");
    id
}

fn req(method: &str, uri: &str, bearer: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(k) = bearer {
        b = b.header(header::AUTHORIZATION, format!("Bearer {k}"));
    }
    match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

async fn body_bytes(resp: axum::response::Response) -> Vec<u8> {
    to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .expect("body bytes")
        .to_vec()
}

async fn body_text(resp: axum::response::Response) -> String {
    String::from_utf8(body_bytes(resp).await).expect("utf8")
}

async fn status_and_json(resp: axum::response::Response) -> (StatusCode, Value) {
    let status = resp.status();
    let bytes = body_bytes(resp).await;
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[test]
fn pure_cidr_and_scope_helpers() {
    assert_eq!(
        parse_cidr_or_ip("192.168.2.5").unwrap().to_string(),
        "192.168.2.5/32"
    );
    assert_eq!(parse_cidr_or_ip("::1").unwrap().to_string(), "::1/128");
    assert!(parse_cidr_or_ip("2001:db8::/32").is_some());
    assert!(parse_cidr_or_ip("999.1.1.1").is_none());

    assert!(ip_allowed("10.0.0.1", &[]));
    assert!(ip_allowed("10.2.3.4", &["10.0.0.0/8".to_string()]));
    assert!(!ip_allowed("11.2.3.4", &["10.0.0.0/8".to_string()]));
    assert!(ip_allowed("2001:db8::9", &["2001:db8::/32".to_string()]));
    assert!(!ip_allowed("2001:db9::9", &["2001:db8::/32".to_string()]));
    assert!(!ip_allowed(
        "10.1.1.1",
        &["not-a-cidr".to_string(), "also-bad".to_string()]
    ));

    assert_eq!(required_scope(&axum::http::Method::GET, "/api/v1/me"), None);
    assert_eq!(
        required_scope(&axum::http::Method::GET, "/api/v1/admin/overview"),
        Some("admin:read")
    );
}

#[tokio::test]
async fn unrestricted_key_defaults_and_key_management() {
    let store = MemoryStorage::new();
    seed_plain(&store, "raw-unrestricted", "user-u1", "boot").await;
    let app = app_for_store(Arc::new(store));

    let (st, _) = status_and_json(
        app.clone()
            .oneshot(req(
                "GET",
                "/openai/v1/models",
                Some("raw-unrestricted"),
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = status_and_json(
        app.clone()
            .oneshot(req(
                "GET",
                "/api/v1/admin/overview",
                Some("raw-unrestricted"),
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, created) = status_and_json(
        app.clone()
            .oneshot(req(
                "POST",
                "/openai/v1/keys",
                Some("raw-unrestricted"),
                Some(json!({"name": "default-child"})),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert_eq!(created["scopes"], json!([]));
    assert_eq!(created["allowedModels"], json!([]));
    assert_eq!(created["allowedCidrs"], json!([]));
    assert_eq!(created["workspaceId"], Value::Null);
    assert_eq!(created["userId"], json!("user-u1"));
    let child_key = created["key"].as_str().unwrap().to_string();
    assert!(child_key.starts_with("cb-"));

    let (st, me) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/api/v1/me", Some(&child_key), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(me["userId"], json!("user-u1"));
    assert_eq!(me["scopes"], json!([]));

    let (st, listed) = status_and_json(
        app.clone()
            .oneshot(req(
                "GET",
                "/openai/v1/keys",
                Some("raw-unrestricted"),
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(listed["data"].as_array().unwrap().len(), 2);

    let (st, bad_scopes) = status_and_json(
        app.clone()
            .oneshot(req(
                "POST",
                "/openai/v1/keys",
                Some("raw-unrestricted"),
                Some(json!({"name": "empty-scopes", "scopes": []})),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{bad_scopes}");
    let (st, _) = status_and_json(
        app.clone()
            .oneshot(req(
                "POST",
                "/openai/v1/keys",
                Some("raw-unrestricted"),
                Some(json!({"name": "bad-scope-name", "scopes": ["bogus"]})),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn scoped_key_enforcement_and_privilege_inheritance() {
    let store = Arc::new(MemoryStorage::new());
    let models_only = KeyPolicy {
        scopes: vec!["models:read".to_string()],
        ..KeyPolicy::default()
    };
    seed_policy(
        store.as_ref(),
        "raw-models-only",
        "user-s1",
        "models-only",
        &models_only,
    )
    .await;
    let chat_and_keys = KeyPolicy {
        scopes: vec!["chat:write".to_string(), "keys:manage".to_string()],
        ..KeyPolicy::default()
    };
    seed_policy(
        store.as_ref(),
        "raw-chat-keys",
        "user-s2",
        "chat-keys",
        &chat_and_keys,
    )
    .await;
    let chat_only = KeyPolicy {
        scopes: vec!["chat:write".to_string()],
        ..KeyPolicy::default()
    };
    seed_policy(
        store.as_ref(),
        "raw-chat-only",
        "user-s3",
        "chat-only",
        &chat_only,
    )
    .await;
    let app = app_for_store(store);

    let (st, _) = status_and_json(
        app.clone()
            .oneshot(req(
                "GET",
                "/openai/v1/models",
                Some("raw-models-only"),
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    for (method, uri, expected_code) in [
        (
            "POST",
            "/openai/v1/chat/completions",
            "scope_required:chat:write",
        ),
        (
            "POST",
            "/api/v1/tools/web_search",
            "scope_required:tools:execute",
        ),
        ("GET", "/openai/v1/keys", "scope_required:keys:manage"),
    ] {
        let body = if method == "POST" {
            Some(json!({"model": "stub-model", "messages": [{"role": "user", "content": "hi"}]}))
        } else {
            None
        };
        let resp = app
            .clone()
            .oneshot(req(method, uri, Some("raw-models-only"), body))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri}");
        let text = body_text(resp).await;
        assert!(
            text.contains(expected_code),
            "expected {expected_code} in {text}"
        );
    }

    let (st, _) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/api/v1/me", Some("raw-models-only"), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Chat-only key cannot read models but can pass chat scope check.
    let (st, body) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/openai/v1/models", Some("raw-chat-only"), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], json!("scope_required:models:read"));

    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            "/openai/v1/chat/completions",
            Some("raw-chat-only"),
            Some(json!({"model": "nonexistent-model", "messages": [{"role": "user", "content": "hi"}]})),
        ))
        .await
        .unwrap();
    assert_ne!(resp.status(), StatusCode::FORBIDDEN);

    // Privilege escalation attempts on a scoped keys:manage caller.
    for body in [
        json!({"name": "esc-empty", "scopes": []}),
        json!({"name": "esc-broad", "scopes": ["chat:write", "models:read"]}),
        json!({"name": "esc-swap", "scopes": ["keys:manage", "admin:read"]}),
    ] {
        let (st, _) = status_and_json(
            app.clone()
                .oneshot(req(
                    "POST",
                    "/openai/v1/keys",
                    Some("raw-chat-keys"),
                    Some(body),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert!(
            st == StatusCode::FORBIDDEN || st == StatusCode::BAD_REQUEST,
            "got {st}"
        );
    }

    // Omitted scopes inherit caller scopes.
    let (st, created) = status_and_json(
        app.clone()
            .oneshot(req(
                "POST",
                "/openai/v1/keys",
                Some("raw-chat-keys"),
                Some(json!({"name": "inherited-scopes"})),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    let mut inherited: Vec<String> = serde_json::from_value(created["scopes"].clone()).unwrap();
    inherited.sort();
    assert_eq!(inherited, vec!["chat:write", "keys:manage"]);
    let inherited_raw = created["key"].as_str().unwrap();

    let (st, models_resp) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/openai/v1/models", Some(inherited_raw), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(
        models_resp["error"]["code"],
        json!("scope_required:models:read")
    );
}

#[tokio::test]
async fn cidr_allowlist_enforced_and_live_update_and_xff_trust() {
    let store = Arc::new(MemoryStorage::new());
    let cidr_policy = KeyPolicy {
        allowed_cidrs: vec!["10.0.0.0/8".to_string()],
        ..KeyPolicy::default()
    };
    let key_id = seed_policy(
        store.as_ref(),
        "raw-cidr-10",
        "user-cidr",
        "cidr10",
        &cidr_policy,
    )
    .await;
    let v6_policy = KeyPolicy {
        allowed_cidrs: vec!["::1/128".to_string()],
        ..KeyPolicy::default()
    };
    seed_policy(
        store.as_ref(),
        "raw-cidr-v6",
        "user-cidr",
        "cidrv6",
        &v6_policy,
    )
    .await;
    let app = app_for_store(store.clone());

    let (st, body) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/api/v1/me", Some("raw-cidr-10"), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], json!("ip_not_allowed"));

    let (st, _) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/api/v1/me", Some("raw-cidr-v6"), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    store
        .update_api_key_policy(
            "user-cidr",
            &key_id,
            &KeyPolicy {
                allowed_cidrs: vec!["127.0.0.0/8".to_string()],
                ..KeyPolicy::default()
            },
        )
        .await
        .unwrap();
    let (st, _) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/api/v1/me", Some("raw-cidr-10"), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Non-loopback peer cannot spoof X-Forwarded-For to bypass CIDR allowlist.
    let mut r = req("GET", "/api/v1/me", Some("raw-cidr-v6"), None);
    r.headers_mut()
        .insert("x-forwarded-for", "127.0.0.1".parse().unwrap());
    r.extensions_mut()
        .insert(axum::extract::ConnectInfo(SocketAddr::from((
            [192, 168, 1, 50],
            9000,
        ))));
    let st = app.clone().oneshot(r).await.unwrap().status();
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Loopback proxy peer may supply X-Forwarded-For; update to 10/8 and verify match.
    store
        .update_api_key_policy("user-cidr", &key_id, &cidr_policy)
        .await
        .unwrap();
    let mut r = req("GET", "/api/v1/me", Some("raw-cidr-10"), None);
    r.headers_mut()
        .insert("x-forwarded-for", "10.55.66.77, 127.0.0.1".parse().unwrap());
    r.extensions_mut()
        .insert(axum::extract::ConnectInfo(SocketAddr::from((
            [127, 0, 0, 1],
            9000,
        ))));
    assert_eq!(
        app.clone().oneshot(r).await.unwrap().status(),
        StatusCode::OK
    );

    // Create-key CIDR canonicalization and inheritance.
    let mut create_child_req = req(
        "POST",
        "/openai/v1/keys",
        Some("raw-cidr-10"),
        Some(json!({"name": "cidr-child", "allowedCidrs": ["192.0.2.55"]})),
    );
    create_child_req
        .headers_mut()
        .insert("x-forwarded-for", "10.55.66.77".parse().unwrap());
    let (st, created) = status_and_json(app.clone().oneshot(create_child_req).await.unwrap()).await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    // Caller CIDR (10.0.0.0/8) always wins over requested CIDRs to prevent network broadening.
    assert_eq!(created["allowedCidrs"], json!(["10.0.0.0/8"]));

    let unrestricted_store = MemoryStorage::new();
    seed_plain(&unrestricted_store, "raw-cidr-mint", "user-mint", "m").await;
    let app2 = app_for_store(Arc::new(unrestricted_store));
    let (st, body) = status_and_json(
        app2.clone()
            .oneshot(req(
                "POST",
                "/openai/v1/keys",
                Some("raw-cidr-mint"),
                Some(json!({"name": "bare-ip", "allowedCidrs": ["192.0.2.5"]})),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(body["allowedCidrs"], json!(["192.0.2.5/32"]));

    let (st, _) = status_and_json(
        app2.oneshot(req(
            "POST",
            "/openai/v1/keys",
            Some("raw-cidr-mint"),
            Some(json!({"name": "bad-cidr", "allowedCidrs": ["not-a-cidr"]})),
        ))
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn model_allowlist_filters_models_list_get_and_chat() {
    let store = MemoryStorage::new();
    let policy = KeyPolicy {
        allowed_models: vec!["allowed-m".to_string()],
        ..KeyPolicy::default()
    };
    seed_policy(&store, "raw-ml", "user-ml", "ml", &policy).await;
    let app = app_for_store(Arc::new(store));

    let (st, list) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/openai/v1/models", Some("raw-ml"), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list["object"], json!("list"));
    let data = list["data"].as_array().unwrap();
    assert_eq!(data.len(), 1);
    assert_eq!(data[0]["id"], json!("allowed-m"));

    let st = app
        .clone()
        .oneshot(req(
            "GET",
            "/openai/v1/models/other-m",
            Some("raw-ml"),
            None,
        ))
        .await
        .unwrap()
        .status();
    assert_eq!(st, StatusCode::NOT_FOUND);
    let st = app
        .clone()
        .oneshot(req(
            "GET",
            "/openai/v1/models/allowed-m",
            Some("raw-ml"),
            None,
        ))
        .await
        .unwrap()
        .status();
    assert_eq!(st, StatusCode::OK);

    let (st, body) = status_and_json(
        app.clone()
            .oneshot(req(
                "POST",
                "/openai/v1/chat/completions",
                Some("raw-ml"),
                Some(json!({"model": "other-m", "messages": [{"role": "user", "content": "hi"}]})),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], json!("model_not_allowed"));
}

#[tokio::test]
async fn workspaces_e2e_rbac_shared_principal_and_isolation() {
    let store = Arc::new(MemoryStorage::new());
    seed_plain(store.as_ref(), "raw-owner", "owner-user", "owner").await;
    seed_plain(store.as_ref(), "raw-member", "member-user", "member").await;
    seed_plain(store.as_ref(), "raw-outsider", "outsider-user", "outsider").await;
    let app = app_for_store(store.clone());

    let (st, ws_body) = status_and_json(
        app.clone()
            .oneshot(req(
                "POST",
                "/api/v1/workspaces",
                Some("raw-owner"),
                Some(json!({"name": "Core Team", "id": "ws-core-1"})),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{ws_body}");
    assert_eq!(ws_body["workspace"]["id"], json!("ws-core-1"));
    assert_eq!(ws_body["workspace"]["ownerUserId"], json!("owner-user"));

    let (st, detail) = status_and_json(
        app.clone()
            .oneshot(req(
                "GET",
                "/api/v1/workspaces/ws-core-1",
                Some("raw-owner"),
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["members"][0]["userId"], json!("owner-user"));
    assert_eq!(detail["members"][0]["role"], json!("owner"));

    let st = app
        .clone()
        .oneshot(req(
            "GET",
            "/api/v1/workspaces/ws-core-1",
            Some("raw-outsider"),
            None,
        ))
        .await
        .unwrap()
        .status();
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Adding owner role explicitly rejected.
    let (st, _) = status_and_json(
        app.clone()
            .oneshot(req(
                "POST",
                "/api/v1/workspaces/ws-core-1/members",
                Some("raw-owner"),
                Some(json!({"userId": "member-user", "role": "owner"})),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let st = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/v1/workspaces/ws-core-1/members",
            Some("raw-owner"),
            Some(json!({"userId": "member-user", "role": "member"})),
        ))
        .await
        .unwrap()
        .status();
    assert_eq!(st, StatusCode::OK);

    // Non-privileged member cannot add another user.
    let (st, _) = status_and_json(
        app.clone()
            .oneshot(req(
                "POST",
                "/api/v1/workspaces/ws-core-1/members",
                Some("raw-member"),
                Some(json!({"userId": "outsider-user"})),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner cannot be removed.
    let st = app
        .clone()
        .oneshot(req(
            "DELETE",
            "/api/v1/workspaces/ws-core-1/members/owner-user",
            Some("raw-owner"),
            None,
        ))
        .await
        .unwrap()
        .status();
    assert!(st == StatusCode::BAD_REQUEST || st == StatusCode::NOT_FOUND);

    // Member sees workspace in list and detail.
    let (st, ws_list) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/api/v1/workspaces", Some("raw-member"), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        ws_list["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == "ws-core-1")
    );
    assert_eq!(
        app.clone()
            .oneshot(req(
                "GET",
                "/api/v1/workspaces/ws-core-1",
                Some("raw-member"),
                None
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Non-member cannot create workspace key.
    let st = app
        .clone()
        .oneshot(req(
            "POST",
            "/openai/v1/keys",
            Some("raw-outsider"),
            Some(json!({"name": "evil-ws-key", "workspaceId": "ws-core-1"})),
        ))
        .await
        .unwrap()
        .status();
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Member creates two workspace-bound keys on shared workspace principal.
    let mut ws_raws = Vec::new();
    for name in ["ws-key-a", "ws-key-b"] {
        let (st, body) = status_and_json(
            app.clone()
                .oneshot(req(
                    "POST",
                    "/openai/v1/keys",
                    Some("raw-member"),
                    Some(json!({"name": name, "workspaceId": "ws-core-1"})),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{body}");
        assert_eq!(body["userId"], json!("ws-core-1"));
        assert_eq!(body["workspaceId"], json!("ws-core-1"));
        ws_raws.push(body["key"].as_str().unwrap().to_string());
    }

    let st = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/v1/chats/sync",
            Some(&ws_raws[0]),
            Some(json!({
                "threads": [{
                    "id": "ws-shared-chat-1",
                    "updatedAt": 1_760_000_000_000i64,
                    "title": "Shared workspace chat",
                    "messages": []
                }]
            })),
        ))
        .await
        .unwrap()
        .status();
    assert_eq!(st, StatusCode::OK);

    let (st, ws_chats) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/api/v1/chats", Some(&ws_raws[1]), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        ws_chats["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "ws-shared-chat-1"),
        "workspace keys must share chats: {ws_chats}"
    );

    let (_, owner_chats) = status_and_json(
        app.clone()
            .oneshot(req("GET", "/api/v1/chats", Some("raw-owner"), None))
            .await
            .unwrap(),
    )
    .await;
    assert!(
        !owner_chats["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "ws-shared-chat-1"),
        "owner personal chats must not see workspace chats"
    );

    // Workspace key listing via workspaceId query param.
    let (st, ws_keys_list) = status_and_json(
        app.clone()
            .oneshot(req(
                "GET",
                "/openai/v1/keys?workspaceId=ws-core-1",
                Some("raw-member"),
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(ws_keys_list["data"].as_array().unwrap().len() >= 2);

    // Policy update on workspace key applies immediately on next request.
    let ws_key_a_id = ws_keys_list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["name"] == "ws-key-a")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, upd) = status_and_json(
        app.clone()
            .oneshot(req(
                "PUT",
                &format!("/openai/v1/keys/{ws_key_a_id}/policy"),
                Some("raw-owner"),
                Some(json!({"scopes": ["models:read"], "allowedModels": ["allowed-m"]})),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{upd}");
    let (st, _) = status_and_json(
        app.clone()
            .oneshot(req(
                "POST",
                "/openai/v1/chat/completions",
                Some(&ws_raws[0]),
                Some(
                    json!({"model": "allowed-m", "messages": [{"role": "user", "content": "hi"}]}),
                ),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Non-owner cannot delete workspace.
    assert_eq!(
        app.clone()
            .oneshot(req(
                "DELETE",
                "/api/v1/workspaces/ws-core-1",
                Some("raw-member"),
                None,
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Owner deletes workspace: binding cleared, workspace keys remain active.
    assert_eq!(
        app.clone()
            .oneshot(req(
                "DELETE",
                "/api/v1/workspaces/ws-core-1",
                Some("raw-owner"),
                None,
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let rec = store
        .get_api_key(&ws_raws[0])
        .await
        .expect("key still active");
    assert_eq!(rec.user_id, "ws-core-1");
    assert_eq!(rec.workspace_id, None);
}

#[tokio::test]
async fn internal_passkey_routes_secret_guard_and_crud() {
    let store = Arc::new(MemoryStorage::new());
    let rt = Pack3Runtime {
        internal_session_secret: String::new(),
        ..Default::default()
    };
    let state_no_secret =
        Arc::new(AppState::new(store.clone(), registry()).with_pack3(Arc::new(rt)));
    let app_no_secret = router_with_chat_config(state_no_secret, ChatGuardConfig::default());
    for path in [
        "/internal/passkeys/put",
        "/internal/passkeys/get",
        "/internal/passkeys/list",
        "/internal/passkeys/touch",
        "/internal/passkeys/delete",
    ] {
        let st = app_no_secret
            .clone()
            .oneshot(req("POST", path, None, Some(json!({}))))
            .await
            .unwrap()
            .status();
        assert_eq!(st, StatusCode::NOT_FOUND, "{path}");
    }

    let secret = "p5-internal-secret-test-abcdef";
    let rt2 = Pack3Runtime {
        internal_session_secret: secret.to_string(),
        ..Default::default()
    };
    let state_secret = Arc::new(AppState::new(store, registry()).with_pack3(Arc::new(rt2)));
    let app = router_with_chat_config(state_secret, ChatGuardConfig::default());

    let internal_req = |path: &str, secret_opt: Option<&str>, body: Value| -> Request<Body> {
        let mut r = req("POST", path, None, Some(body));
        if let Some(s) = secret_opt {
            r.headers_mut().insert(
                "x-cowabunga-internal-secret",
                axum::http::HeaderValue::from_str(s).unwrap(),
            );
        }
        r
    };

    assert_eq!(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/list",
                None,
                json!({"userId": "user-p1"})
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/list",
                Some("wrong-secret"),
                json!({"userId": "user-p1"})
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let pk_json =
        json!({"credential": {"counter": 0, "blob": "0123456789abcdef0123456789"}}).to_string();
    let cred_id = "cred-ABCDEFGHIJKLMNOP";
    let (st, put) = status_and_json(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/put",
                Some(secret),
                json!({
                    "credId": cred_id,
                    "userId": "user-p1",
                    "label": "Laptop",
                    "passkeyJson": pk_json,
                }),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{put}");

    // Cross-user duplicate cred_id -> 409.
    let (st, _) = status_and_json(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/put",
                Some(secret),
                json!({
                    "credId": cred_id,
                    "userId": "user-p2",
                    "label": "Stolen",
                    "passkeyJson": pk_json,
                }),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Non-object body -> 400.
    assert_eq!(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/get",
                Some(secret),
                json!([1, 2])
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );

    let (st, got) = status_and_json(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/get",
                Some(secret),
                json!({"credId": cred_id}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got["credential"]["userId"], json!("user-p1"));
    assert_eq!(got["credential"]["passkeyJson"], json!(pk_json));

    let (_, missing) = status_and_json(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/get",
                Some(secret),
                json!({"credId": "does-not-exist-cred"}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(missing["credential"], Value::Null);

    let (_, listed) = status_and_json(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/list",
                Some(secret),
                json!({"userId": "user-p1"}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(listed["credentials"].as_array().unwrap().len(), 1);

    let pk_json2 =
        json!({"credential": {"counter": 5, "blob": "98765432109876543210fedcba"}}).to_string();
    assert_eq!(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/touch",
                Some(secret),
                json!({"credId": cred_id, "passkeyJson": pk_json2}),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let (_, got2) = status_and_json(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/get",
                Some(secret),
                json!({"credId": cred_id}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(got2["credential"]["passkeyJson"], json!(pk_json2));
    assert!(got2["credential"]["lastUsedAt"].is_i64());

    assert_eq!(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/touch",
                Some(secret),
                json!({"credId": "unknown-cred-id-123", "passkeyJson": pk_json2}),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    let (_, del_wrong) = status_and_json(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/delete",
                Some(secret),
                json!({"userId": "user-p2", "credId": cred_id}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(del_wrong["deleted"], json!(false));

    let (_, del_ok) = status_and_json(
        app.clone()
            .oneshot(internal_req(
                "/internal/passkeys/delete",
                Some(secret),
                json!({"userId": "user-p1", "credId": cred_id}),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(del_ok["deleted"], json!(true));
}

#[tokio::test]
async fn libsql_policy_and_workspace_persist_across_reopen() {
    let dir = std::env::temp_dir().join(format!("p6-sec-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db").to_string_lossy().to_string();

    let s1 = LibsqlStorage::new(LibsqlConfig {
        url: db_path.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    s1.insert_api_key_with_policy(
        "persist-user",
        "key-persist-1",
        &hash_hex("raw-persist"),
        "persisted",
        &KeyPolicy {
            scopes: vec!["models:read".to_string()],
            allowed_models: vec!["allowed-m".to_string()],
            allowed_cidrs: vec!["127.0.0.0/8".to_string()],
            workspace_id: None,
        },
    )
    .await
    .unwrap();
    s1.create_workspace(
        "ws-persist-1",
        "Persist WS",
        "persist-user",
        1_760_000_000_000,
    )
    .await
    .unwrap();

    let app1 = app_for_store(Arc::new(s1));
    assert_eq!(
        app1.clone()
            .oneshot(req("GET", "/openai/v1/models", Some("raw-persist"), None))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    drop(app1);
    let s2 = LibsqlStorage::new(LibsqlConfig {
        url: db_path.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    let s2_check = s2.clone();
    let app2 = app_for_store(Arc::new(s2));

    let (st, list) = status_and_json(
        app2.clone()
            .oneshot(req("GET", "/openai/v1/models", Some("raw-persist"), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list["data"].as_array().unwrap().len(), 1);

    let (st, chat_err) = status_and_json(
        app2.clone()
            .oneshot(req(
                "POST",
                "/openai/v1/chat/completions",
                Some("raw-persist"),
                Some(
                    json!({"model": "allowed-m", "messages": [{"role": "user", "content": "hi"}]}),
                ),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(
        chat_err["error"]["code"],
        json!("scope_required:chat:write")
    );

    let (st, wss_scope) = status_and_json(
        app2.oneshot(req("GET", "/api/v1/workspaces", Some("raw-persist"), None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(
        wss_scope["error"]["code"],
        json!("scope_required:keys:manage")
    );
    let ws_direct = s2_check
        .get_workspace("ws-persist-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ws_direct.name, "Persist WS");

    let _ = std::fs::remove_dir_all(&dir);
}
