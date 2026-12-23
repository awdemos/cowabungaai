use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use cowabunga_db::migrations::{migrations, run_migrations};
use cowabunga_db::storage::{
    ApiKeyRecord, ApiKeySummary, ApiRequestMetricRow, ApiRunRow, KeyPolicy,
    MAX_ACTIVE_KEYS_PER_USER, Storage, WebauthnCredentialRow, WorkspaceRow,
};
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage, StorageError};
use libsql::TransactionBehavior;
use sha2::Digest;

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
        .join(format!("cb-pack6-{tag}-{}.db", unique_suffix()))
        .to_string_lossy()
        .to_string()
}

fn cleanup_db(path: &str) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

fn sha256_hex(raw: &str) -> String {
    hex::encode(sha2::Sha256::digest(raw.as_bytes()))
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

fn policy(scopes: &[&str], models: &[&str], cidrs: &[&str], workspace: Option<&str>) -> KeyPolicy {
    KeyPolicy {
        scopes: scopes.iter().map(|s| s.to_string()).collect(),
        allowed_models: models.iter().map(|s| s.to_string()).collect(),
        allowed_cidrs: cidrs.iter().map(|s| s.to_string()).collect(),
        workspace_id: workspace.map(str::to_string),
    }
}

fn find_summary<'a>(summaries: &'a [ApiKeySummary], id: &str) -> &'a ApiKeySummary {
    summaries
        .iter()
        .find(|s| s.id == id)
        .unwrap_or_else(|| panic!("missing summary for {id}"))
}

fn assert_record_policy(rec: &ApiKeyRecord, expected: &KeyPolicy) {
    assert_eq!(rec.scopes, expected.scopes);
    assert_eq!(rec.allowed_models, expected.allowed_models);
    assert_eq!(rec.allowed_cidrs, expected.allowed_cidrs);
    assert_eq!(rec.workspace_id, expected.workspace_id);
}

fn assert_summary_policy(summary: &ApiKeySummary, expected: &KeyPolicy) {
    assert_eq!(summary.scopes, expected.scopes);
    assert_eq!(summary.allowed_models, expected.allowed_models);
    assert_eq!(summary.allowed_cidrs, expected.allowed_cidrs);
    assert_eq!(summary.workspace_id, expected.workspace_id);
}

async fn run_key_policy_checks(store: &dyn Storage) {
    let p1 = policy(
        &["chat:write", "chat:read"],
        &["model-a", "model-b"],
        &["10.0.0.0/8"],
        Some("ws-key-1"),
    );
    store
        .insert_api_key_with_policy(
            "pol-owner",
            "key-pol-1",
            &sha256_hex("secret-pol-1"),
            "polkey",
            &p1,
        )
        .await
        .unwrap();

    let rec = store.get_api_key("secret-pol-1").await.unwrap();
    assert_eq!(rec.id, "key-pol-1");
    assert_eq!(rec.user_id, "pol-owner");
    assert_eq!(rec.name, "polkey");
    assert_record_policy(&rec, &p1);

    let summaries = store.list_api_keys("pol-owner").await.unwrap();
    assert_summary_policy(find_summary(&summaries, "key-pol-1"), &p1);

    store
        .insert_api_key(
            "pol-owner",
            "key-plain",
            &sha256_hex("secret-plain"),
            "plain",
        )
        .await
        .unwrap();
    let plain_rec = store.get_api_key("secret-plain").await.unwrap();
    assert_record_policy(&plain_rec, &KeyPolicy::default());
    let summaries = store.list_api_keys("pol-owner").await.unwrap();
    assert_summary_policy(find_summary(&summaries, "key-plain"), &KeyPolicy::default());

    let p_other = policy(
        &["admin"],
        &["m-other"],
        &["192.168.1.0/24"],
        Some("ws-other"),
    );
    let non_owner_updated = store
        .update_api_key_policy("someone-else", "key-pol-1", &p_other)
        .await
        .unwrap();
    assert!(!non_owner_updated);
    assert_record_policy(&store.get_api_key("secret-pol-1").await.unwrap(), &p1);

    let p2 = policy(&[], &["model-c"], &[], None);
    let owner_updated = store
        .update_api_key_policy("pol-owner", "key-pol-1", &p2)
        .await
        .unwrap();
    assert!(owner_updated);
    assert_record_policy(&store.get_api_key("secret-pol-1").await.unwrap(), &p2);
    let summaries = store.list_api_keys("pol-owner").await.unwrap();
    assert_summary_policy(find_summary(&summaries, "key-pol-1"), &p2);

    let mut too_many = Vec::new();
    for i in 0..65 {
        too_many.push(format!("scope-{i}"));
    }
    let invalid_policies = vec![
        KeyPolicy {
            scopes: too_many,
            ..KeyPolicy::default()
        },
        policy(&[""], &[], &[], None),
        policy(&[&"x".repeat(129)], &[], &[], None),
        policy(&["bad\nscope"], &[], &[], None),
        policy(&["ok"], &[], &[], Some("bad id")),
        policy(&["ok"], &[], &[], Some("with.dot")),
        policy(&["ok"], &[], &[], Some("")),
        KeyPolicy {
            allowed_cidrs: vec!["a".to_string(); 65],
            ..KeyPolicy::default()
        },
    ];
    for (idx, bad) in invalid_policies.iter().enumerate() {
        let res = store
            .insert_api_key_with_policy(
                "pol-owner",
                &format!("key-bad-{idx}"),
                &format!("hash-bad-{idx}"),
                "bad",
                bad,
            )
            .await;
        assert!(
            matches!(res, Err(StorageError::Conflict(_))),
            "expected conflict for {bad:?}"
        );
        let upd = store
            .update_api_key_policy("pol-owner", "key-pol-1", bad)
            .await;
        assert!(matches!(upd, Err(StorageError::Conflict(_))));
    }
    assert_record_policy(&store.get_api_key("secret-pol-1").await.unwrap(), &p2);

    for i in 0..MAX_ACTIVE_KEYS_PER_USER {
        store
            .insert_api_key(
                "cap-key-user",
                &format!("cap-key-{i}"),
                &format!("cap-hash-{i}"),
                "cap",
            )
            .await
            .unwrap();
    }
    let over_cap = store
        .insert_api_key("cap-key-user", "cap-key-over", "cap-hash-over", "over")
        .await;
    assert!(matches!(over_cap, Err(StorageError::Conflict(ref m)) if m.contains("50")));
}

