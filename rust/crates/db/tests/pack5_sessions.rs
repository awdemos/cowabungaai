use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use cowabunga_db::migrations::{migrations, run_migrations};
use cowabunga_db::storage::{ApiKeyRecord, Storage, WebuiDocRow, WebuiSessionRow};
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage, StorageError};
use libsql::TransactionBehavior;

const NOW: i64 = 1_000_000;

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
        .join(format!("cb-pack5-{tag}-{}.db", unique_suffix()))
        .to_string_lossy()
        .to_string()
}

fn cleanup_db(path: &str) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

fn hash_hex(n: u64) -> String {
    format!("{n:064x}")
}

fn session(token_hash: &str, user_id: &str, created_at: i64, expires_at: i64) -> WebuiSessionRow {
    WebuiSessionRow {
        token_hash: token_hash.to_string(),
        user_id: user_id.to_string(),
        api_key: format!("cb-key-{token_hash}"),
        api_key_id: format!("key-{token_hash}"),
        revoke_on_logout: false,
        expires_at,
        created_at,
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

#[test]
fn migrations_list_registers_v5_after_v4() {
    let list = migrations();
    assert_eq!(list.len(), 6);
    assert_eq!(list[4].version, "5");
    assert_eq!(list[4].name, "webui_sessions");
    assert_eq!(list[5].version, "6");
    assert_eq!(list[5].name, "platform_hardening");
}

#[tokio::test]
async fn v5_applies_on_fresh_db_and_creates_indexes() {
    let path = temp_db_path("fresh-v5");
    {
        let db = libsql::Builder::new_local(&path).build().await.unwrap();
        let mut conn = cowabunga_db::libsql::connect_local(&db).unwrap();

        let applied = run_migrations(&mut conn).await.unwrap();
        assert_eq!(applied, vec!["1", "2", "3", "4", "5", "6"]);
        let again = run_migrations(&mut conn).await.unwrap();
        assert!(again.is_empty());

        let mut rows = conn
            .query(
                "SELECT version, name FROM cowabunga_schema_migrations WHERE version = '5'",
                (),
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().expect("version 5 recorded");
        assert_eq!(row.get::<String>(0).unwrap(), "5");
        assert_eq!(row.get::<String>(1).unwrap(), "webui_sessions");
        drop(rows);

        for name in [
            "webui_sessions",
            "idx_webui_sessions_user",
            "idx_webui_sessions_expires",
        ] {
            let mut r = conn
                .query(
                    "SELECT type FROM sqlite_master WHERE name = ?1",
                    [name.to_string()],
                )
                .await
                .unwrap();
            let obj_type = r
                .next()
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("missing sqlite object {name}"))
                .get::<String>(0)
                .unwrap();
            drop(r);
            let expected_type = if name.starts_with("idx_") {
                "index"
            } else {
                "table"
            };
            assert_eq!(obj_type, expected_type);
        }

        drop(conn);
        drop(db);
    }
    cleanup_db(&path);
}

#[tokio::test]
async fn v5_applies_over_populated_v1_to_v4_data_and_preserves_it() {
    let path = temp_db_path("upgrade-v1-v4");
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

        for m in all.iter().filter(|m| m.version != "5" && m.version != "6") {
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
            "INSERT INTO users (id, email, is_active, is_admin) VALUES ('legacy-admin', 'legacy@example.com', TRUE, TRUE)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO users (id, email, is_active, is_admin) VALUES ('legacy-user', 'legacy-user@example.com', TRUE, FALSE)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO api_keys (id, user_id, key_hash, name, is_active) VALUES ('key-legacy', 'legacy-admin', 'legacyhash', 'legacy-key', TRUE)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO webui_chats (id, user_id, updated_at, payload) VALUES ('c1', 'legacy-admin', 500, '{\"a\":1}')",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO webui_shares (id, token_hash, user_id, title, payload, created_at, is_active) VALUES ('s1', 'sharehash1', 'legacy-admin', 'T', '{}', 600, 1)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO webui_documents (id, user_id, name, chunks_json, chunk_count, size_bytes, created_at) VALUES ('d1', 'legacy-admin', 'd.txt', '[\"x\"]', 1, 1, 700)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO webui_kv (user_id, kind, id, updated_at, payload) VALUES ('legacy-admin', 'persona', 'p1', 800, '{\"name\":\"p\"}')",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO webui_comments (id, share_id, author, body, created_at) VALUES ('cm1', 's1', 'bob', 'hi', 900)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO api_key_quotas (key_id, owner_user_id, daily_requests, daily_tokens) VALUES ('key-legacy', 'legacy-admin', 10, 1000)",
            (),
        )
        .await
        .unwrap();

        let applied = run_migrations(&mut conn).await.unwrap();
        assert_eq!(applied, vec!["5".to_string(), "6".to_string()]);
        assert!(run_migrations(&mut conn).await.unwrap().is_empty());

        drop(conn);
        drop(db);
    }

    {
        let store = LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap();

        assert!(store.is_admin_user("legacy-admin").await.unwrap());
        assert!(!store.is_admin_user("legacy-user").await.unwrap());
        assert_eq!(store.list_api_keys("legacy-admin").await.unwrap().len(), 1);
        assert_eq!(
            store
                .sync_webui_chats("legacy-admin", &[], vec![])
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(store.list_shares("legacy-admin").await.unwrap().len(), 1);
        assert_eq!(
            store
                .list_webui_documents("legacy-admin")
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .list_webui_kv("legacy-admin", "persona")
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(store.list_webui_comments("s1").await.unwrap().len(), 1);
        assert_eq!(
            store
                .get_api_key_quota("key-legacy")
                .await
                .unwrap()
                .unwrap()
                .daily_tokens,
            1000
        );

        let row = session(&hash_hex(42), "legacy-admin", NOW, NOW + 10_000);
        store.put_webui_session(row.clone(), NOW).await.unwrap();
        assert_eq!(
            store.get_webui_session(&row.token_hash, NOW).await.unwrap(),
            Some(row)
        );
    }

    cleanup_db(&path);
}

async fn run_session_basic_contract(store: &dyn Storage) {
    let t1 = hash_hex(1);
    let row = WebuiSessionRow {
        token_hash: t1.clone(),
        user_id: "user-a".to_string(),
        api_key: "cb-secret-key-a".to_string(),
        api_key_id: "key-a".to_string(),
        revoke_on_logout: true,
        expires_at: NOW + 60_000,
        created_at: NOW,
    };
    store.put_webui_session(row.clone(), NOW).await.unwrap();
    assert_eq!(
        store.get_webui_session(&t1, NOW).await.unwrap(),
        Some(row.clone())
    );
    assert_eq!(
        store.get_webui_session(&t1, NOW + 59_999).await.unwrap(),
        Some(row.clone())
    );

    // Upsert replaces fields for same token_hash.
    let mut updated = row.clone();
    updated.api_key = "cb-rotated-key".to_string();
    updated.api_key_id = "key-b".to_string();
    updated.revoke_on_logout = false;
    updated.created_at = NOW + 10;
    updated.expires_at = NOW + 120_000;
    store.put_webui_session(updated.clone(), NOW).await.unwrap();
    assert_eq!(
        store.get_webui_session(&t1, NOW).await.unwrap(),
        Some(updated.clone())
    );

    // Invalid token hashes rejected and do not clobber rows.
    for bad in [
        "".to_string(),
        "a".repeat(31),
        "a".repeat(129),
        "z".repeat(64),
        "g".repeat(64),
        " ".repeat(64),
    ] {
        let bad_row = session(&bad, "user-a", NOW, NOW + 50_000);
        assert!(matches!(
            store.put_webui_session(bad_row, NOW).await,
            Err(StorageError::Conflict(_))
        ));
    }

    // Uppercase hex accepted (len 32..128).
    let upper = "ABCDEF0123456789".repeat(4);
    store
        .put_webui_session(session(&upper, "user-a", NOW, NOW + 50_000), NOW)
        .await
        .unwrap();
    assert!(
        store
            .get_webui_session(&upper, NOW)
            .await
            .unwrap()
            .is_some()
    );

    // Expired-at-put sessions rejected.
    for exp in [NOW, NOW - 1] {
        assert!(matches!(
            store
                .put_webui_session(session(&hash_hex(77), "user-a", NOW, exp), NOW)
                .await,
            Err(StorageError::Conflict(_))
        ));
    }

    // Expiry boundary and lazy physical deletion.
    let exp_hash = hash_hex(100);
    store
        .put_webui_session(session(&exp_hash, "user-a", NOW, NOW + 500), NOW)
        .await
        .unwrap();
    assert!(
        store
            .get_webui_session(&exp_hash, NOW + 499)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .get_webui_session(&exp_hash, NOW + 500)
            .await
            .unwrap()
            .is_none()
    );
    // Row was deleted, so querying at an earlier timestamp no longer finds it.
    assert!(
        store
            .get_webui_session(&exp_hash, NOW)
            .await
            .unwrap()
            .is_none()
    );

    // put_webui_session deletes other expired rows for all users in same transaction.
    let dead_a = hash_hex(201);
    let dead_b = hash_hex(202);
    let keep_c = hash_hex(203);
    let fresh_d = hash_hex(204);
    store
        .put_webui_session(session(&dead_a, "user-a", NOW, NOW + 100), NOW)
        .await
        .unwrap();
    store
        .put_webui_session(session(&dead_b, "user-b", NOW, NOW + 200), NOW)
        .await
        .unwrap();
    store
        .put_webui_session(session(&keep_c, "user-b", NOW, NOW + 5000), NOW)
        .await
        .unwrap();
    store
        .put_webui_session(
            session(&fresh_d, "user-c", NOW + 300, NOW + 9000),
            NOW + 300,
        )
        .await
        .unwrap();
    assert!(store.get_webui_session(&dead_a, 1).await.unwrap().is_none());
    assert!(store.get_webui_session(&dead_b, 1).await.unwrap().is_none());
    assert!(
        store
            .get_webui_session(&keep_c, NOW + 300)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .get_webui_session(&fresh_d, NOW + 300)
            .await
            .unwrap()
            .is_some()
    );

    // Cross-user isolation: lookup/delete only ever match the exact token_hash.
    let other = session(&hash_hex(301), "user-other", NOW, NOW + 9000);
    store.put_webui_session(other.clone(), NOW).await.unwrap();
    assert_eq!(
        store.get_webui_session(&hash_hex(302), NOW).await.unwrap(),
        None
    );
    assert_eq!(
        store.delete_webui_session(&hash_hex(302)).await.unwrap(),
        None
    );
    assert_eq!(
        store
            .get_webui_session(&other.token_hash, NOW)
            .await
            .unwrap(),
        Some(other)
    );

    // Delete returns removed row once then None.
    assert_eq!(
        store.delete_webui_session(&t1).await.unwrap(),
        Some(updated)
    );
    assert_eq!(store.delete_webui_session(&t1).await.unwrap(), None);
    assert_eq!(store.get_webui_session(&t1, NOW).await.unwrap(), None);
}

async fn run_cap_contract(store: &dyn Storage) {
    let cap_user = "cap-user-a";
    let other_user = "cap-user-b";
    for i in 0..505u64 {
        store
            .put_webui_session(
                session(
                    &hash_hex(10_000 + i),
                    cap_user,
                    1_000 + i as i64,
                    NOW + 50_000,
                ),
                NOW,
            )
            .await
            .unwrap();
    }
    for i in 0..505u64 {
        store
            .put_webui_session(
                session(
                    &hash_hex(50_000 + i),
                    other_user,
                    2_000 + i as i64,
                    NOW + 50_000,
                ),
                NOW,
            )
            .await
            .unwrap();
    }

    for i in 0..5u64 {
        assert!(
            store
                .get_webui_session(&hash_hex(10_000 + i), NOW)
                .await
                .unwrap()
                .is_none(),
            "oldest session {i} should be pruned"
        );
        assert!(
            store
                .get_webui_session(&hash_hex(50_000 + i), NOW)
                .await
                .unwrap()
                .is_none(),
            "other user oldest session {i} should be pruned independently"
        );
    }
    for i in 5..505u64 {
        assert!(
            store
                .get_webui_session(&hash_hex(10_000 + i), NOW)
                .await
                .unwrap()
                .is_some(),
            "newer session {i} should survive"
        );
        assert!(
            store
                .get_webui_session(&hash_hex(50_000 + i), NOW)
                .await
                .unwrap()
                .is_some(),
            "other user newer session {i} should survive"
        );
    }

    // Tie-break on equal created_at: higher token_hash wins.
    let tie_user = "tie-user";
    for i in 1..=500u64 {
        store
            .put_webui_session(session(&hash_hex(i), tie_user, 9_000, NOW + 50_000), NOW)
            .await
            .unwrap();
    }
    store
        .put_webui_session(session(&hash_hex(999), tie_user, 9_000, NOW + 50_000), NOW)
        .await
        .unwrap();
    assert!(
        store
            .get_webui_session(&hash_hex(1), NOW)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .get_webui_session(&hash_hex(2), NOW)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .get_webui_session(&hash_hex(999), NOW)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .get_webui_session(&hash_hex(500), NOW)
            .await
            .unwrap()
            .is_some()
    );
}

async fn run_concurrent_atomic_delete_contract(store: Arc<dyn Storage>) {
    let target = hash_hex(777_777);
    let row = session(&target, "race-user", NOW, NOW + 60_000);
    store.put_webui_session(row.clone(), NOW).await.unwrap();

    let mut handles = Vec::new();
    for _ in 0..8 {
        let st = store.clone();
        let tok = target.clone();
        handles.push(tokio::spawn(
            async move { st.delete_webui_session(&tok).await },
        ));
    }
    let mut wins = Vec::new();
    for h in handles {
        match h.await.unwrap() {
            Ok(Some(r)) => wins.push(r),
            Ok(None) => {}
            Err(e) => panic!("delete returned error: {e}"),
        }
    }
    assert_eq!(wins, vec![row], "exactly one concurrent delete must win");
    assert!(
        store
            .get_webui_session(&target, NOW)
            .await
            .unwrap()
            .is_none()
    );
}

async fn run_user_admin_contract(store: &dyn Storage) {
    assert!(!store.is_admin_user("missing-user").await.unwrap());

    // Insert non-admin, elevate, then non-admin never demotes.
    store
        .ensure_user("user.one_2-x", Some("  Alice@Example.com  "), false)
        .await
        .unwrap();
    assert!(!store.is_admin_user("user.one_2-x").await.unwrap());

    store
        .ensure_user("user.one_2-x", Some("other@example.com"), true)
        .await
        .unwrap();
    assert!(store.is_admin_user("user.one_2-x").await.unwrap());

    store
        .ensure_user("user.one_2-x", None, false)
        .await
        .unwrap();
    assert!(store.is_admin_user("user.one_2-x").await.unwrap());

    // insert_api_key preserves admin and creates non-admin users for new users.
    store
        .insert_api_key("user.one_2-x", "key-admin-1", "hash-admin-1", "k1")
        .await
        .unwrap();
    assert!(store.is_admin_user("user.one_2-x").await.unwrap());

    store
        .insert_api_key("key-only-user", "key-plain-1", "hash-plain-1", "k1")
        .await
        .unwrap();
    assert!(!store.is_admin_user("key-only-user").await.unwrap());
    store
        .ensure_user("key-only-user", None, true)
        .await
        .unwrap();
    assert!(store.is_admin_user("key-only-user").await.unwrap());
    store
        .insert_api_key("key-only-user", "key-plain-2", "hash-plain-2", "k2")
        .await
        .unwrap();
    assert!(store.is_admin_user("key-only-user").await.unwrap());

    // Email collision with a different user falls back to synthetic email without error.
    store
        .ensure_user("collision-a", Some("shared@example.com"), false)
        .await
        .unwrap();
    store
        .ensure_user("collision-b", Some("shared@example.com"), true)
        .await
        .unwrap();
    assert!(!store.is_admin_user("collision-a").await.unwrap());
    assert!(store.is_admin_user("collision-b").await.unwrap());

    // Invalid and oversized inputs.
    for bad_id in [
        "".to_string(),
        "a".repeat(121),
        "user id".to_string(),
        "user/id".to_string(),
        "user@id".to_string(),
        "user\nid".to_string(),
        "user\u{1}id".to_string(),
        "\u{fc}ser".to_string(),
    ] {
        assert!(matches!(
            store
                .ensure_user(&bad_id, Some("ok@example.com"), true)
                .await,
            Err(StorageError::Conflict(_))
        ));
        assert!(!store.is_admin_user(&bad_id).await.unwrap());
    }
    // Exact boundary 120 chars allowed.
    let max_id = "a".repeat(120);
    store
        .ensure_user(&max_id, Some("boundary@example.com"), true)
        .await
        .unwrap();
    assert!(store.is_admin_user(&max_id).await.unwrap());
}

async fn libsql_user_email(db_path: &str, user_id: &str) -> (String, i64, i64) {
    let db = libsql::Builder::new_local(db_path).build().await.unwrap();
    let conn = db.connect().unwrap();
    let mut rows = conn
        .query(
            "SELECT email, is_active, is_admin FROM users WHERE id = ?1",
            [user_id.to_string()],
        )
        .await
        .unwrap();
    let row = rows.next().await.unwrap().expect("user row exists");
    let out = (
        row.get::<String>(0).unwrap(),
        row.get::<i64>(1).unwrap(),
        row.get::<i64>(2).unwrap(),
    );
    drop(rows);
    drop(conn);
    drop(db);
    out
}

#[tokio::test]
async fn memory_session_and_user_contracts() {
    let store = MemoryStorage::new();
    run_session_basic_contract(&store).await;
    run_cap_contract(&store).await;
    run_concurrent_atomic_delete_contract(Arc::new(store.clone())).await;
    run_user_admin_contract(&store).await;

    let doc = WebuiDocRow {
        id: "doc-unaffected".to_string(),
        user_id: "user.one_2-x".to_string(),
        name: "d.txt".to_string(),
        chunks_json: "[]".to_string(),
        chunk_count: 0,
        size_bytes: 0,
        created_at: 1,
    };
    store.insert_webui_document(doc).await.unwrap();
    assert!(
        store
            .delete_webui_document("user.one_2-x", "doc-unaffected")
            .await
            .unwrap()
    );
    assert!(store.is_admin_user("user.one_2-x").await.unwrap());
}

#[tokio::test]
async fn libsql_session_and_user_contracts_and_reopen_persistence() {
    let (store, path) = open_libsql("session-contract").await;
    run_session_basic_contract(&store).await;
    run_user_admin_contract(&store).await;

    // Verify exact SQL email/collision/cleaning/reactivation semantics on libsql.
    assert_eq!(
        libsql_user_email(&path, "user.one_2-x").await,
        ("Alice@Example.com".to_string(), 1, 1)
    );
    assert_eq!(
        libsql_user_email(&path, "key-only-user").await.0,
        "key-only-user@api-keys.cowabungaai.local".to_string()
    );
    assert_eq!(
        libsql_user_email(&path, "collision-a").await.0,
        "shared@example.com".to_string()
    );
    assert_eq!(
        libsql_user_email(&path, "collision-b").await.0,
        "collision-b@users.cowabunga.local".to_string()
    );
    store
        .ensure_user("email-clean", Some("   clean@example.com  "), false)
        .await
        .unwrap();
    assert_eq!(
        libsql_user_email(&path, "email-clean").await.0,
        "clean@example.com"
    );
    // Existing email is never overwritten on conflict.
    store
        .ensure_user("email-clean", Some("changed@example.com"), false)
        .await
        .unwrap();
    assert_eq!(
        libsql_user_email(&path, "email-clean").await.0,
        "clean@example.com"
    );
    for bad_email in ["no-at-sign", "", "   ", "a\nb@example.com"] {
        let uid = format!("bademail-{}", bad_email.len());
        store
            .ensure_user(&uid, Some(bad_email), false)
            .await
            .unwrap();
        assert_eq!(
            libsql_user_email(&path, &uid).await.0,
            format!("{uid}@users.cowabunga.local")
        );
    }
    // Deactivated user is reactivated on ensure_user, admin bit kept.
    {
        let db = libsql::Builder::new_local(&path).build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute(
            "UPDATE users SET is_active = FALSE, is_admin = TRUE WHERE id = 'email-clean'",
            (),
        )
        .await
        .unwrap();
        drop(conn);
        drop(db);
    }
    store.ensure_user("email-clean", None, false).await.unwrap();
    assert_eq!(libsql_user_email(&path, "email-clean").await.1, 1);
    assert_eq!(libsql_user_email(&path, "email-clean").await.2, 1);

    // Concurrent atomic delete on libsql with independent connections.
    run_concurrent_atomic_delete_contract(Arc::new(store.clone())).await;

    // Persist sessions across close/reopen, and run cap prune on reopened DB.
    let persist_row = WebuiSessionRow {
        token_hash: hash_hex(999_001),
        user_id: "persist-user".to_string(),
        api_key: "cb-persist-key".to_string(),
        api_key_id: "key-persist".to_string(),
        revoke_on_logout: true,
        expires_at: NOW + 10_000_000,
        created_at: NOW + 123,
    };
    store
        .put_webui_session(persist_row.clone(), NOW)
        .await
        .unwrap();
    drop(store);

    {
        let reopened = LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap();
        assert_eq!(
            reopened
                .get_webui_session(&persist_row.token_hash, NOW)
                .await
                .unwrap(),
            Some(persist_row.clone())
        );
        assert!(reopened.is_admin_user("user.one_2-x").await.unwrap());
        assert!(!reopened.is_admin_user("collision-a").await.unwrap());
        assert!(reopened.is_admin_user("collision-b").await.unwrap());

        // Expired persisted row is lazily deleted and stays gone after reopen.
        assert!(
            reopened
                .get_webui_session(&persist_row.token_hash, persist_row.expires_at)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            reopened
                .get_webui_session(&persist_row.token_hash, NOW)
                .await
                .unwrap()
                .is_none()
        );

        drop(reopened);
    }

    {
        let reopened_cap = LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap();
        run_cap_contract(&reopened_cap).await;
    }

    cleanup_db(&path);
}

struct MinimalStorage;

#[async_trait::async_trait]
impl Storage for MinimalStorage {
    async fn health_check(&self) -> Result<(), StorageError> {
        Ok(())
    }

    async fn get_api_key(&self, _key: &str) -> Result<ApiKeyRecord, StorageError> {
        Err(StorageError::NotFound)
    }

    async fn record_api_key_usage(&self, _key_id: &str) -> Result<(), StorageError> {
        Ok(())
    }
}

#[tokio::test]
async fn default_trait_bodies_fail_closed_for_custom_storage_impls() {
    let store = MinimalStorage;
    assert_eq!(store.is_admin_user("anyone").await.unwrap(), false);

    let err = store
        .put_webui_session(session(&hash_hex(5), "u", NOW, NOW + 1000), NOW)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("put_webui_session not supported by storage backend")
    );

    assert!(matches!(
        store.get_webui_session(&hash_hex(5), NOW).await,
        Err(StorageError::Database(ref m)) if m.contains("get_webui_session not supported by storage backend")
    ));
    assert!(matches!(
        store.delete_webui_session(&hash_hex(5)).await,
        Err(StorageError::Database(ref m)) if m.contains("delete_webui_session not supported by storage backend")
    ));
    assert!(matches!(
        store.ensure_user("u", None, false).await,
        Err(StorageError::Database(ref m)) if m.contains("ensure_user not supported by storage backend")
    ));
}
