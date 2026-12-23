//! Integration tests for thread ownership, lifecycle, validation, pagination,
//! quotas, TTL/eviction bounds, and lock behavior of the OpenAI Threads routes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use futures::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use cowabunga_api::router::router;
use cowabunga_api::routes::threads::{
    MAX_MESSAGE_CONTENT_BYTES, MAX_MESSAGES_PER_THREAD, MAX_METADATA_BYTES, ThreadLimits,
    ThreadStore,
};
use cowabunga_api::state::AppState;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage, Storage};
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;

async fn two_key_memory_storage() -> Arc<dyn Storage> {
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
    Arc::new(storage)
}

fn test_state(storage: Arc<dyn Storage>, limits: Option<ThreadLimits>) -> Arc<AppState> {
    let mut registry = ModelRegistry::new();
    registry.add(Model {
        name: "stub-model".to_string(),
        backend: "stub".to_string(),
    });
    let mut state = AppState::new(storage, Arc::new(registry));
    if let Some(limits) = limits {
        state = state.with_threads(ThreadStore::with_limits(limits));
    }
    Arc::new(state)
}

async fn app_with_limits(limits: ThreadLimits) -> Router {
    router(test_state(two_key_memory_storage().await, Some(limits)))
}

async fn app() -> Router {
    router(test_state(two_key_memory_storage().await, None))
}