async fn run_workspace_checks(store: &dyn Storage) {
    store
        .create_workspace("ws-alpha", "Alpha Team", "ws-owner", 1_000)
        .await
        .unwrap();
    let ws = store.get_workspace("ws-alpha").await.unwrap().unwrap();
    assert_eq!(
        ws,
        WorkspaceRow {
            id: "ws-alpha".to_string(),
            name: "Alpha Team".to_string(),
            owner_user_id: "ws-owner".to_string(),
            created_at: 1_000,
        }
    );

    let dup = store
        .create_workspace("ws-alpha", "Duplicate", "ws-owner", 1_001)
        .await;
    assert!(matches!(dup, Err(StorageError::Conflict(_))));

    store
        .create_workspace("ws-beta", "Beta Team", "other-lead", 1_002)
        .await
        .unwrap();

    store
        .add_workspace_member("ws-alpha", "user-b", "member", 1_010)
        .await
        .unwrap();
    store
        .add_workspace_member("ws-alpha", "user-c", "admin", 1_020)
        .await
        .unwrap();
    store
        .add_workspace_member("ws-alpha", "ws-owner", "member", 1_030)
        .await
        .unwrap();

    let members = store.list_workspace_members("ws-alpha").await.unwrap();
    assert_eq!(members.len(), 3);
    assert_eq!(members[0].user_id, "ws-owner");
    assert_eq!(members[0].role, "owner");
    assert_eq!(members[1].user_id, "user-b");
    assert_eq!(members[1].role, "member");
    assert_eq!(members[2].user_id, "user-c");
    assert_eq!(members[2].role, "admin");

    assert!(matches!(
        store
            .add_workspace_member("ws-alpha", "user-x", "owner", 1_040)
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        store
            .add_workspace_member("ws-alpha", "user-x", "superuser", 1_040)
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        store
            .add_workspace_member("ws-missing", "user-x", "member", 1_040)
            .await,
        Err(StorageError::NotFound)
    ));

    assert!(
        store
            .is_workspace_member("ws-alpha", "user-b")
            .await
            .unwrap()
    );
    assert!(
        store
            .is_workspace_member("ws-alpha", "ws-owner")
            .await
            .unwrap()
    );
    assert!(
        !store
            .is_workspace_member("ws-alpha", "stranger")
            .await
            .unwrap()
    );

    let owner_ws = store.list_user_workspaces("ws-owner").await.unwrap();
    assert_eq!(owner_ws.len(), 1);
    assert_eq!(owner_ws[0].id, "ws-alpha");
    let other_lead_ws = store.list_user_workspaces("other-lead").await.unwrap();
    assert_eq!(other_lead_ws.len(), 1);
    assert_eq!(other_lead_ws[0].id, "ws-beta");
    let b_ws = store.list_user_workspaces("user-b").await.unwrap();
    assert_eq!(b_ws.len(), 1);
    assert_eq!(b_ws[0].id, "ws-alpha");
    store
        .add_workspace_member("ws-beta", "user-b", "member", 1_050)
        .await
        .unwrap();
    let b_ws = store.list_user_workspaces("user-b").await.unwrap();
    assert_eq!(b_ws.len(), 2);
    assert_eq!(b_ws[0].id, "ws-alpha");
    assert_eq!(b_ws[1].id, "ws-beta");

    assert!(
        !store
            .remove_workspace_member("ws-alpha", "ws-owner")
            .await
            .unwrap()
    );
    assert!(
        store
            .remove_workspace_member("ws-alpha", "user-b")
            .await
            .unwrap()
    );
    assert!(
        !store
            .is_workspace_member("ws-alpha", "user-b")
            .await
            .unwrap()
    );

    let ws_policy = policy(&["ws:read"], &[], &[], Some("ws-alpha"));
    store
        .insert_api_key_with_policy(
            "pol-owner",
            "key-ws-bound",
            &sha256_hex("secret-ws-bound"),
            "bound",
            &ws_policy,
        )
        .await
        .unwrap();
    store
        .insert_api_key(
            "pol-owner",
            "key-ws-other",
            &sha256_hex("secret-ws-other"),
            "unbound",
        )
        .await
        .unwrap();

    assert!(
        !store
            .delete_workspace("ws-alpha", "someone-else")
            .await
            .unwrap()
    );
    assert!(store.get_workspace("ws-alpha").await.unwrap().is_some());

    assert!(
        store
            .delete_workspace("ws-alpha", "ws-owner")
            .await
            .unwrap()
    );
    assert!(store.get_workspace("ws-alpha").await.unwrap().is_none());
    assert!(
        store
            .list_workspace_members("ws-alpha")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .delete_workspace("ws-alpha", "ws-owner")
            .await
            .unwrap()
    );

    let bound_rec = store.get_api_key("secret-ws-bound").await.unwrap();
    assert_eq!(bound_rec.workspace_id, None);
    let summaries = store.list_api_keys("pol-owner").await.unwrap();
    assert_eq!(find_summary(&summaries, "key-ws-bound").workspace_id, None);
    assert!(find_summary(&summaries, "key-ws-bound").is_active);
}

