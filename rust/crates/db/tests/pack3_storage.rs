use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use cowabunga_db::migrations::{migrations, run_migrations};
use cowabunga_db::storage::{KeyQuotaRow, Storage, WebuiCommentRow, WebuiDocRow};
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage, StorageError};
use libsql::TransactionBehavior;

fn unique_suffix() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}-{n}", std::process::id())
}

fn temp_db_path(tag: &str) -> String {
    std::env::temp_dir()
        .join(format!("cb-pack3-{tag}-{}.db", unique_suffix()))
        .to_string_lossy()
        .to_string()
}

fn cleanup_db(path: &str) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

async fn open_libsql(tag: &str) -> (LibsqlStorage, String) {
    let path = temp_db_path(tag);
    let store = LibsqlStorage::new(LibsqlConfig {
        url: path.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    (store, path)
}

fn doc_row(id: &str, user_id: &str) -> WebuiDocRow {
    WebuiDocRow {
        id: id.to_string(),
        user_id: user_id.to_string(),
        name: format!("{id}.txt"),
        chunks_json: "[\"chunk\"]".to_string(),
        chunk_count: 1,
        size_bytes: 5,
        created_at: 1000,
    }
}

#[test]
fn migrations_list_registers_v5_after_v4() {
    let list = migrations();
    assert_eq!(list.len(), 6);
    let versions: Vec<(&str, &str)> = list
        .iter()
        .map(|m| (m.version.as_str(), m.name.as_str()))
        .collect();
    assert_eq!(
        versions,
        vec![
            ("1", "initial_schema"),
            ("2", "reconcile_assistant_table"),
            ("3", "webui_pack2"),
            ("4", "webui_pack3"),
            ("5", "webui_sessions"),
            ("6", "platform_hardening"),
        ]
    );
}

#[tokio::test]
async fn libsql_v4_applies_over_existing_v3_data() {
    let path = temp_db_path("v3-upgrade");
    let all = migrations();

    {
        let db = libsql::Builder::new_local(&path).build().await.unwrap();
        let mut conn = cowabunga_db::libsql::connect_local(&db).unwrap();
        conn.execute(
            "CREATE TABLE IF NOT EXISTS cowabunga_schema_migrations (
                version TEXT PRIMARY KEY,
                applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                name TEXT
            )",
            (),
        )
        .await
        .unwrap();

        for m in all
            .iter()
            .filter(|m| m.version != "4" && m.version != "5" && m.version != "6")
        {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .await
                .unwrap();
            tx.execute_batch(&m.sql).await.unwrap();
            tx.execute(
                "INSERT INTO cowabunga_schema_migrations (version, name) VALUES (?1, ?2)",
                libsql::params![m.version.clone(), m.name.clone()],
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }

        conn.execute(
            "INSERT INTO webui_shares (id, token_hash, user_id, title, payload, created_at, is_active) \
             VALUES ('pre-share', 'pre-hash', 'pre-user', 'Pre Title', '{\"pre\":true}', 12345, 1)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO webui_documents (id, user_id, name, chunks_json, chunk_count, size_bytes, created_at) \
             VALUES ('pre-doc', 'pre-user', 'pre.txt', '[\"a\"]', 1, 1, 999)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO webui_chats (id, user_id, updated_at, payload) \
             VALUES ('pre-chat', 'pre-user', 777, '{\"id\":\"pre-chat\"}')",
            (),
        )
        .await
        .unwrap();

        let applied = run_migrations(&mut conn).await.unwrap();
        assert_eq!(
            applied,
            vec!["4".to_string(), "5".to_string(), "6".to_string()]
        );
        let applied_again = run_migrations(&mut conn).await.unwrap();
        assert!(applied_again.is_empty());

        let mut rows = conn
            .query(
                "SELECT live, thread_id FROM webui_shares WHERE id = 'pre-share'",
                (),
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        assert_eq!(row.get::<i64>(0).unwrap(), 0);
        assert_eq!(row.get::<Option<String>>(1).unwrap(), None);
    }

    {
        let store = LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap();
        let share = store
            .get_active_share_by_token_hash("pre-hash")
            .await
            .unwrap()
            .expect("pre-V4 share still active");
        assert_eq!(share.id, "pre-share");
        assert_eq!(share.user_id, "pre-user");
        assert_eq!(share.title, "Pre Title");
        assert_eq!(share.payload_json, "{\"pre\":true}");
        assert_eq!(share.created_at, 12345);
        assert!(share.is_active);
        assert!(!share.live);
        assert_eq!(share.thread_id, None);

        let docs = store.list_webui_documents("pre-user").await.unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].id, "pre-doc");
        let chats = store
            .sync_webui_chats("pre-user", &[], vec![])
            .await
            .unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].id, "pre-chat");

        store
            .update_share_payload("pre-user", "pre-share", "Updated", "{\"new\":1}")
            .await
            .unwrap();
        let updated = store
            .get_active_share_by_token_hash("pre-hash")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.title, "Updated");
        assert!(!updated.live);
    }

    cleanup_db(&path);
}

