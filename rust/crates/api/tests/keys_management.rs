//! Integration tests for API key creation, listing, scoping, and revocation.

use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use cowabunga_api::router::router;
use cowabunga_api::routes::keys::{MAX_KEY_NAME_CHARS, validate_key_name};
use cowabunga_api::state::AppState;
use cowabunga_db::storage::{MAX_ACTIVE_KEYS_PER_USER, Storage};
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage, StorageError};
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;

fn registry() -> Arc<ModelRegistry> {
    let mut registry = ModelRegistry::new();
    registry.add(Model {
        name: "stub-model".to_string(),
        backend: "stub".to_string(),
    });
    Arc::new(registry)
}

async fn body_bytes(resp: axum::response::Response) -> Vec<u8> {
    to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec()
}

async fn body_json(resp: axum::response::Response) -> Value {
    let b = body_bytes(resp).await;
    serde_json::from_slice(&b).unwrap_or(Value::Null)
}

fn json_req(method: &str, uri: &str, bearer: Option<&str>, body: Option<Value>) -> Request<Body> {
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

async fn seed_key(store: &dyn Storage, raw: &str, user_id: &str, name: &str) -> String {
    let hash = hex_hash(raw);
    let id = format!("key-{}", &hash[..24]);
    store
        .insert_api_key(user_id, &id, &hash, name)
        .await
        .expect("seed insert must succeed");
    id
}

fn hex_hash(raw: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(raw.as_bytes()))
}

fn temp_db_path(label: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir()
        .join(format!("cb-keys-{label}-{}-{nanos}.db", std::process::id()))
        .to_string_lossy()
        .to_string()
}

fn cleanup_db(path: &str) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