fn passkey_row(
    cred_id: &str,
    user_id: &str,
    label: &str,
    created_at: i64,
) -> WebauthnCredentialRow {
    WebauthnCredentialRow {
        cred_id: cred_id.to_string(),
        user_id: user_id.to_string(),
        label: label.to_string(),
        passkey_json: format!(
            "{{\"key\":\"{cred_id}\",\"alg\":-7,\"padding\":\"0123456789abcdef\"}}"
        ),
        created_at,
        last_used_at: None,
    }
}

async fn run_passkey_checks(store: &dyn Storage) {
    let row1 = passkey_row("cred-0001-abcd", "pk-user", "Laptop", 1_000);
    store
        .upsert_webauthn_credential(row1.clone())
        .await
        .unwrap();
    let row2 = passkey_row("cred-0002-abcd", "pk-user", "Phone", 2_000);
    store
        .upsert_webauthn_credential(row2.clone())
        .await
        .unwrap();

    assert_eq!(
        store.get_webauthn_credential(&row1.cred_id).await.unwrap(),
        Some(row1.clone())
    );
    assert_eq!(
        store
            .get_webauthn_credential("cred-does-not-exist")
            .await
            .unwrap(),
        None
    );

    let listed = store.list_webauthn_credentials("pk-user").await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].cred_id, row2.cred_id);
    assert_eq!(listed[1].cred_id, row1.cred_id);

    let mut other_user = row1.clone();
    other_user.user_id = "pk-other".to_string();
    assert!(matches!(
        store.upsert_webauthn_credential(other_user).await,
        Err(StorageError::Conflict(ref m)) if m == "credential already registered"
    ));

    store
        .touch_webauthn_credential(
            &row1.cred_id,
            "{\"signCount\":1,\"data\":\"abcdef1234567890\"}",
            1_500,
        )
        .await
        .unwrap();
    let touched = store
        .get_webauthn_credential(&row1.cred_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(touched.last_used_at, Some(1_500));
    assert_eq!(
        touched.passkey_json,
        "{\"signCount\":1,\"data\":\"abcdef1234567890\"}"
    );

    let mut upserted = row1.clone();
    upserted.label = "Laptop Updated".to_string();
    upserted.passkey_json = "{\"newKey\":\"zzzzzzzzzzzzzzzzzzzzzzzzzz\"}".to_string();
    upserted.created_at = 9_999;
    upserted.last_used_at = None;
    store
        .upsert_webauthn_credential(upserted.clone())
        .await
        .unwrap();
    let after = store
        .get_webauthn_credential(&row1.cred_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.label, "Laptop Updated");
    assert_eq!(after.passkey_json, upserted.passkey_json);
    assert_eq!(after.created_at, 1_000);
    assert_eq!(after.last_used_at, Some(1_500));

    assert!(matches!(
        store
            .touch_webauthn_credential("cred-unknown-xyz", "{\"a\":1}", 1_600)
            .await,
        Err(StorageError::NotFound)
    ));

    assert!(
        !store
            .delete_webauthn_credential("pk-other", &row1.cred_id)
            .await
            .unwrap()
    );
    assert!(
        store
            .get_webauthn_credential(&row1.cred_id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .delete_webauthn_credential("pk-user", &row1.cred_id)
            .await
            .unwrap()
    );
    assert!(
        store
            .get_webauthn_credential(&row1.cred_id)
            .await
            .unwrap()
            .is_none()
    );

    let mut bad_json = passkey_row("cred-badjson-1", "pk-bad", "Bad", 1_000);
    bad_json.passkey_json = "this is definitely not json!!!".to_string();
    assert!(matches!(
        store.upsert_webauthn_credential(bad_json).await,
        Err(StorageError::Conflict(_))
    ));

    let mut array_json = passkey_row("cred-badjson-2", "pk-bad", "Bad", 1_000);
    array_json.passkey_json = "[1, 2, 3, 4, 5, 6, 7, 8, 9]".to_string();
    assert!(matches!(
        store.upsert_webauthn_credential(array_json).await,
        Err(StorageError::Conflict(_))
    ));

    let mut bad_id = passkey_row("short", "pk-bad", "Bad", 1_000);
    assert!(matches!(
        store.upsert_webauthn_credential(bad_id.clone()).await,
        Err(StorageError::Conflict(_))
    ));
    bad_id.cred_id = "has space and bad chars!".to_string();
    assert!(matches!(
        store.upsert_webauthn_credential(bad_id).await,
        Err(StorageError::Conflict(_))
    ));

    for i in 0..20 {
        let r = passkey_row(
            &format!("cap-cred-{i:04}"),
            "pk-cap-user",
            "Key",
            1_000 + i as i64,
        );
        store.upsert_webauthn_credential(r).await.unwrap();
    }
    let too_many = passkey_row("cap-cred-0020", "pk-cap-user", "Key", 2_000);
    assert!(matches!(
        store.upsert_webauthn_credential(too_many).await,
        Err(StorageError::Conflict(ref m)) if m == "Maximum 20 passkeys per user"
    ));
    assert_eq!(
        store
            .list_webauthn_credentials("pk-cap-user")
            .await
            .unwrap()
            .len(),
        20
    );
}

fn api_run(
    run_id: &str,
    user_id: &str,
    status: &str,
    created_at: i64,
    updated_at: i64,
) -> ApiRunRow {
    ApiRunRow {
        run_id: run_id.to_string(),
        user_id: user_id.to_string(),
        thread_id: Some("thread-1".to_string()),
        model: "model-x".to_string(),
        status: status.to_string(),
        response_json: None,
        error: None,
        last_seq: 1,
        created_at,
        updated_at,
        completed_at: if status == "running" {
            None
        } else {
            Some(updated_at)
        },
    }
}

async fn run_api_run_checks(store: &dyn Storage) {
    let r1 = api_run("run-000001", "run-user-a", "running", 1_000, 1_000);
    store.upsert_api_run(r1.clone()).await.unwrap();
    assert_eq!(
        store.get_api_run(&r1.run_id, "run-user-a").await.unwrap(),
        Some(r1.clone())
    );
    assert_eq!(
        store.get_api_run(&r1.run_id, "run-user-b").await.unwrap(),
        None
    );

    let rb = api_run("run-000099", "run-user-b", "completed", 1_500, 1_500);
    store.upsert_api_run(rb.clone()).await.unwrap();
    let only_b = store.list_api_runs("run-user-b", 50).await.unwrap();
    assert_eq!(only_b.len(), 1);
    assert_eq!(only_b[0].run_id, rb.run_id);

    let mut hijack = api_run("run-000001", "run-user-b", "completed", 99_999, 2_000);
    hijack.last_seq = 42;
    hijack.response_json = Some("{\"answer\":42}".to_string());
    store.upsert_api_run(hijack).await.unwrap();
    let kept = store
        .get_api_run("run-000001", "run-user-a")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.user_id, "run-user-a");
    assert_eq!(kept.created_at, 1_000);
    assert_eq!(kept.status, "completed");
    assert_eq!(kept.last_seq, 42);
    assert_eq!(kept.response_json.as_deref(), Some("{\"answer\":42}"));
    assert_eq!(
        store.get_api_run("run-000001", "run-user-b").await.unwrap(),
        None
    );

    let mut bad_status = api_run("run-bad-status", "run-user-a", "bogus", 3_000, 3_000);
    assert!(matches!(
        store.upsert_api_run(bad_status.clone()).await,
        Err(StorageError::Conflict(_))
    ));
    bad_status.status = "completed".to_string();
    bad_status.response_json = Some("not valid json".to_string());
    assert!(matches!(
        store.upsert_api_run(bad_status).await,
        Err(StorageError::Conflict(_))
    ));
    let mut bad_seq = api_run("run-bad-seq-1", "run-user-a", "running", 3_000, 3_000);
    bad_seq.last_seq = -1;
    assert!(matches!(
        store.upsert_api_run(bad_seq).await,
        Err(StorageError::Conflict(_))
    ));

    let pruned_user = "run-prune-user";
    for i in 0..5 {
        store
            .upsert_api_run(api_run(
                &format!("prune-run-{i:04}"),
                pruned_user,
                "running",
                i as i64,
                i as i64,
            ))
            .await
            .unwrap();
    }
    for i in 0..505i64 {
        store
            .upsert_api_run(api_run(
                &format!("prunefin-{i:04}"),
                pruned_user,
                "completed",
                1_000 + i,
                1_000 + i,
            ))
            .await
            .unwrap();
    }

    let mut present_finished = 0usize;
    for i in 0..505 {
        let got = store
            .get_api_run(&format!("prunefin-{i:04}"), pruned_user)
            .await
            .unwrap();
        if got.is_some() {
            present_finished += 1;
        }
    }
    assert_eq!(
        present_finished, 480,
        "finished runs should be pruned to 480"
    );
    assert!(
        store
            .get_api_run("prunefin-0000", pruned_user)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .get_api_run("prunefin-0504", pruned_user)
            .await
            .unwrap()
            .is_some()
    );
    for i in 0..5 {
        assert!(
            store
                .get_api_run(&format!("prune-run-{i:04}"), pruned_user)
                .await
                .unwrap()
                .is_some()
        );
    }

    let limited = store.list_api_runs(pruned_user, 1_000).await.unwrap();
    assert_eq!(limited.len(), 100);
    assert!(limited.iter().all(|r| r.user_id == pruned_user));
}