#[tokio::test]
async fn libsql_fresh_db_runs_all_migrations_once() {
    let path = temp_db_path("fresh-mig");
    let db = libsql::Builder::new_local(&path).build().await.unwrap();
    let mut conn = cowabunga_db::libsql::connect_local(&db).unwrap();

    let applied = run_migrations(&mut conn).await.unwrap();
    assert_eq!(applied, vec!["1", "2", "3", "4", "5", "6"]);

    let mut rows = conn
        .query(
            "SELECT version, name FROM cowabunga_schema_migrations ORDER BY version ASC",
            (),
        )
        .await
        .unwrap();
    let mut found = Vec::new();
    while let Some(row) = rows.next().await.unwrap() {
        found.push((row.get::<String>(0).unwrap(), row.get::<String>(1).unwrap()));
    }
    assert_eq!(found.len(), 6);
    assert_eq!(found[3], ("4".to_string(), "webui_pack3".to_string()));
    assert_eq!(found[4], ("5".to_string(), "webui_sessions".to_string()));
    assert_eq!(
        found[5],
        ("6".to_string(), "platform_hardening".to_string())
    );

    for table in [
        "webui_kv",
        "webui_doc_embeddings",
        "webui_comments",
        "api_usage_daily",
        "api_key_quotas",
    ] {
        conn.query(&format!("SELECT COUNT(*) FROM {table}"), ())
            .await
            .unwrap();
    }

    drop(conn);
    drop(db);
    cleanup_db(&path);
}