async fn run_full_key_lifecycle(app: Router, store: Arc<dyn Storage>, bootstrap_id: &str) {
    let r = app
        .clone()
        .oneshot(json_req(
            "POST",
            "/openai/v1/keys",
            None,
            Some(json!({"name": "x"})),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    let r = app
        .clone()
        .oneshot(json_req(
            "POST",
            "/openai/v1/keys",
            Some("bad-secret"),
            Some(json!({"name": "x"})),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    for bad in [
        json!({"name": ""}),
        json!({"name": "   "}),
        json!({"name": "a".repeat(MAX_KEY_NAME_CHARS + 1)}),
        json!({"name": "bad\nname"}),
    ] {
        let r = app
            .clone()
            .oneshot(json_req(
                "POST",
                "/openai/v1/keys",
                Some("bootstrap-secret"),
                Some(bad),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "bad name must 400");
    }

    let r = app
        .clone()
        .oneshot(json_req(
            "POST",
            "/openai/v1/keys",
            Some("bootstrap-secret"),
            Some(json!({"name": "  laptop-hermes  "})),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let created = body_json(r).await;
    let raw_new = created["key"].as_str().expect("plaintext key returned");
    let new_id = created["id"].as_str().unwrap().to_string();
    assert!(raw_new.starts_with("cb-"), "raw key prefix: {raw_new}");
    assert_eq!(raw_new.len(), 67);
    assert_eq!(created["name"].as_str().unwrap(), "laptop-hermes");

    let models = app
        .clone()
        .oneshot(json_req("GET", "/openai/v1/models", Some(raw_new), None))
        .await
        .unwrap();
    assert_eq!(models.status(), StatusCode::OK, "new key authenticates");

    let list_resp = app
        .clone()
        .oneshot(json_req("GET", "/openai/v1/keys", Some(raw_new), None))
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let raw_list = String::from_utf8(body_bytes(list_resp).await).unwrap();
    assert!(!raw_list.contains(raw_new), "list leaks plaintext key");
    assert!(
        !raw_list.contains(&hex_hash(raw_new)),
        "list leaks key hash"
    );
    let list_json: Value = serde_json::from_str(&raw_list).unwrap();
    let data = list_json["data"].as_array().unwrap();
    assert_eq!(data.len(), 2, "bootstrap and created keys listed: {data:?}");
    let cur_entry = data.iter().find(|e| e["id"] == new_id).unwrap();
    assert_eq!(cur_entry["current"], true);
    let boot_entry = data.iter().find(|e| e["id"] == bootstrap_id).unwrap();
    assert_eq!(boot_entry["current"], false);

    let other_id = seed_key(store.as_ref(), "other-user-secret", "user-other", "other").await;
    let cross_list = app
        .clone()
        .oneshot(json_req(
            "GET",
            "/openai/v1/keys",
            Some("other-user-secret"),
            None,
        ))
        .await
        .unwrap();
    let cross_body = body_json(cross_list).await;
    let cross_data = cross_body["data"].as_array().unwrap();
    assert_eq!(cross_data.len(), 1, "other user only sees own key");
    assert_eq!(cross_data[0]["id"], other_id);

    let cross_del = app
        .clone()
        .oneshot(json_req(
            "DELETE",
            &format!("/openai/v1/keys/{new_id}"),
            Some("other-user-secret"),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(
        cross_del.status(),
        StatusCode::NOT_FOUND,
        "cross-owner revoke hidden"
    );

    let self_del = app
        .clone()
        .oneshot(json_req(
            "DELETE",
            &format!("/openai/v1/keys/{new_id}"),
            Some(raw_new),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(
        self_del.status(),
        StatusCode::BAD_REQUEST,
        "cannot revoke current key"
    );

    let rev = app
        .clone()
        .oneshot(json_req(
            "DELETE",
            &format!("/openai/v1/keys/{new_id}"),
            Some("bootstrap-secret"),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(rev.status(), StatusCode::OK);
    assert_eq!(body_json(rev).await["deleted"], true);

    let after_revoke_models = app
        .clone()
        .oneshot(json_req("GET", "/openai/v1/models", Some(raw_new), None))
        .await
        .unwrap();
    assert_eq!(after_revoke_models.status(), StatusCode::UNAUTHORIZED);

    let still_boot = app
        .clone()
        .oneshot(json_req(
            "GET",
            "/openai/v1/models",
            Some("bootstrap-secret"),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(still_boot.status(), StatusCode::OK);
}

#[tokio::test]
async fn keys_lifecycle_memory_storage() {
    let store = MemoryStorage::new();
    let bootstrap_id = seed_key(&store, "bootstrap-secret", "user-boot", "env-bootstrap").await;
    let app = router(Arc::new(AppState::new(Arc::new(store.clone()), registry())));
    run_full_key_lifecycle(app, Arc::new(store), &bootstrap_id).await;
}

#[tokio::test]
async fn keys_lifecycle_libsql_file_storage_and_persistence_across_reopen() {
    let path = temp_db_path("lifecycle");
    let store = LibsqlStorage::new(LibsqlConfig {
        url: path.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    let store = Arc::new(store);
    let bootstrap_id = seed_key(
        store.as_ref(),
        "bootstrap-secret",
        "user-boot",
        "env-bootstrap",
    )
    .await;
    let app = router(Arc::new(AppState::new(
        store.clone() as Arc<dyn Storage>,
        registry(),
    )));
    run_full_key_lifecycle(app, store as Arc<dyn Storage>, &bootstrap_id).await;

    // Persistence check: create one more key and reopen the file DB.
    let path_for_state = path.clone();
    let fresh_store = LibsqlStorage::new(LibsqlConfig {
        url: path_for_state.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    let app2 = router(Arc::new(AppState::new(Arc::new(fresh_store), registry())));
    let r = app2
        .clone()
        .oneshot(json_req(
            "POST",
            "/openai/v1/keys",
            Some("bootstrap-secret"),
            Some(json!({"name": "durable"})),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let raw_key = body_json(r).await["key"].as_str().unwrap().to_string();

    drop(app2);
    let reopened = LibsqlStorage::new(LibsqlConfig {
        url: path.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    let rec = reopened
        .get_api_key(&raw_key)
        .await
        .expect("key persists after reopen");
    assert_eq!(rec.name, "durable");

    drop(reopened);
    cleanup_db(&path);
}

#[tokio::test]
async fn active_key_cap_enforced_atomically() {
    let store = MemoryStorage::new();
    let mut handles = Vec::new();
    let shared = Arc::new(store);
    for i in 0..(MAX_ACTIVE_KEYS_PER_USER + 10) {
        let s = shared.clone();
        handles.push(tokio::spawn(async move {
            let hash = format!("hash-{i}");
            let id = format!("key-cap-{i}");
            s.insert_api_key("user-cap", &id, &hash, &format!("k{i}"))
                .await
        }));
    }
    let mut ok_count = 0;
    let mut conflict_count = 0;
    for h in handles {
        match h.await.unwrap() {
            Ok(()) => ok_count += 1,
            Err(StorageError::Conflict(_)) => conflict_count += 1,
            Err(e) => panic!("unexpected error: {e}"),
        }
    }
    assert_eq!(ok_count, MAX_ACTIVE_KEYS_PER_USER);
    assert_eq!(conflict_count, 10);
    let list = shared.list_api_keys("user-cap").await.unwrap();
    assert_eq!(list.len(), MAX_ACTIVE_KEYS_PER_USER);
}

#[test]
fn validate_key_name_rules() {
    assert_eq!(validate_key_name("  ok-key  ").unwrap(), "ok-key");
    assert!(validate_key_name("").is_err());
    assert!(validate_key_name("a\nb").is_err());
    assert!(validate_key_name(&"x".repeat(65)).is_err());
}