fn metric_row(
    trace_id: &str,
    span_id: &str,
    created_at: i64,
    total_ms: f64,
) -> ApiRequestMetricRow {
    ApiRequestMetricRow {
        trace_id: trace_id.to_string(),
        span_id: span_id.to_string(),
        user_id: "metric-user".to_string(),
        key_id: "metric-key".to_string(),
        model: "model-metric".to_string(),
        backend: "vllm".to_string(),
        stream: true,
        status_code: 200,
        ttft_ms: Some(12.5),
        total_ms,
        prompt_tokens: 100,
        completion_tokens: 50,
        tokens_per_sec: Some(25.0),
        cost_usd: 0.002,
        queue_ms: Some(3.0),
        route_reason: "default".to_string(),
        created_at,
    }
}

fn trace_hex(n: u64) -> String {
    format!("{n:032x}")
}

fn span_hex(n: u64) -> String {
    format!("{n:016x}")
}

async fn run_metric_checks(store: &dyn Storage) {
    let t0: i64 = 1_700_000_000_000;
    let thirty_days_ms: i64 = 30 * 86_400_000;

    store
        .insert_api_request_metric(metric_row(
            &trace_hex(1),
            &span_hex(1),
            t0 - 31 * 86_400_000,
            10.0,
        ))
        .await
        .unwrap();
    store
        .insert_api_request_metric(metric_row(&trace_hex(3), &span_hex(3), t0, 100.0))
        .await
        .unwrap();

    let boundary_trace = trace_hex(2);
    store
        .insert_api_request_metric(metric_row(
            &boundary_trace,
            &span_hex(2),
            t0 - thirty_days_ms,
            11.0,
        ))
        .await
        .unwrap();

    let all = store.list_api_request_metrics(0, 20_000).await.unwrap();
    assert!(all.iter().all(|m| m.created_at >= t0 - thirty_days_ms));
    assert_eq!(all.len(), 2);
    assert!(all.iter().any(|m| m.trace_id == boundary_trace));
    assert!(!all.iter().any(|m| m.trace_id == trace_hex(1)));

    let upper = metric_row(
        "ABCDEF0123456789ABCDEF0123456789",
        "FEDCBA9876543210",
        t0 + 1,
        50.0,
    );
    store.insert_api_request_metric(upper).await.unwrap();

    store
        .insert_api_request_metric(metric_row(&trace_hex(4), &span_hex(4), t0 + 2, 75.0))
        .await
        .unwrap();

    assert_eq!(
        store.list_api_request_metrics(t0, 100).await.unwrap().len(),
        3
    );
    let since = store.list_api_request_metrics(t0 + 1, 100).await.unwrap();
    assert_eq!(since.len(), 2);
    assert_eq!(since[0].created_at, t0 + 2);
    assert_eq!(since[1].created_at, t0 + 1);
    assert_eq!(since[1].trace_id, "abcdef0123456789abcdef0123456789");
    assert_eq!(since[1].span_id, "fedcba9876543210");

    let limited = store.list_api_request_metrics(0, 1).await.unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].created_at, t0 + 2);
    let zero_limit = store.list_api_request_metrics(0, 0).await.unwrap();
    assert_eq!(zero_limit.len(), 1);

    let mut bad_trace_short = metric_row("abc", &span_hex(9), t0 + 3, 10.0);
    assert!(matches!(
        store
            .insert_api_request_metric(bad_trace_short.clone())
            .await,
        Err(StorageError::Conflict(_))
    ));
    bad_trace_short.trace_id = "z".repeat(32);
    assert!(matches!(
        store.insert_api_request_metric(bad_trace_short).await,
        Err(StorageError::Conflict(_))
    ));

    let mut bad_span = metric_row(&trace_hex(9), "1234", t0 + 3, 10.0);
    assert!(matches!(
        store.insert_api_request_metric(bad_span.clone()).await,
        Err(StorageError::Conflict(_))
    ));
    bad_span.span_id = "g".repeat(16);
    assert!(matches!(
        store.insert_api_request_metric(bad_span).await,
        Err(StorageError::Conflict(_))
    ));

    for (total_ms, cost_usd, ttft) in [
        (-1.0, 0.01, None),
        (f64::NAN, 0.01, None),
        (10.0, -0.01, None),
        (10.0, f64::NAN, None),
        (10.0, 0.01, Some(f64::NAN)),
        (f64::INFINITY, 0.01, None),
    ] {
        let mut bad = metric_row(&trace_hex(99), &span_hex(99), t0 + 4, total_ms);
        bad.cost_usd = cost_usd;
        bad.ttft_ms = ttft;
        assert!(matches!(
            store.insert_api_request_metric(bad).await,
            Err(StorageError::Conflict(_))
        ));
    }
}