async fn send(
    app: &Router,
    key: Option<&str>,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(k) = key {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {k}"));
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

async fn send_raw(app: &Router, key: &str, method: &str, uri: &str, raw: &[u8]) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(raw.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn body_value(resp: Response) -> Value {
    let bytes = to_bytes(resp.into_body(), 32 * 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).expect("valid JSON body")
}

async fn expect_error(resp: Response, status: StatusCode) -> Value {
    assert_eq!(resp.status(), status, "expected HTTP {status}");
    let body = body_value(resp).await;
    assert!(body["error"].is_object(), "error must be object: {body}");
    assert!(
        body["error"]["message"].is_string(),
        "error.message must be string: {body}"
    );
    body
}

async fn create_thread(app: &Router, key: &str) -> String {
    let resp = send(
        app,
        Some(key),
        "POST",
        "/openai/v1/threads",
        Some(json!({})),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    body_value(resp).await["id"].as_str().unwrap().to_string()
}

async fn create_message(app: &Router, key: &str, tid: &str, content: &str) -> Value {
    let resp = send(
        app,
        Some(key),
        "POST",
        &format!("/openai/v1/threads/{tid}/messages"),
        Some(json!({"role": "user", "content": content})),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    body_value(resp).await
}

fn content_text(msg: &Value) -> &str {
    msg["content"][0]["text"]["value"].as_str().unwrap()
}

async fn assert_cross_owner_matrix(app: &Router, victim_key: &str, attacker_key: &str) {
    let tid = create_thread(app, victim_key).await;
    let m1 = create_message(app, victim_key, &tid, "victim secret").await;
    let mid = m1["id"].as_str().unwrap().to_string();

    let attacker_own_tid = create_thread(app, attacker_key).await;
    assert_ne!(tid, attacker_own_tid);

    let checks = [
        ("GET", format!("/openai/v1/threads/{tid}"), None),
        (
            "POST",
            format!("/openai/v1/threads/{tid}"),
            Some(json!({"metadata": {"stolen": "yes"}})),
        ),
        ("DELETE", format!("/openai/v1/threads/{tid}"), None),
        ("GET", format!("/openai/v1/threads/{tid}/messages"), None),
        (
            "POST",
            format!("/openai/v1/threads/{tid}/messages"),
            Some(json!({"role": "system", "content": "forged"})),
        ),
        (
            "GET",
            format!("/openai/v1/threads/{tid}/messages/{mid}"),
            None,
        ),
        (
            "DELETE",
            format!("/openai/v1/threads/{tid}/messages/{mid}"),
            None,
        ),
        (
            "GET",
            format!("/openai/v1/threads/{attacker_own_tid}/messages/{mid}"),
            None,
        ),
    ];
    for (method, uri, body) in checks {
        let resp = send(app, Some(attacker_key), method, &uri, body).await;
        expect_error(resp, StatusCode::NOT_FOUND).await;
    }

    let list = body_value(
        send(
            app,
            Some(attacker_key),
            "GET",
            "/openai/v1/threads?limit=100",
            None,
        )
        .await,
    )
    .await;
    let ids: Vec<&str> = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(ids.contains(&attacker_own_tid.as_str()));
    assert!(!ids.contains(&tid.as_str()));

    // Victim's thread and messages remain intact and unmodified.
    let victim_thread = body_value(
        send(
            app,
            Some(victim_key),
            "GET",
            &format!("/openai/v1/threads/{tid}"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(victim_thread["metadata"], json!({}));
    assert!(victim_thread.get("owner").is_none());

    let victim_msgs = body_value(
        send(
            app,
            Some(victim_key),
            "GET",
            &format!("/openai/v1/threads/{tid}/messages"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(victim_msgs["data"].as_array().unwrap().len(), 1);
    assert_eq!(content_text(&victim_msgs["data"][0]), "victim secret");
}

#[tokio::test]
async fn unauthenticated_requests_return_401_openai_envelope() {
    let app = app().await;
    for (method, uri) in [
        ("GET", "/openai/v1/threads"),
        ("POST", "/openai/v1/threads"),
        ("GET", "/openai/v1/threads/thread_x"),
        ("GET", "/openai/v1/threads/thread_x/messages"),
        ("POST", "/openai/v1/threads/thread_x/messages"),
    ] {
        let body = if method == "POST" {
            Some(json!({}))
        } else {
            None
        };
        expect_error(
            send(&app, None, method, uri, body).await,
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
}

#[tokio::test]
async fn cross_owner_bola_blocked_and_same_user_second_key_allowed() {
    let app = app().await;
    assert_cross_owner_matrix(&app, "key-a", "key-b").await;

    let tid = create_thread(&app, "key-a").await;
    create_message(&app, "key-a", &tid, "hello").await;
    // Second key mapped to the same user_id principal may read the thread.
    assert_eq!(
        send(
            &app,
            Some("key-a2"),
            "GET",
            &format!("/openai/v1/threads/{tid}"),
            None
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        send(
            &app,
            Some("key-a2"),
            "GET",
            &format!("/openai/v1/threads/{tid}/messages"),
            None
        )
        .await
        .status(),
        StatusCode::OK
    );

    // Same-owner full CRUD happy path.
    let upd = body_value(
        send(
            &app,
            Some("key-a"),
            "POST",
            &format!("/openai/v1/threads/{tid}"),
            Some(json!({"metadata": {"topic": "math"}})),
        )
        .await,
    )
    .await;
    assert_eq!(upd["metadata"]["topic"], "math");
    assert!(upd.get("owner").is_none());

    let listed =
        body_value(send(&app, Some("key-a"), "GET", "/openai/v1/threads", None).await).await;
    assert_eq!(listed["object"], "list");
    assert!(
        listed["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t.get("owner").is_none())
    );
}

#[tokio::test]
async fn missing_targets_auto_create_and_phantom_deletes_return_404() {
    let app = app().await;
    expect_error(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/openai/v1/threads/thread_does_not_exist/messages",
            Some(json!({"role": "user", "content": "hi"})),
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    expect_error(
        send(
            &app,
            Some("key-a"),
            "GET",
            "/openai/v1/threads/thread_does_not_exist/messages",
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    expect_error(
        send(
            &app,
            Some("key-a"),
            "GET",
            "/openai/v1/threads/thread_does_not_exist",
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    expect_error(
        send(
            &app,
            Some("key-a"),
            "DELETE",
            "/openai/v1/threads/thread_does_not_exist",
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;

    let tid = create_thread(&app, "key-a").await;
    expect_error(
        send(
            &app,
            Some("key-a"),
            "DELETE",
            &format!("/openai/v1/threads/{tid}/messages/msg_missing"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;

    let msg = create_message(&app, "key-a", &tid, "to delete").await;
    let mid = msg["id"].as_str().unwrap().to_string();
    let del_resp = send(
        &app,
        Some("key-a"),
        "DELETE",
        &format!("/openai/v1/threads/{tid}/messages/{mid}"),
        None,
    )
    .await;
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert_eq!(body_value(del_resp).await["deleted"], json!(true));
    expect_error(
        send(
            &app,
            Some("key-a"),
            "DELETE",
            &format!("/openai/v1/threads/{tid}/messages/{mid}"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;

    // Confirm missing message POST did not auto-create the thread.
    assert_eq!(
        send(
            &app,
            Some("key-a"),
            "GET",
            "/openai/v1/threads/thread_does_not_exist",
            None,
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    let del_t = send(
        &app,
        Some("key-a"),
        "DELETE",
        &format!("/openai/v1/threads/{tid}"),
        None,
    )
    .await;
    assert_eq!(del_t.status(), StatusCode::OK);
    let dv = body_value(del_t).await;
    assert_eq!(dv["deleted"], json!(true));
    assert_eq!(dv["object"], "thread.deleted");
    assert_eq!(dv["id"], json!(tid));
    expect_error(
        send(
            &app,
            Some("key-a"),
            "DELETE",
            &format!("/openai/v1/threads/{tid}"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[tokio::test]
async fn invalid_role_content_metadata_and_malformed_json_return_400_envelope() {
    let app = app().await;
    let tid = create_thread(&app, "key-a").await;
    let url = format!("/openai/v1/threads/{tid}/messages");

    for bad in [
        json!({"role": "banana", "content": "hi"}),
        json!({"role": 123, "content": "hi"}),
        json!({"role": "user"}),
        json!({"role": "user", "content": Value::Null}),
        json!({"role": "user", "content": ""}),
        json!({"role": "user", "content": "   \n  "}),
        json!({"role": "user", "content": []}),
        json!({"role": "user", "content": [{"type": "text", "text": {"value": ""}}]}),
        json!({"role": "user", "content": [{"type": "image", "image": {}}]}),
        json!({"role": "user", "content": 42}),
        json!({"role": "user", "content": "ok", "metadata": "bad"}),
    ] {
        expect_error(
            send(&app, Some("key-a"), "POST", &url, Some(bad)).await,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }

    expect_error(
        send(&app, Some("key-a"), "POST", &url, Some(json!([]))).await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    expect_error(
        send_raw(&app, "key-a", "POST", &url, b"{not valid json").await,
        StatusCode::BAD_REQUEST,
    )
    .await;

    // Failed validation leaves thread state unchanged.
    let list = body_value(send(&app, Some("key-a"), "GET", &url, None).await).await;
    assert!(list["data"].as_array().unwrap().is_empty());

    // Valid text-block array and allowed roles succeed.
    let block_msg = body_value(
        send(
            &app,
            Some("key-a"),
            "POST",
            &url,
            Some(json!({
                "role": "user",
                "content": [{"type": "text", "text": {"value": "block text"}}]
            })),
        )
        .await,
    )
    .await;
    assert_eq!(block_msg["content"][0]["text"]["value"], "block text");

    for role in ["system", "assistant", "tool", "user"] {
        assert_eq!(
            send(
                &app,
                Some("key-a"),
                "POST",
                &url,
                Some(json!({"role": role, "content": "valid"})),
            )
            .await
            .status(),
            StatusCode::OK
        );
    }

    // Invalid query values also use JSON envelopes.
    for q in [
        "limit=0",
        "limit=abc",
        "order=sideways",
        "after=msg_missing",
    ] {
        expect_error(
            send(&app, Some("key-a"), "GET", &format!("{url}?{q}"), None).await,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
}

#[tokio::test]
async fn pagination_defaults_desc_limit_cursors_and_ids() {
    let app = app().await;
    let tid = create_thread(&app, "key-a").await;
    let url = format!("/openai/v1/threads/{tid}/messages");

    let mut ids = Vec::new();
    for word in ["first", "second", "third", "fourth", "fifth"] {
        let m = create_message(&app, "key-a", &tid, word).await;
        ids.push(m["id"].as_str().unwrap().to_string());
    }

    let default_list = body_value(send(&app, Some("key-a"), "GET", &url, None).await).await;
    assert_eq!(default_list["object"], "list");
    let d: Vec<&str> = default_list["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(content_text)
        .collect();
    assert_eq!(d, vec!["fifth", "fourth", "third", "second", "first"]);
    assert_eq!(default_list["first_id"], json!(ids[4]));
    assert_eq!(default_list["last_id"], json!(ids[0]));
    assert_eq!(default_list["has_more"], json!(false));

    let l1 =
        body_value(send(&app, Some("key-a"), "GET", &format!("{url}?limit=1"), None).await).await;
    assert_eq!(l1["data"].as_array().unwrap().len(), 1);
    assert_eq!(content_text(&l1["data"][0]), "fifth");
    assert_eq!(l1["has_more"], json!(true));
    assert_eq!(l1["first_id"], json!(l1["data"][0]["id"]));
    assert_eq!(l1["last_id"], json!(l1["data"][0]["id"]));

    let asc = body_value(
        send(
            &app,
            Some("key-a"),
            "GET",
            &format!("{url}?order=asc&limit=2"),
            None,
        )
        .await,
    )
    .await;
    let asc_texts: Vec<&str> = asc["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(content_text)
        .collect();
    assert_eq!(asc_texts, vec!["first", "second"]);
    assert_eq!(asc["first_id"], json!(ids[0]));
    assert_eq!(asc["last_id"], json!(ids[1]));
    assert_eq!(asc["has_more"], json!(true));

    let after = body_value(
        send(
            &app,
            Some("key-a"),
            "GET",
            &format!("{url}?order=asc&limit=2&after={}", ids[1]),
            None,
        )
        .await,
    )
    .await;
    let after_texts: Vec<&str> = after["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(content_text)
        .collect();
    assert_eq!(after_texts, vec!["third", "fourth"]);
    assert_eq!(after["has_more"], json!(true));

    let desc_after = body_value(
        send(
            &app,
            Some("key-a"),
            "GET",
            &format!("{url}?order=desc&limit=2&after={}", ids[4]),
            None,
        )
        .await,
    )
    .await;
    let desc_after_texts: Vec<&str> = desc_after["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(content_text)
        .collect();
    assert_eq!(desc_after_texts, vec!["fourth", "third"]);

    let bounded = body_value(
        send(
            &app,
            Some("key-a"),
            "GET",
            &format!("{url}?order=asc&after={}&before={}", ids[0], ids[4]),
            None,
        )
        .await,
    )
    .await;
    let bounded_texts: Vec<&str> = bounded["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(content_text)
        .collect();
    assert_eq!(bounded_texts, vec!["second", "third", "fourth"]);
    assert_eq!(bounded["has_more"], json!(false));
    assert_eq!(bounded["first_id"], json!(ids[1]));
    assert_eq!(bounded["last_id"], json!(ids[3]));

    // Default page size is 20 and max page size caps at 100.
    for i in 0..120 {
        create_message(&app, "key-a", &tid, &format!("m{i}")).await;
    }
    let default_page = body_value(send(&app, Some("key-a"), "GET", &url, None).await).await;
    assert_eq!(default_page["data"].as_array().unwrap().len(), 20);
    assert_eq!(default_page["has_more"], json!(true));
    let max_page = body_value(
        send(
            &app,
            Some("key-a"),
            "GET",
            &format!("{url}?limit=500"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(max_page["data"].as_array().unwrap().len(), 100);

    // Thread list pagination and owner scoping.
    for _ in 0..3 {
        create_thread(&app, "key-a").await;
    }
    create_thread(&app, "key-b").await;
    let tlist = body_value(
        send(
            &app,
            Some("key-a"),
            "GET",
            "/openai/v1/threads?limit=2&order=desc",
            None,
        )
        .await,
    )
    .await;
    assert_eq!(tlist["data"].as_array().unwrap().len(), 2);
    assert_eq!(tlist["has_more"], json!(true));
    assert_eq!(tlist["first_id"], tlist["data"][0]["id"]);
    assert_eq!(tlist["last_id"], tlist["data"][1]["id"]);
}

#[tokio::test]
async fn size_caps_and_production_message_quota_bounds() {
    let app = app().await;
    let tid = create_thread(&app, "key-a").await;
    let url = format!("/openai/v1/threads/{tid}/messages");

    let oversized = "a".repeat(MAX_MESSAGE_CONTENT_BYTES + 1024);
    let resp = send(
        &app,
        Some("key-a"),
        "POST",
        &url,
        Some(json!({"role": "user", "content": oversized})),
    )
    .await;
    expect_error(resp, StatusCode::PAYLOAD_TOO_LARGE).await;

    let big_meta = "m".repeat(MAX_METADATA_BYTES + 1024);
    let resp = send(
        &app,
        Some("key-a"),
        "POST",
        &url,
        Some(json!({"role": "user", "content": "ok", "metadata": {"big": big_meta}})),
    )
    .await;
    expect_error(resp, StatusCode::PAYLOAD_TOO_LARGE).await;

    assert_eq!(
        body_value(send(&app, Some("key-a"), "GET", &url, None).await).await["data"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Fill a default-cap thread to the exact max message count, then verify cap rejection.
    let fill_app = app_with_limits(ThreadLimits::default()).await;
    let tid2 = create_thread(&fill_app, "key-a").await;
    let url2 = format!("/openai/v1/threads/{tid2}/messages");
    let results = futures::stream::iter(0..MAX_MESSAGES_PER_THREAD)
        .map(|_| {
            let app = fill_app.clone();
            let url = url2.clone();
            async move {
                send(
                    &app,
                    Some("key-a"),
                    "POST",
                    &url,
                    Some(json!({"role": "user", "content": "x"})),
                )
                .await
                .status()
            }
        })
        .buffer_unordered(32)
        .collect::<Vec<_>>()
        .await;
    assert!(results.iter().all(|s| *s == StatusCode::OK));

    expect_error(
        send(
            &fill_app,
            Some("key-a"),
            "POST",
            &url2,
            Some(json!({"role": "user", "content": "one too many"})),
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    let page = body_value(
        send(
            &fill_app,
            Some("key-a"),
            "GET",
            &format!("{url2}?limit=100"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(page["data"].as_array().unwrap().len(), 100);
    assert_eq!(page["has_more"], json!(true));
}

#[tokio::test]
async fn thread_count_and_owner_byte_quotas_are_per_owner() {
    let limits = ThreadLimits {
        max_threads_per_owner: 3,
        max_owner_bytes: 20_000,
        ..ThreadLimits::default()
    };
    let app = app_with_limits(limits).await;

    for _ in 0..3 {
        assert_eq!(
            send(
                &app,
                Some("key-a"),
                "POST",
                "/openai/v1/threads",
                Some(json!({}))
            )
            .await
            .status(),
            StatusCode::OK
        );
    }
    expect_error(
        send(
            &app,
            Some("key-a"),
            "POST",
            "/openai/v1/threads",
            Some(json!({})),
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;

    // User B's quota is independent of user A's full quota.
    let tid_b = create_thread(&app, "key-b").await;
    let url_b = format!("/openai/v1/threads/{tid_b}/messages");
    let mut got_quota_429 = false;
    for _ in 0..50 {
        let status = send(
            &app,
            Some("key-b"),
            "POST",
            &url_b,
            Some(json!({"role": "user", "content": "z".repeat(1500)})),
        )
        .await
        .status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            got_quota_429 = true;
            break;
        }
        assert_eq!(status, StatusCode::OK);
    }
    assert!(got_quota_429, "owner byte quota must reject excess writes");

    // User A threads still readable and writable up to count quota (thread B quota unaffected).
    let a_list = body_value(
        send(
            &app,
            Some("key-a"),
            "GET",
            "/openai/v1/threads?limit=100",
            None,
        )
        .await,
    )
    .await;
    assert_eq!(a_list["data"].as_array().unwrap().len(), 3);
    assert!(
        a_list["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["id"] != tid_b)
    );
}

#[tokio::test]
async fn perf2_concurrent_large_thread_lists_do_not_starve_other_threads() {
    let limits = ThreadLimits {
        max_messages_per_thread: 6000,
        max_owner_bytes: 64 * 1024 * 1024,
        ..ThreadLimits::default()
    };
    let app = app_with_limits(limits).await;

    let big_tid = create_thread(&app, "key-a").await;
    let other_tid = create_thread(&app, "key-a").await;
    let big_url = format!("/openai/v1/threads/{big_tid}/messages");

    futures::stream::iter(0..4000)
        .map(|i| {
            let app = app.clone();
            let url = big_url.clone();
            async move {
                send(
                    &app,
                    Some("key-a"),
                    "POST",
                    &url,
                    Some(json!({"role": "user", "content": format!("msg {i} payload")})),
                )
                .await
                .status()
            }
        })
        .buffer_unordered(64)
        .for_each(|st| async move {
            assert_eq!(st, StatusCode::OK);
        })
        .await;

    let mut handles = Vec::new();
    for _ in 0..16 {
        let app = app.clone();
        let url = format!("{big_url}?limit=100&order=desc");
        handles.push(tokio::spawn(async move {
            for _ in 0..40 {
                let resp = send(&app, Some("key-a"), "GET", &url, None).await;
                assert_eq!(resp.status(), StatusCode::OK);
                let body = body_value(resp).await;
                assert_eq!(body["data"].as_array().unwrap().len(), 100);
            }
        }));
    }

    // Measure unrelated get_thread and create_message latencies during the burst.
    let mut latencies = Vec::new();
    let start = Instant::now();
    for i in 0..60 {
        let t0 = Instant::now();
        assert_eq!(
            send(
                &app,
                Some("key-a"),
                "GET",
                &format!("/openai/v1/threads/{other_tid}"),
                None,
            )
            .await
            .status(),
            StatusCode::OK
        );
        latencies.push(t0.elapsed());

        let t1 = Instant::now();
        assert_eq!(
            send(
                &app,
                Some("key-a"),
                "POST",
                &format!("/openai/v1/threads/{other_tid}/messages"),
                Some(json!({"role": "user", "content": format!("unrelated {i}")})),
            )
            .await
            .status(),
            StatusCode::OK
        );
        latencies.push(t1.elapsed());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for h in handles {
        h.await.unwrap();
    }
    let total = start.elapsed();
    latencies.sort();
    let p99 = latencies[latencies.len() * 99 / 100];
    eprintln!(
        "perf-2 concurrent burst: total={total:?}, unrelated ops p99={p99:?}, max={:?}",
        latencies.last().unwrap()
    );
    assert!(total < Duration::from_secs(30));
    assert!(
        p99 < Duration::from_millis(500),
        "unrelated thread ops starved: p99={p99:?}"
    );

    // O(1)-style lookup correctness after deletions: find a specific mid page item.
    let page = body_value(
        send(
            &app,
            Some("key-a"),
            "GET",
            &format!("{big_url}?limit=10&order=desc"),
            None,
        )
        .await,
    )
    .await;
    let some_mid = page["data"][5]["id"].as_str().unwrap().to_string();
    assert_eq!(
        send(
            &app,
            Some("key-a"),
            "DELETE",
            &format!("/openai/v1/threads/{big_tid}/messages/{some_mid}"),
            None,
        )
        .await
        .status(),
        StatusCode::OK
    );
    let found = body_value(
        send(
            &app,
            Some("key-a"),
            "GET",
            &format!(
                "/openai/v1/threads/{big_tid}/messages/{}",
                page["data"][6]["id"].as_str().unwrap()
            ),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(found["id"], page["data"][6]["id"]);
    expect_error(
        send(
            &app,
            Some("key-a"),
            "GET",
            &format!("/openai/v1/threads/{big_tid}/messages/{some_mid}"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[tokio::test]
async fn libsql_backed_storage_enforces_bola_and_distinct_users() {
    let path = std::env::temp_dir()
        .join(format!("cb-threads-libsql-{}.db", uuid::Uuid::new_v4()))
        .to_string_lossy()
        .to_string();

    let store = LibsqlStorage::new(LibsqlConfig {
        url: path.clone(),
        auth_token: None,
    })
    .await
    .unwrap();

    let db = libsql::Builder::new_local(&path).build().await.unwrap();
    let conn = db.connect().unwrap();
    for (key_id, user_id, raw_key) in [
        ("lk-a", "user-A", "raw-key-libsql-a"),
        ("lk-b", "user-B", "raw-key-libsql-b"),
    ] {
        let hash = hex::encode(Sha256::digest(raw_key.as_bytes()));
        conn.execute(
            "INSERT INTO users (id, email, is_active) VALUES (?1, ?2, TRUE)",
            libsql::params![user_id.to_string(), format!("{key_id}@test.local")],
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO api_keys (id, user_id, key_hash, name, is_active) VALUES (?1, ?2, ?3, 'test', TRUE)",
            libsql::params![key_id.to_string(), user_id.to_string(), hash],
        )
        .await
        .unwrap();
    }

    let app = router(test_state(Arc::new(store), None));
    assert_cross_owner_matrix(&app, "raw-key-libsql-a", "raw-key-libsql-b").await;

    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}
