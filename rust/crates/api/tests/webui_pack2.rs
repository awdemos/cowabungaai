//! Integration tests for Feature Pack 2 backend routes (B1).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::extract::Query;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use cowabunga_api::router::router;
use cowabunga_api::routes::webui_search::web_search_inner;
use cowabunga_api::state::AppState;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage, Storage};
use cowabunga_models::ModelRegistry;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

async fn memory_router() -> Router {
    let storage = MemoryStorage::new();
    for (key, id, user) in [
        ("key-a", "key-id-a1", "user-A"),
        ("key-a2", "key-id-a2", "user-A"),
        ("key-b", "key-id-b1", "user-B"),
    ] {
        storage
            .add_api_key(
                key.to_string(),
                ApiKeyRecord {
                    id: id.to_string(),
                    user_id: user.to_string(),
                    name: "test".to_string(),
                    scopes: Vec::new(),
                    allowed_models: Vec::new(),
                    allowed_cidrs: Vec::new(),
                    workspace_id: None,
                },
            )
            .await;
    }
    router(Arc::new(AppState::new(
        Arc::new(storage),
        Arc::new(ModelRegistry::new()),
    )))
}

fn router_for_storage(storage: Arc<dyn Storage>) -> Router {
    router(Arc::new(AppState::new(
        storage,
        Arc::new(ModelRegistry::new()),
    )))
}

async fn send(
    app: &Router,
    key: Option<&str>,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> Response {
    send_with_headers(app, key, method, uri, body, &[]).await
}

async fn send_with_headers(
    app: &Router,
    key: Option<&str>,
    method: &str,
    uri: &str,
    body: Option<Value>,
    extra_headers: &[(&str, &str)],
) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(k) = key {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {k}"));
    }
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
    }
    let req = match body {
        Some(v) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    app.clone().oneshot(req).await.unwrap()
}