#[test]
fn migrations_list_registers_v6() {
    let list = migrations();
    assert_eq!(list.len(), 6);
    assert_eq!(list[5].version, "6");
    assert_eq!(list[5].name, "platform_hardening");
}

#[tokio::test]
async fn v6_fresh_db_applies_cleanly_and_creates_all_tables_and_indexes() {
    let (store, path) = open_libsql("fresh-v6").await;
    store.health_check().await.unwrap();

    let db = libsql::Builder::new_local(&path).build().await.unwrap();
    let mut conn = cowabunga_db::libsql::connect_local(&db).unwrap();
    let applied = run_migrations(&mut conn).await.unwrap();
    assert!(applied.is_empty());

    let mut rows = conn
        .query(
            "SELECT version, name FROM cowabunga_schema_migrations WHERE version = '6'",
            (),
        )
        .await
        .unwrap();
    let row = rows.next().await.unwrap().expect("version 6 recorded");
    assert_eq!(row.get::<String>(0).unwrap(), "6");
    assert_eq!(row.get::<String>(1).unwrap(), "platform_hardening");
    drop(rows);

    let mut count_rows = conn
        .query("SELECT COUNT(*) FROM cowabunga_schema_migrations", ())
        .await
        .unwrap();
    assert_eq!(
        count_rows
            .next()
            .await
            .unwrap()
            .unwrap()
            .get::<i64>(0)
            .unwrap(),
        6
    );
    drop(count_rows);

    for (name, kind) in [
        ("workspaces", "table"),
        ("workspace_members", "table"),
        ("webauthn_credentials", "table"),
        ("api_runs", "table"),
        ("api_request_metrics", "table"),
        ("idx_workspace_members_user", "index"),
        ("idx_webauthn_user", "index"),
        ("idx_api_runs_user_created", "index"),
        ("idx_metrics_created", "index"),
        ("idx_metrics_model_created", "index"),
        ("idx_metrics_key_created", "index"),
    ] {
        let mut r = conn
            .query(
                "SELECT type FROM sqlite_master WHERE name = ?1",
                [name.to_string()],
            )
            .await
            .unwrap();
        let got = r
            .next()
            .await
            .unwrap()
            .expect("object exists")
            .get::<String>(0)
            .unwrap();
        assert_eq!(got, kind, "for {name}");
    }

    drop(conn);
    drop(db);
    drop(store);
    cleanup_db(&path);
}