async fn run_kv_checks(store: &dyn Storage) {
    store
        .upsert_webui_kv("u1", "persona", "p1", "{\"v\":1}", 100)
        .await
        .unwrap();
    store
        .upsert_webui_kv("u1", "persona", "p2", "{\"v\":2}", 300)
        .await
        .unwrap();
    store
        .upsert_webui_kv("u1", "persona", "p3", "{\"v\":3}", 200)
        .await
        .unwrap();

    let fetched = store
        .get_webui_kv("u1", "persona", "p1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetched.user_id, "u1");
    assert_eq!(fetched.kind, "persona");
    assert_eq!(fetched.id, "p1");
    assert_eq!(fetched.updated_at, 100);
    assert_eq!(fetched.payload_json, "{\"v\":1}");
    assert!(
        store
            .get_webui_kv("u1", "persona", "missing")
            .await
            .unwrap()
            .is_none()
    );

    store
        .upsert_webui_kv("u1", "persona", "p1", "{\"v\":9}", 500)
        .await
        .unwrap();
    let updated = store
        .get_webui_kv("u1", "persona", "p1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.updated_at, 500);
    assert_eq!(updated.payload_json, "{\"v\":9}");

    let list = store.list_webui_kv("u1", "persona").await.unwrap();
    let ids: Vec<&str> = list.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec!["p1", "p2", "p3"]);

    // Same id under different kind and different user are isolated.
    store
        .upsert_webui_kv("u1", "routing_rule", "p1", "{\"other\":true}", 50)
        .await
        .unwrap();
    store
        .upsert_webui_kv("u2", "persona", "p1", "{\"u2\":true}", 50)
        .await
        .unwrap();
    assert_eq!(store.list_webui_kv("u1", "persona").await.unwrap().len(), 3);
    assert_eq!(
        store
            .list_webui_kv("u1", "routing_rule")
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .get_webui_kv("u2", "persona", "p1")
            .await
            .unwrap()
            .unwrap()
            .payload_json,
        "{\"u2\":true}"
    );
    assert!(
        store
            .get_webui_kv("u2", "persona", "p3")
            .await
            .unwrap()
            .is_none()
    );
    assert!(!store.delete_webui_kv("u2", "persona", "p2").await.unwrap());
    assert!(store.delete_webui_kv("u1", "persona", "p2").await.unwrap());
    assert!(!store.delete_webui_kv("u1", "persona", "p2").await.unwrap());

    // Cross-user listing ordered ASC by updated_at and bounded by limit.
    store
        .upsert_webui_kv("u2", "schedule", "s-late", "{}", 900)
        .await
        .unwrap();
    store
        .upsert_webui_kv("u1", "schedule", "s-early", "{}", 100)
        .await
        .unwrap();
    store
        .upsert_webui_kv("u2", "schedule", "s-mid", "{}", 500)
        .await
        .unwrap();
    store
        .upsert_webui_kv("u1", "other_kind", "o-oldest", "{}", 1)
        .await
        .unwrap();
    let all_sched = store
        .list_kv_by_kind_all_users("schedule", 100)
        .await
        .unwrap();
    let sched_ids: Vec<(&str, &str)> = all_sched
        .iter()
        .map(|r| (r.user_id.as_str(), r.id.as_str()))
        .collect();
    assert_eq!(
        sched_ids,
        vec![("u1", "s-early"), ("u2", "s-mid"), ("u2", "s-late")]
    );
    let limited = store
        .list_kv_by_kind_all_users("schedule", 2)
        .await
        .unwrap();
    assert_eq!(limited.len(), 2);
    assert_eq!(limited[0].id, "s-early");
    assert_eq!(limited[1].id, "s-mid");
    assert!(
        store
            .list_kv_by_kind_all_users("schedule", 0)
            .await
            .unwrap()
            .is_empty()
    );

    // Payload size cap: exactly 4MB allowed, one byte over rejected with Conflict.
    let exact_payload = "x".repeat(4_000_000);
    store
        .upsert_webui_kv("u1", "big_payload", "max", &exact_payload, 1)
        .await
        .unwrap();
    let too_big = "x".repeat(4_000_001);
    assert!(matches!(
        store
            .upsert_webui_kv("u1", "big_payload", "over", &too_big, 1)
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert!(
        store
            .get_webui_kv("u1", "big_payload", "over")
            .await
            .unwrap()
            .is_none()
    );

    // Per-(user, kind) cap of 2000 items applies to NEW ids only.
    for i in 0..2000 {
        store
            .upsert_webui_kv("cap-user", "cap_kind", &format!("item-{i}"), "{}", i as i64)
            .await
            .unwrap();
    }
    assert!(matches!(
        store.upsert_webui_kv("cap-user", "cap_kind", "item-extra", "{}", 9999).await,
        Err(StorageError::Conflict(ref msg)) if msg == "item limit exceeded"
    ));
    // Updating an existing id at the cap is allowed.
    store
        .upsert_webui_kv("cap-user", "cap_kind", "item-0", "{\"updated\":true}", 9999)
        .await
        .unwrap();
    let updated0 = store
        .get_webui_kv("cap-user", "cap_kind", "item-0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated0.payload_json, "{\"updated\":true}");
    assert_eq!(
        store
            .list_webui_kv("cap-user", "cap_kind")
            .await
            .unwrap()
            .len(),
        2000
    );
    // Another kind or another user is not blocked.
    store
        .upsert_webui_kv("cap-user", "cap_kind_2", "item-0", "{}", 1)
        .await
        .unwrap();
    store
        .upsert_webui_kv("other-cap-user", "cap_kind", "item-0", "{}", 1)
        .await
        .unwrap();
}

async fn run_embedding_checks(store: &dyn Storage) {
    assert!(
        store
            .get_doc_embeddings("u1", &[])
            .await
            .unwrap()
            .is_empty()
    );

    store
        .insert_webui_document(doc_row("e-doc1", "u1"))
        .await
        .unwrap();
    store
        .insert_webui_document(doc_row("e-doc2", "u1"))
        .await
        .unwrap();
    store
        .insert_webui_document(doc_row("e-doc-b", "u2"))
        .await
        .unwrap();

    assert!(matches!(
        store
            .save_doc_embeddings("u1", "does-not-exist", "[1.0]")
            .await,
        Err(StorageError::NotFound | StorageError::Conflict(_))
    ));
    assert!(matches!(
        store.save_doc_embeddings("u1", "e-doc-b", "[1.0]").await,
        Err(StorageError::NotFound | StorageError::Conflict(_))
    ));
    assert!(matches!(
        store.save_doc_embeddings("u2", "e-doc1", "[1.0]").await,
        Err(StorageError::NotFound | StorageError::Conflict(_))
    ));

    store
        .save_doc_embeddings("u1", "e-doc1", "[[0.1,0.2]]")
        .await
        .unwrap();
    store
        .save_doc_embeddings("u1", "e-doc2", "[[0.3]]")
        .await
        .unwrap();
    store
        .save_doc_embeddings("u2", "e-doc-b", "[[9.9]]")
        .await
        .unwrap();

    // Upsert replaces embeddings.
    store
        .save_doc_embeddings("u1", "e-doc1", "[[0.5,0.6]]")
        .await
        .unwrap();

    let pairs = store
        .get_doc_embeddings("u1", &["e-doc2".to_string(), "e-doc1".to_string()])
        .await
        .unwrap();
    assert_eq!(
        pairs,
        vec![
            ("e-doc2".to_string(), "[[0.3]]".to_string()),
            ("e-doc1".to_string(), "[[0.5,0.6]]".to_string()),
        ]
    );

    // Cross-user reads never expose another owner's embeddings.
    let cross = store
        .get_doc_embeddings("u2", &["e-doc1".to_string(), "e-doc2".to_string()])
        .await
        .unwrap();
    assert!(cross.is_empty());
    let own = store
        .get_doc_embeddings("u2", &["e-doc-b".to_string(), "e-doc1".to_string()])
        .await
        .unwrap();
    assert_eq!(own, vec![("e-doc-b".to_string(), "[[9.9]]".to_string())]);

    // 12MB cap.
    let over = "a".repeat(12_000_001);
    assert!(matches!(
        store.save_doc_embeddings("u1", "e-doc1", &over).await,
        Err(StorageError::Conflict(_))
    ));

    // Deleting a document cascades to its embeddings only for that owner/doc.
    assert!(!store.delete_webui_document("u2", "e-doc2").await.unwrap());
    assert!(store.delete_webui_document("u1", "e-doc1").await.unwrap());
    let after_delete = store
        .get_doc_embeddings("u1", &["e-doc1".to_string(), "e-doc2".to_string()])
        .await
        .unwrap();
    assert_eq!(
        after_delete,
        vec![("e-doc2".to_string(), "[[0.3]]".to_string())]
    );
}

async fn run_share_and_comment_checks(store: &dyn Storage) {
    store
        .insert_share("u1", "sh-plain", "hash-plain", "Plain", "{\"v\":1}", 100)
        .await
        .unwrap();
    let plain = store
        .get_active_share_by_token_hash("hash-plain")
        .await
        .unwrap()
        .unwrap();
    assert!(!plain.live);
    assert_eq!(plain.thread_id, None);

    store
        .insert_share_full(
            "u1",
            "sh-live",
            "hash-live",
            "Live",
            "{\"v\":1}",
            200,
            true,
            Some("thread-123".to_string()),
        )
        .await
        .unwrap();
    let live = store
        .get_active_share_by_token_hash("hash-live")
        .await
        .unwrap()
        .unwrap();
    assert!(live.live);
    assert_eq!(live.thread_id.as_deref(), Some("thread-123"));

    let listed = store.list_shares("u1").await.unwrap();
    assert_eq!(listed.len(), 2);
    let listed_live = listed.iter().find(|s| s.id == "sh-live").unwrap();
    assert!(listed_live.live);
    assert_eq!(listed_live.thread_id.as_deref(), Some("thread-123"));
    let listed_plain = listed.iter().find(|s| s.id == "sh-plain").unwrap();
    assert!(!listed_plain.live);
    assert_eq!(listed_plain.thread_id, None);

    // Update payload only succeeds for active owned share.
    assert!(
        !store
            .update_share_payload("u2", "sh-live", "Hacked", "{}")
            .await
            .unwrap()
    );
    assert!(
        !store
            .update_share_payload("u1", "missing-share", "No", "{}")
            .await
            .unwrap()
    );
    assert!(
        store
            .update_share_payload("u1", "sh-live", "Live v2", "{\"v\":2}")
            .await
            .unwrap()
    );
    let after = store
        .get_active_share_by_token_hash("hash-live")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.title, "Live v2");
    assert_eq!(after.payload_json, "{\"v\":2}");
    assert!(after.live);
    assert_eq!(after.thread_id.as_deref(), Some("thread-123"));

    assert!(store.revoke_share("u1", "sh-live").await.unwrap());
    assert!(
        !store
            .update_share_payload("u1", "sh-live", "Revoked", "{}")
            .await
            .unwrap()
    );
    assert!(
        store
            .get_active_share_by_token_hash("hash-live")
            .await
            .unwrap()
            .is_none()
    );

    // Comments ordered ASC by created_at and scoped by share_id, capped at 500.
    for (i, ts) in [30i64, 10, 20].iter().enumerate() {
        store
            .insert_webui_comment(WebuiCommentRow {
                id: format!("cmt-init-{i}"),
                share_id: "sh-plain".to_string(),
                author: "Alice".to_string(),
                body: format!("body-{ts}"),
                created_at: *ts,
            })
            .await
            .unwrap();
    }
    store
        .insert_webui_comment(WebuiCommentRow {
            id: "cmt-other-share".to_string(),
            share_id: "sh-other".to_string(),
            author: "Bob".to_string(),
            body: "other".to_string(),
            created_at: 1,
        })
        .await
        .unwrap();
    let comments = store.list_webui_comments("sh-plain").await.unwrap();
    assert_eq!(comments.len(), 3);
    assert_eq!(comments[0].created_at, 10);
    assert_eq!(comments[1].created_at, 20);
    assert_eq!(comments[2].created_at, 30);
    assert_eq!(
        store.list_webui_comments("sh-other").await.unwrap().len(),
        1
    );
    assert!(
        store
            .list_webui_comments("unknown-share")
            .await
            .unwrap()
            .is_empty()
    );

    for i in 0..497 {
        store
            .insert_webui_comment(WebuiCommentRow {
                id: format!("cmt-fill-{i}"),
                share_id: "sh-plain".to_string(),
                author: "Guest".to_string(),
                body: "filler".to_string(),
                created_at: 1000 + i as i64,
            })
            .await
            .unwrap();
    }
    assert_eq!(
        store.list_webui_comments("sh-plain").await.unwrap().len(),
        500
    );
    assert!(matches!(
        store
            .insert_webui_comment(WebuiCommentRow {
                id: "cmt-overflow".to_string(),
                share_id: "sh-plain".to_string(),
                author: "Guest".to_string(),
                body: "overflow".to_string(),
                created_at: 99999,
            })
            .await,
        Err(StorageError::Conflict(_))
    ));
}

async fn run_usage_and_quota_checks(store: &dyn Storage) {
    store
        .record_api_usage_tokens("key-u1", "owner-a", 10, 20)
        .await
        .unwrap();
    store
        .record_api_usage_tokens("key-u1", "owner-a", 5, -7)
        .await
        .unwrap();
    store
        .record_api_usage_tokens("key-u2", "owner-a", 3, 4)
        .await
        .unwrap();
    store
        .record_api_usage_tokens("key-b1", "owner-b", 100, 200)
        .await
        .unwrap();

    let usage_a = store.get_api_usage_today("owner-a").await.unwrap();
    assert_eq!(usage_a.len(), 2);
    let k1 = usage_a.iter().find(|r| r.key_id == "key-u1").unwrap();
    assert_eq!(k1.requests, 2);
    assert_eq!(k1.prompt_tokens, 15);
    assert_eq!(k1.completion_tokens, 20);
    assert_eq!(k1.day.len(), 10);
    assert_eq!(k1.day.as_bytes().get(4), Some(&b'-'));
    assert_eq!(k1.day.as_bytes().get(7), Some(&b'-'));
    let k2 = usage_a.iter().find(|r| r.key_id == "key-u2").unwrap();
    assert_eq!(k2.requests, 1);
    assert_eq!(k2.prompt_tokens, 3);
    assert_eq!(k2.completion_tokens, 4);

    let usage_b = store.get_api_usage_today("owner-b").await.unwrap();
    assert_eq!(usage_b.len(), 1);
    assert_eq!(usage_b[0].key_id, "key-b1");
    assert!(
        store
            .get_api_usage_today("nobody")
            .await
            .unwrap()
            .is_empty()
    );

    // Quotas require key ownership via key_id + user_id.
    store
        .insert_api_key("owner-a", "key-q1", "hash-q1", "q1")
        .await
        .unwrap();
    store
        .insert_api_key("owner-a", "key-q2", "hash-q2", "q2")
        .await
        .unwrap();
    store
        .insert_api_key("owner-b", "key-qb", "hash-qb", "qb")
        .await
        .unwrap();

    assert!(store.get_api_key_quota("key-q1").await.unwrap().is_none());
    assert!(
        !store
            .set_api_key_quota("owner-b", "key-q1", 10, 100)
            .await
            .unwrap()
    );
    assert!(
        !store
            .set_api_key_quota("owner-a", "key-missing", 10, 100)
            .await
            .unwrap()
    );
    assert!(store.get_api_key_quota("key-q1").await.unwrap().is_none());

    assert!(
        store
            .set_api_key_quota("owner-a", "key-q1", -5, 500)
            .await
            .unwrap()
    );
    assert_eq!(
        store.get_api_key_quota("key-q1").await.unwrap(),
        Some(KeyQuotaRow {
            key_id: "key-q1".to_string(),
            daily_requests: 0,
            daily_tokens: 500,
        })
    );
    // Revoked or re-set quota for a key still owned by owner-a updates row.
    assert!(
        store
            .set_api_key_quota("owner-a", "key-q1", 25, -100)
            .await
            .unwrap()
    );
    assert_eq!(
        store.get_api_key_quota("key-q1").await.unwrap(),
        Some(KeyQuotaRow {
            key_id: "key-q1".to_string(),
            daily_requests: 25,
            daily_tokens: 0,
        })
    );
    assert!(
        store
            .set_api_key_quota("owner-a", "key-q2", 0, 0)
            .await
            .unwrap()
    );
    assert!(
        store
            .set_api_key_quota("owner-b", "key-qb", 7, 70)
            .await
            .unwrap()
    );

    let quotas_a = store.list_api_key_quotas("owner-a").await.unwrap();
    assert_eq!(quotas_a.len(), 2);
    assert_eq!(quotas_a[0].key_id, "key-q1");
    assert_eq!(quotas_a[1].key_id, "key-q2");
    let quotas_b = store.list_api_key_quotas("owner-b").await.unwrap();
    assert_eq!(quotas_b.len(), 1);
    assert_eq!(quotas_b[0].key_id, "key-qb");
}

async fn run_full_pack3_contract(store: &dyn Storage) {
    run_kv_checks(store).await;
    run_embedding_checks(store).await;
    run_share_and_comment_checks(store).await;
    run_usage_and_quota_checks(store).await;
}

#[tokio::test]
async fn memory_storage_pack3_contract() {
    run_full_pack3_contract(&MemoryStorage::new()).await;
}

#[tokio::test]
async fn libsql_storage_pack3_contract_and_persistence() {
    let (store, path) = open_libsql("pack3-contract").await;
    run_full_pack3_contract(&store).await;

    // Reopen file to verify durability of KV, live shares, quotas, usage, comments.
    drop(store);
    let reopened = LibsqlStorage::new(LibsqlConfig {
        url: path.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    let kv = reopened
        .get_webui_kv("u1", "persona", "p1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kv.payload_json, "{\"v\":9}");
    let live_share = reopened
        .get_active_share_by_token_hash("hash-plain")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(live_share.title, "Plain");
    assert_eq!(
        reopened
            .list_webui_comments("sh-plain")
            .await
            .unwrap()
            .len(),
        500
    );
    assert_eq!(
        reopened
            .get_api_key_quota("key-q1")
            .await
            .unwrap()
            .unwrap()
            .daily_requests,
        25
    );
    assert_eq!(
        reopened.get_api_usage_today("owner-a").await.unwrap().len(),
        2
    );

    drop(reopened);
    cleanup_db(&path);
}

#[tokio::test]
async fn storage_trait_default_methods_return_unsupported_or_delegate() {
    struct BareStore;

    #[async_trait::async_trait]
    impl Storage for BareStore {
        async fn health_check(&self) -> Result<(), StorageError> {
            Ok(())
        }
        async fn get_api_key(
            &self,
            _key: &str,
        ) -> Result<cowabunga_db::storage::ApiKeyRecord, StorageError> {
            Err(StorageError::NotFound)
        }
        async fn record_api_key_usage(&self, _key_id: &str) -> Result<(), StorageError> {
            Ok(())
        }
        async fn insert_share(
            &self,
            _user_id: &str,
            _id: &str,
            _token_hash: &str,
            _title: &str,
            _payload_json: &str,
            _created_at_ms: i64,
        ) -> Result<(), StorageError> {
            Ok(())
        }
    }

    let bare = BareStore;
    let err = bare
        .upsert_webui_kv("u", "k", "i", "{}", 1)
        .await
        .unwrap_err();
    assert!(
        matches!(err, StorageError::Database(ref m) if m == "upsert_webui_kv not supported by storage backend")
    );
    assert!(matches!(
        bare.get_doc_embeddings("u", &["a".into()]).await,
        Err(StorageError::Database(_))
    ));
    // Default insert_share_full delegates to insert_share.
    bare.insert_share_full("u", "id", "h", "t", "{}", 1, true, Some("t".into()))
        .await
        .unwrap();
}