async fn body_value(resp: Response) -> Value {
    let bytes = to_bytes(resp.into_body(), 64 * 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "valid JSON expected: {e}, raw: {}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

async fn assert_status(resp: Response, expected: StatusCode) -> Value {
    assert_eq!(resp.status(), expected, "unexpected status");
    let v = body_value(resp).await;
    if expected.is_client_error() || expected.is_server_error() {
        assert!(v["error"].is_object(), "error envelope expected: {v}");
    }
    v
}

fn thread(id: &str, updated_at: i64, title: &str, body_marker: &str) -> Value {
    json!({
        "id": id,
        "updatedAt": updated_at,
        "title": title,
        "model": "stub-model",
        "messages": [{"role": "user", "content": body_marker}],
    })
}

#[tokio::test]
async fn chat_sync_lww_tombstones_validation_and_cross_user_isolation() {
    let app = memory_router().await;

    assert_status(
        send(&app, None, "GET", "/api/v1/chats", None).await,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/chats/sync",
            Some(json!({})),
        )
        .await,
        StatusCode::OK,
    )
    .await;

    let long_title = "t".repeat(250);
    let r = assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/chats/sync",
            Some(json!({
                "threads": [
                    thread("t1", 100, "First", "original-t1"),
                    thread("t2", 200, long_title.as_str(), "original-t2"),
                ],
            })),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert!(r.get("chats").is_none(), "must return 'threads' key: {r}");
    assert!(r.get("data").is_none());
    let arr = r["threads"].as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["id"], "t2");
    assert_eq!(arr[1]["id"], "t1");
    assert!(arr[0].get("data").is_none(), "entries are thread objects");
    assert_eq!(arr[0]["title"].as_str().unwrap().chars().count(), 200);

    // LWW: older and equal updates keep existing rows.
    let r = assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/chats/sync",
            Some(json!({
                "threads": [
                    thread("t1", 100, "equal-ts", "ignored-equal"),
                    thread("t2", 50, "older", "ignored-older"),
                    thread("t1", 150, "newer", "newer-t1"),
                ]
            })),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let arr = r["threads"].as_array().unwrap();
    assert_eq!(arr[0]["id"], "t2");
    assert_eq!(arr[1]["id"], "t1");
    assert_eq!(arr[1]["updatedAt"], 150);
    assert_eq!(arr[1]["messages"][0]["content"], "newer-t1");
    assert_eq!(arr[0]["title"], long_title[..200]);

    // Invalid sync requests write nothing, including mixed valid + invalid batches.
    let bad_bodies = vec![
        json!([]),
        json!("string"),
        json!({"threads": "not-array"}),
        json!({"deletedIds": "not-array"}),
        json!({"threads": [{"id": "bad id", "updatedAt": 1}]}),
        json!({"threads": [{"id": "", "updatedAt": 1}]}),
        json!({"threads": [{"id": "a".repeat(81), "updatedAt": 1}]}),
        json!({"threads": [{"id": "ok1", "updatedAt": 0}]}),
        json!({"threads": [{"id": "ok1", "updatedAt": -5}]}),
        json!({"threads": [{"id": "ok1", "updatedAt": "100"}]}),
        json!({"threads": [{"id": "ok1", "updatedAt": 1.5}]}),
        json!({"threads": [{"id": "ok1", "updatedAt": 1, "title": 123}]}),
        json!({"threads": [{"id": "ok1", "updatedAt": 1, "messages": "bad"}]}),
        json!({"threads": [{"id": "ok1", "updatedAt": 1, "messages": (0..2001).map(|_| json!({"role":"user","content":"x"})).collect::<Vec<_>>()}]}),
        json!({"threads": (0..21).map(|i| thread(&format!("n{i}"), 10, "t", "m")).collect::<Vec<_>>()}),
        json!({"deletedIds": (0..201).map(|i| format!("d{i}")).collect::<Vec<_>>()}),
        json!({"deletedIds": ["../escape"]}),
        json!({
            "threads": [thread("t3", 300, "valid", "m"), thread("BAD ID", 300, "bad", "m")],
            "deletedIds": ["t1"],
        }),
    ];
    for b in bad_bodies {
        assert_status(
            send(&app, Some("key-a"), "POST", "/api/v1/chats/sync", Some(b)).await,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let after_invalid = assert_status(
        send(&app, Some("key-a"), "GET", "/api/v1/chats", None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(after_invalid["threads"].as_array().unwrap().len(), 2);
    assert_eq!(after_invalid["threads"][0]["id"], "t2");
    assert_eq!(after_invalid["threads"][1]["id"], "t1");
    assert_eq!(after_invalid["threads"][1]["title"], "newer");

    // User B owns a chat with the same id as a user A chat.
    assert_status(
        send(
            &app,
            Some("key-b"),
            "POST",
            "/api/v1/chats/sync",
            Some(json!({"threads": [thread("t1", 999, "B title", "B body")]})),
        )
        .await,
        StatusCode::OK,
    )
    .await;

    // Tombstone deletion for user A leaves user B untouched.
    let synced = assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/chats/sync",
            Some(json!({"threads": [], "deletedIds": ["t1", "t2"]})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(synced["threads"], json!([]));
    let b_list = assert_status(
        send(&app, Some("key-b"), "GET", "/api/v1/chats", None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(b_list["threads"].as_array().unwrap().len(), 1);
    assert_eq!(b_list["threads"][0]["title"], "B title");

    // DELETE chat id validation and ownership.
    assert_status(
        send(
            &app,
            Some("key-a"),
            "DELETE",
            "/api/v1/chats/bad%20id",
            None,
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_status(
        send(&app, Some("key-a"), "DELETE", "/api/v1/chats/t1", None).await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_status(
        send(&app, Some("key-b"), "DELETE", "/api/v1/chats/t1", None).await,
        StatusCode::OK,
    )
    .await;
}

fn temp_db_path(label: &str) -> String {
    std::env::temp_dir()
        .join(format!(
            "cb-b1-{label}-{}.db",
            uuid::Uuid::new_v4().simple()
        ))
        .to_string_lossy()
        .to_string()
}

fn cleanup_db_files(path: &str) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

async fn seed_libsql_key(store: &LibsqlStorage, user_id: &str, key_id: &str, raw_key: &str) {
    let hash = hex::encode(Sha256::digest(raw_key.as_bytes()));
    store
        .insert_api_key(user_id, key_id, &hash, "test-key")
        .await
        .unwrap();
}

#[tokio::test]
async fn libsql_chat_sync_shares_files_persist_across_reopen() {
    let path = temp_db_path("reopen");
    let token;
    let doc_id;

    {
        let store = LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap();
        seed_libsql_key(&store, "user-A", "libsql-key-a1", "libsql-key-a").await;
        seed_libsql_key(&store, "user-B", "libsql-key-b1", "libsql-key-b").await;
        let app = router_for_storage(Arc::new(store));

        assert_status(
            send(
                &app,
                Some("libsql-key-a"),
                "POST",
                "/api/v1/chats/sync",
                Some(json!({"threads": [thread("lc1", 100, "Persisted", "v1"), thread("lc2", 200, "Delete me", "d")]})),
            )
            .await,
            StatusCode::OK,
        )
        .await;

        let created = assert_status(
            send(
                &app,
                Some("libsql-key-a"),
                "POST",
                "/api/v1/shares",
                Some(json!({"thread": thread("lc1", 100, "Persisted share", "hello share")})),
            )
            .await,
            StatusCode::CREATED,
        )
        .await;
        token = created["token"].as_str().unwrap().to_string();

        let content = format!(
            "{}\n\n{}",
            "rust borrow checker ownership lifetime safety ".repeat(40),
            "photosynthesis chlorophyll sunlight plant cell ".repeat(40)
        );
        let up = assert_status(
            send(
                &app,
                Some("libsql-key-a"),
                "POST",
                "/api/v1/files",
                Some(json!({"name": "libsql-doc.txt", "content_text": content})),
            )
            .await,
            StatusCode::CREATED,
        )
        .await;
        doc_id = up["id"].as_str().unwrap().to_string();

        drop(app);
    }

    {
        let reopened = LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap();
        let app = router_for_storage(Arc::new(reopened));

        let listed = assert_status(
            send(&app, Some("libsql-key-a"), "GET", "/api/v1/chats", None).await,
            StatusCode::OK,
        )
        .await;
        let threads = listed["threads"].as_array().unwrap();
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0]["id"], "lc2");
        assert_eq!(threads[1]["id"], "lc1");

        // Cross-user isolation and LWW after reopen.
        let other = assert_status(
            send(&app, Some("libsql-key-b"), "GET", "/api/v1/chats", None).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(other["threads"], json!([]));

        assert_status(
            send(
                &app,
                Some("libsql-key-a"),
                "POST",
                "/api/v1/chats/sync",
                Some(json!({
                    "deletedIds": ["lc2"],
                    "threads": [thread("lc1", 50, "Stale", "stale-payload"), thread("lc3", 300, "New", "v3")],
                })),
            )
            .await,
            StatusCode::OK,
        )
        .await;

        // Public share token still works after reopen and after revoke.
        let pub_before = assert_status(
            send(
                &app,
                None,
                "GET",
                &format!("/api/v1/shares/public/{token}"),
                None,
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(pub_before["title"], "Persisted share");
        assert_eq!(pub_before["shared"], true);
        let pub_raw = serde_json::to_string(&pub_before).unwrap();
        assert!(!pub_raw.contains("user-A"));

        let shares = assert_status(
            send(&app, Some("libsql-key-a"), "GET", "/api/v1/shares", None).await,
            StatusCode::OK,
        )
        .await;
        let share_id = shares["shares"][0]["id"].as_str().unwrap().to_string();
        assert!(shares["shares"][0].get("token_hash").is_none());
        assert!(shares["shares"][0].get("payload").is_none());

        assert_status(
            send(
                &app,
                Some("libsql-key-b"),
                "DELETE",
                &format!("/api/v1/shares/{share_id}"),
                None,
            )
            .await,
            StatusCode::NOT_FOUND,
        )
        .await;
        assert_status(
            send(
                &app,
                Some("libsql-key-a"),
                "DELETE",
                &format!("/api/v1/shares/{share_id}"),
                None,
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_status(
            send(
                &app,
                None,
                "GET",
                &format!("/api/v1/shares/public/{token}"),
                None,
            )
            .await,
            StatusCode::NOT_FOUND,
        )
        .await;

        // RAG retrieval on reopened Libsql DB.
        let rag = assert_status(
            send(
                &app,
                Some("libsql-key-a"),
                "POST",
                "/api/v1/rag/query",
                Some(json!({"query": "photosynthesis chlorophyll", "top_k": 2})),
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(rag["method"], "bm25");
        assert_eq!(rag["doc_count"], 1);
        let results = rag["results"].as_array().unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0]["doc_id"], doc_id.as_str());
        assert!(results[0]["score"].as_f64().unwrap() > 0.0);
        assert!(
            results[0]["text"]
                .as_str()
                .unwrap()
                .contains("photosynthesis")
        );

        let listed_files = assert_status(
            send(&app, Some("libsql-key-a"), "GET", "/api/v1/files", None).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(listed_files["data"].as_array().unwrap().len(), 1);
        assert!(listed_files["data"][0].get("chunks_json").is_none());

        assert_status(
            send(
                &app,
                Some("libsql-key-a"),
                "DELETE",
                &format!("/api/v1/files/{doc_id}"),
                None,
            )
            .await,
            StatusCode::OK,
        )
        .await;

        drop(app);
    }

    let verify = LibsqlStorage::new(LibsqlConfig {
        url: path.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    let rows = verify
        .sync_webui_chats("user-A", &[], vec![])
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|r| r.id == "lc1" && r.updated_at == 100));
    assert!(rows.iter().any(|r| r.id == "lc3" && r.updated_at == 300));
    assert!(!rows.iter().any(|r| r.id == "lc2"));
    drop(verify);
    cleanup_db_files(&path);
}

#[tokio::test]
async fn share_routes_public_envelope_validation_and_ip_rate_limit() {
    let app = memory_router().await;

    assert_status(
        send(&app, None, "GET", "/api/v1/shares", None).await,
        StatusCode::UNAUTHORIZED,
    )
    .await;

    assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/shares",
            Some(json!({"thread": {"title": "Empty", "messages": [{"role": "system", "content": "only system"}]}})),
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;

    let created = assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/shares",
            Some(json!({
                "thread": {
                    "id": "orig-id",
                    "title": "Shared title",
                    "model": "test-model",
                    "systemPrompt": "be concise",
                    "user_id": "user-A-should-not-leak",
                    "messages": [
                        {"role": "system", "content": "internal system prompt in messages"},
                        {"role": "tool", "content": "tool output", "tool_call_id": "x"},
                        {"role": "user", "content": "hello world"},
                        {"role": "assistant", "content": "hi there", "reasoning": "chain of thought", "extra_secret": "s"},
                        {"role": "assistant", "content": ""}
                    ]
                }
            })),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let share_id = created["id"].as_str().unwrap().to_string();
    let token = created["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 32);
    assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(created["path"], format!("/shared/{token}"));
    assert_eq!(created["title"], "Shared title");
    assert!(created["created_at"].as_i64().unwrap() > 0);

    let public_body = assert_status(
        send(
            &app,
            None,
            "GET",
            &format!("/api/v1/shares/public/{token}"),
            None,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(public_body["title"], "Shared title");
    assert_eq!(public_body["model"], "test-model");
    assert_eq!(public_body["systemPrompt"], "be concise");
    assert_eq!(public_body["shared"], true);
    assert_eq!(public_body["created_at"], created["created_at"]);
    let msgs = public_body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["reasoning"], "chain of thought");
    let raw_public = serde_json::to_string(&public_body).unwrap();
    for forbidden in [
        "user-A",
        "user_id",
        "token_hash",
        "internal system prompt",
        "extra_secret",
    ] {
        assert!(
            !raw_public.contains(forbidden),
            "leaked {forbidden}: {raw_public}"
        );
    }

    // Invalid or unknown tokens return clean 404.
    assert_status(
        send(&app, None, "GET", "/api/v1/shares/public/short", None).await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_status(
        send(
            &app,
            None,
            "GET",
            "/api/v1/shares/public/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa%21",
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_status(
        send(
            &app,
            None,
            "GET",
            &format!("/api/v1/shares/public/{}", "b".repeat(32)),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;

    // List metadata shape and id validation.
    let listed = assert_status(
        send(&app, Some("key-a"), "GET", "/api/v1/shares", None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed["shares"].as_array().unwrap().len(), 1);
    assert_eq!(listed["shares"][0]["is_active"], true);
    assert!(listed["shares"][0].get("token_hash").is_none());
    assert!(listed["shares"][0].get("payload").is_none());

    assert_status(
        send(
            &app,
            Some("key-a"),
            "DELETE",
            "/api/v1/shares/bad%20id",
            None,
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_status(
        send(
            &app,
            Some("key-b"),
            "DELETE",
            &format!("/api/v1/shares/{share_id}"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;

    // Public IP rate limit: 60 allowed, 61st 429 per IP.
    let mut saw_429 = false;
    for _ in 0..61 {
        let resp = send_with_headers(
            &app,
            None,
            "GET",
            &format!("/api/v1/shares/public/{}", "c".repeat(32)),
            None,
            &[("x-forwarded-for", "203.0.113.50")],
        )
        .await;
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            saw_429 = true;
            let body = body_value(resp).await;
            assert!(body["error"].is_object());
            break;
        } else {
            assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        }
    }
    assert!(saw_429, "expected 429 after 60 requests from same IP");
    assert_status(
        send_with_headers(
            &app,
            None,
            "GET",
            &format!("/api/v1/shares/public/{}", "c".repeat(32)),
            None,
            &[("x-forwarded-for", "203.0.113.99")],
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;

    // Revoke twice returns 200 both times; public fetch now 404.
    for _ in 0..2 {
        let revoked = assert_status(
            send(
                &app,
                Some("key-a"),
                "DELETE",
                &format!("/api/v1/shares/{share_id}"),
                None,
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(revoked, json!({"id": share_id, "deleted": true}));
    }
    assert_status(
        send(
            &app,
            None,
            "GET",
            &format!("/api/v1/shares/public/{token}"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[tokio::test]
async fn files_rag_validation_retrieval_and_ownership() {
    let app = memory_router().await;

    for bad in [
        json!({"name": "", "content_text": "hello"}),
        json!({"name": "   ", "content_text": "hello"}),
        json!({"name": "bad\nname", "content_text": "hello"}),
        json!({"name": "x".repeat(121), "content_text": "hello"}),
        json!({"name": "ok.txt", "content_text": "   "}),
        json!({"name": "ok.txt", "content_text": ""}),
        json!({"name": "ok.txt", "content_text": "é".repeat(200_001)}),
        json!({"name": 123, "content_text": "hi"}),
    ] {
        assert_status(
            send(&app, Some("key-a"), "POST", "/api/v1/files", Some(bad)).await,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }

    let rust_text = (0..30)
        .map(|i| format!("Section {i}: rust borrow checker ownership lifetime memory safety compiler rules and references.\n\n"))
        .collect::<Vec<_>>()
        .join("");
    let cook_text = (0..20)
        .map(|i| format!("Recipe {i}: bread baking sourdough yeast flour water salt fermentation oven crust.\n\n"))
        .collect::<Vec<_>>()
        .join("");

    let up1 = assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/files",
            Some(json!({"name": "rust-notes.md", "content_text": rust_text})),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let doc1_id = up1["id"].as_str().unwrap().to_string();
    assert_eq!(up1["name"], "rust-notes.md");
    assert_eq!(up1["size_bytes"], rust_text.len());
    assert!(up1["chunk_count"].as_i64().unwrap() > 1);

    let up2 = assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/files",
            Some(json!({"name": "cooking.txt", "content_text": cook_text})),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let doc2_id = up2["id"].as_str().unwrap().to_string();

    // List response leaks no content or chunks.
    let list = assert_status(
        send(&app, Some("key-a"), "GET", "/api/v1/files", None).await,
        StatusCode::OK,
    )
    .await;
    let items = list["data"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for item in items {
        let mut keys: Vec<&str> = item
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            ["chunk_count", "created_at", "id", "name", "size_bytes"]
        );
    }
    assert_eq!(
        assert_status(
            send(&app, Some("key-b"), "GET", "/api/v1/files", None).await,
            StatusCode::OK
        )
        .await["data"],
        json!([])
    );

    // BM25 relevance and positive scores.
    let rag = assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/rag/query",
            Some(json!({"query": "rust borrow checker", "top_k": 3})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(rag["method"], "bm25");
    let results = rag["results"].as_array().unwrap();
    assert!(!results.is_empty());
    assert_eq!(results[0]["doc_name"], "rust-notes.md");
    for r in results {
        assert!(r["score"].as_f64().unwrap() > 0.0);
        assert!(r["chunk_index"].as_u64().is_some());
    }

    // Restricting doc_ids filters candidates; no match returns empty results.
    let scoped = assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/rag/query",
            Some(json!({"query": "rust borrow checker", "doc_ids": [doc2_id]})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(scoped["results"], json!([]));
    assert_eq!(scoped["doc_count"], 1);
    let nomatch = assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/rag/query",
            Some(json!({"query": "zzzznotpresent"})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(nomatch["results"], json!([]));

    // Cross-user cannot retrieve or delete another user's documents.
    let cross_rag = assert_status(
        send(
            &app,
            Some("key-b"),
            "POST",
            "/api/v1/rag/query",
            Some(json!({"query": "rust borrow", "doc_ids": [doc1_id]})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cross_rag["results"], json!([]));
    assert_eq!(cross_rag["doc_count"], 0);
    assert_status(
        send(
            &app,
            Some("key-b"),
            "DELETE",
            &format!("/api/v1/files/{doc1_id}"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;

    // Bad RAG requests.
    for bad in [
        json!({"query": ""}),
        json!({"query": "   "}),
        json!({"query": "q".repeat(4001)}),
        json!({"query": "rust", "top_k": 0}),
        json!({"query": "rust", "top_k": 11}),
        json!({"query": "rust", "top_k": "4"}),
        json!({"query": "rust", "doc_ids": (0..51).map(|i| format!("d{i}")).collect::<Vec<_>>()}),
        json!({"query": "rust", "doc_ids": ["bad id"]}),
    ] {
        assert_status(
            send(&app, Some("key-a"), "POST", "/api/v1/rag/query", Some(bad)).await,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }

    assert_status(
        send(
            &app,
            Some("key-a"),
            "DELETE",
            "/api/v1/files/bad%20id",
            None,
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_status(
        send(
            &app,
            Some("key-a"),
            "DELETE",
            &format!("/api/v1/files/{doc1_id}"),
            None,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_status(
        send(
            &app,
            Some("key-a"),
            "DELETE",
            &format!("/api/v1/files/{doc1_id}"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    let after_del = assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/rag/query",
            Some(json!({"query": "rust borrow"})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(after_del["results"], json!([]));
}

#[tokio::test]
async fn web_search_inner_maps_mock_results_and_errors_cleanly() {
    let last_query: Arc<Mutex<Option<HashMap<String, String>>>> = Arc::new(Mutex::new(None));
    let last_query_bg = last_query.clone();

    let mock_app = Router::new().route(
        "/search",
        get(move |Query(params): Query<HashMap<String, String>>| {
            let last_query = last_query_bg.clone();
            async move {
                *last_query.lock().unwrap() = Some(params);
                let items: Vec<Value> = (0..12)
                    .map(|i| {
                        json!({
                            "title": format!("result-{i}-{}", "t".repeat(250)),
                            "url": format!("https://example.com/{i}"),
                            "content": format!("snippet-{i} {}", "c".repeat(700)),
                        })
                    })
                    .collect();
                Json(json!({"results": items}))
            }
        }),
    );

    let mock_app_filtered = Router::new().route(
        "/search",
        get(|| async {
            Json(json!({
                "results": [
                    {"title": "ftp", "url": "ftp://example.com/x", "content": "skip"},
                    {"title": "js", "url": "javascript:alert(1)", "content": "skip"},
                    {"title": "no-url", "content": "skip"},
                    {"title": "good", "url": "http://example.com/ok", "content": "yes"}
                ]
            }))
        }),
    );
    let mock_bad_status = Router::new().route(
        "/search",
        get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
    );
    let mock_invalid_json =
        Router::new().route("/search", get(|| async { (StatusCode::OK, "not json") }));
    let mock_huge = Router::new().route(
        "/search",
        get(|| async { (StatusCode::OK, "x".repeat(600 * 1024)) }),
    );

    async fn serve_mock(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), handle)
    }

    let (base, h1) = serve_mock(mock_app).await;
    let r = web_search_inner(&json!({"query": "rust & async", "max_results": 3}), &base).await;
    assert_eq!(r.status(), StatusCode::OK);
    let v = body_value(r).await;
    assert_eq!(v["engine"], "searxng");
    let results = v["results"].as_array().unwrap();
    assert_eq!(results.len(), 3, "max_results caps after filtering");
    assert_eq!(results[0]["title"].as_str().unwrap().chars().count(), 200);
    assert_eq!(results[0]["content"].as_str().unwrap().chars().count(), 600);
    let params = last_query.lock().unwrap().clone().unwrap();
    assert_eq!(params.get("q").map(String::as_str), Some("rust & async"));
    assert_eq!(params.get("format").map(String::as_str), Some("json"));
    h1.abort();

    let (base2, h2) = serve_mock(mock_app_filtered).await;
    let r2 = web_search_inner(&json!({"query": "q"}), &base2).await;
    let v2 = body_value(r2).await;
    let items2 = v2["results"].as_array().unwrap();
    assert_eq!(items2.len(), 1);
    assert_eq!(items2[0]["url"], "http://example.com/ok");
    assert_eq!(items2[0]["title"], "good");
    assert_eq!(items2[0]["content"], "yes");
    h2.abort();

    for bad_router in [mock_bad_status, mock_invalid_json, mock_huge] {
        let (bad_base, hb) = serve_mock(bad_router).await;
        let resp = web_search_inner(&json!({"query": "q"}), &bad_base).await;
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        let err_body = body_value(resp).await;
        assert_eq!(
            err_body["error"]["message"],
            "Web search service is unavailable"
        );
        assert_eq!(err_body["error"]["type"], "server_error");
        assert!(
            !serde_json::to_string(&err_body)
                .unwrap()
                .contains(&bad_base)
        );
        hb.abort();
    }

    // Unreachable closed port -> 502 without leaking base URL.
    let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);
    let closed_base = format!("http://127.0.0.1:{closed_port}");
    let unreach = web_search_inner(&json!({"query": "q"}), &closed_base).await;
    assert_eq!(unreach.status(), StatusCode::BAD_GATEWAY);
    let unreach_body = body_value(unreach).await;
    assert!(
        !serde_json::to_string(&unreach_body)
            .unwrap()
            .contains(&closed_port.to_string())
    );

    // Invalid query and max_results -> 400.
    for bad in [
        json!({}),
        json!({"query": ""}),
        json!({"query": "   "}),
        json!({"query": "q".repeat(401)}),
        json!({"query": "bad\nline"}),
        json!({"query": "ok", "max_results": 0}),
        json!({"query": "ok", "max_results": 9}),
        json!({"query": "ok", "max_results": "3"}),
        json!(["not-object"]),
    ] {
        let resp = web_search_inner(&bad, "http://127.0.0.1:1").await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "body {bad}");
        assert!(
            !serde_json::to_string(&body_value(resp).await)
                .unwrap()
                .contains("127.0.0.1:1")
        );
    }
}

#[tokio::test]
async fn web_search_route_auth_and_per_api_key_rate_limit() {
    let app = memory_router().await;
    assert_status(
        send(
            &app,
            None,
            "POST",
            "/api/v1/tools/web_search",
            Some(json!({"query": "test"})),
        )
        .await,
        StatusCode::UNAUTHORIZED,
    )
    .await;

    // Middleware counts before validation; invalid query avoids real network calls.
    for i in 0..30 {
        let resp = send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/tools/web_search",
            Some(json!({"query": ""})),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "request {i} should pass limiter"
        );
    }
    assert_status(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/api/v1/tools/web_search",
            Some(json!({"query": ""})),
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    // Second key belonging to the same user is unaffected.
    assert_status(
        send(
            &app,
            Some("key-a2"),
            "POST",
            "/api/v1/tools/web_search",
            Some(json!({"query": ""})),
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
}