#[tokio::test]
async fn v5_to_v6_upgrade_preserves_existing_keys_with_empty_policy() {
    let path = temp_db_path("v5-to-v6");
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
        for m in all.iter().filter(|m| m.version != "6") {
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
            "INSERT INTO users (id, email, is_active, is_admin) VALUES ('legacy-v6-user', 'legacyv6@example.com', TRUE, TRUE)",
            (),
        )
        .await
        .unwrap();
        let legacy_hash = sha256_hex("legacy-v6-secret");
        conn.execute(
            "INSERT INTO api_keys (id, user_id, key_hash, name, is_active) VALUES ('legacy-key-v6', 'legacy-v6-user', ?1, 'legacy', TRUE)",
            [legacy_hash],
        )
        .await
        .unwrap();

        let applied = run_migrations(&mut conn).await.unwrap();
        assert_eq!(applied, vec!["6".to_string()]);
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
        let summaries = store.list_api_keys("legacy-v6-user").await.unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, "legacy-key-v6");
        assert_eq!(summaries[0].name, "legacy");
        assert_summary_policy(&summaries[0], &KeyPolicy::default());
        assert!(summaries[0].is_active);

        let rec = store.get_api_key("legacy-v6-secret").await.unwrap();
        assert_eq!(rec.id, "legacy-key-v6");
        assert_eq!(rec.user_id, "legacy-v6-user");
        assert_record_policy(&rec, &KeyPolicy::default());
        assert!(store.is_admin_user("legacy-v6-user").await.unwrap());

        store
            .insert_api_key(
                "legacy-v6-user",
                "post-v6-key",
                &sha256_hex("post-v6-secret"),
                "post",
            )
            .await
            .unwrap();
        assert_record_policy(
            &store.get_api_key("post-v6-secret").await.unwrap(),
            &KeyPolicy::default(),
        );
        drop(store);
    }

    cleanup_db(&path);
}

#[tokio::test]
async fn memory_key_policy_workspaces_passkeys_runs_metrics() {
    let store = MemoryStorage::new();
    run_key_policy_checks(&store).await;
    run_workspace_checks(&store).await;
    run_passkey_checks(&store).await;
    run_api_run_checks(&store).await;
    run_metric_checks(&store).await;
}

#[tokio::test]
async fn libsql_key_policy_workspaces_passkeys_runs_metrics_and_reopen() {
    let (store, path) = open_libsql("contracts").await;
    run_key_policy_checks(&store).await;
    run_workspace_checks(&store).await;
    run_passkey_checks(&store).await;
    run_api_run_checks(&store).await;
    run_metric_checks(&store).await;

    let extra_policy = policy(
        &["persist:read"],
        &["persist-model"],
        &[],
        Some("ws-persist"),
    );
    store
        .create_workspace("ws-persist", "Persist WS", "persist-user", 77_000)
        .await
        .unwrap();
    store
        .insert_api_key_with_policy(
            "persist-user",
            "persist-key",
            &sha256_hex("persist-secret"),
            "persist",
            &extra_policy,
        )
        .await
        .unwrap();
    store
        .upsert_webauthn_credential(passkey_row(
            "persist-cred-01",
            "persist-user",
            "Persist PK",
            77_000,
        ))
        .await
        .unwrap();
    store
        .upsert_api_run(api_run(
            "persist-run-01",
            "persist-user",
            "completed",
            77_000,
            77_100,
        ))
        .await
        .unwrap();
    store
        .insert_api_request_metric(metric_row(&trace_hex(777), &span_hex(777), 77_200, 88.5))
        .await
        .unwrap();

    drop(store);

    let reopened = LibsqlStorage::new(LibsqlConfig {
        url: path.clone(),
        auth_token: None,
    })
    .await
    .unwrap();
    assert_record_policy(
        &reopened.get_api_key("persist-secret").await.unwrap(),
        &extra_policy,
    );
    let listed = reopened.list_api_keys("persist-user").await.unwrap();
    assert_summary_policy(find_summary(&listed, "persist-key"), &extra_policy);
    assert_eq!(
        reopened
            .get_workspace("ws-persist")
            .await
            .unwrap()
            .unwrap()
            .name,
        "Persist WS"
    );
    assert!(
        reopened
            .is_workspace_member("ws-persist", "persist-user")
            .await
            .unwrap()
    );
    assert_eq!(
        reopened
            .get_webauthn_credential("persist-cred-01")
            .await
            .unwrap()
            .unwrap()
            .label,
        "Persist PK"
    );
    assert_eq!(
        reopened
            .get_api_run("persist-run-01", "persist-user")
            .await
            .unwrap()
            .unwrap()
            .status,
        "completed"
    );
    let metrics = reopened.list_api_request_metrics(0, 20_000).await.unwrap();
    assert!(metrics.iter().any(|m| m.trace_id == trace_hex(777)));

    drop(reopened);
    cleanup_db(&path);
}

#[derive(Default)]
struct DefaultBodyStore {
    inserted: Mutex<Vec<(String, String, String, String)>>,
}

#[async_trait::async_trait]
impl Storage for DefaultBodyStore {
    async fn health_check(&self) -> Result<(), StorageError> {
        Ok(())
    }

    async fn get_api_key(&self, _key: &str) -> Result<ApiKeyRecord, StorageError> {
        Err(StorageError::NotFound)
    }

    async fn record_api_key_usage(&self, _key_id: &str) -> Result<(), StorageError> {
        Ok(())
    }

    async fn insert_api_key(
        &self,
        user_id: &str,
        key_id: &str,
        key_hash: &str,
        name: &str,
    ) -> Result<(), StorageError> {
        self.inserted.lock().unwrap().push((
            user_id.to_string(),
            key_id.to_string(),
            key_hash.to_string(),
            name.to_string(),
        ));
        Ok(())
    }
}

#[tokio::test]
async fn new_trait_default_bodies_forward_or_fail_closed() {
    let store = DefaultBodyStore::default();
    let p = policy(&["s"], &["m"], &["10.0.0.0/8"], Some("ws-x"));
    store
        .insert_api_key_with_policy("u1", "k1", "h1", "n1", &p)
        .await
        .unwrap();
    assert_eq!(
        store.inserted.lock().unwrap().as_slice(),
        &[(
            "u1".to_string(),
            "k1".to_string(),
            "h1".to_string(),
            "n1".to_string()
        )]
    );
    assert!(!store.is_workspace_member("w", "u").await.unwrap());
    assert!(matches!(
        store.update_api_key_policy("u1", "k1", &p).await,
        Err(StorageError::Database(ref m)) if m == "update_api_key_policy not supported by storage backend"
    ));
    assert!(matches!(
        store.create_workspace("ws-abc", "N", "u1", 1).await,
        Err(StorageError::Database(ref m)) if m == "create_workspace not supported by storage backend"
    ));
    assert!(matches!(
        store.list_api_request_metrics(0, 10).await,
        Err(StorageError::Database(ref m)) if m == "list_api_request_metrics not supported by storage backend"
    ));
}
