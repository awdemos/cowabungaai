//! Wave 13 integration tests for router `ChatGuard` invariants, fail-closed
//! storage policy chart checks, thread global-cap non-eviction backpressure,
//! `before` cursor pagination (messages and threads, plus openai@4.58.2 SDK).

mod common;

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use cowabunga_api::backend::OpenAiCompatBackend;
use cowabunga_api::router::{ChatGuardConfig, GUARD_BODY_LIMIT_BYTES, router_with_chat_config};
use cowabunga_api::routes::threads::ThreadStore;
use cowabunga_api::state::AppState;
use cowabunga_api::types::chat::MAX_PROMPT_CHARS;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage};
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;
use futures::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use common::{MockReply, MockServer, write_simple_response, write_sse_head};

fn registry_with_model() -> Arc<ModelRegistry> {
    let mut registry = ModelRegistry::new();
    registry.add(Model {
        name: "test-model".to_string(),
        backend: "openai-compat".to_string(),
    });
    Arc::new(registry)
}

async fn app_for_base_url_with_guard(
    base_url: String,
    keys: &[(&str, &str, &str)],
    cfg: ChatGuardConfig,
) -> Router {
    let storage = MemoryStorage::new();
    for (key, id, user) in keys {
        storage
            .add_api_key(
                (*key).to_string(),
                ApiKeyRecord {
                    id: (*id).to_string(),
                    user_id: (*user).to_string(),
                    name: "test".to_string(),
                    scopes: Vec::new(),
                    allowed_models: Vec::new(),
                    allowed_cidrs: Vec::new(),
                    workspace_id: None,
                },
            )
            .await;
    }
    let backend = OpenAiCompatBackend::new(base_url, "upstream-model".to_string(), None);
    let state =
        AppState::new(Arc::new(storage), registry_with_model()).with_backend(Arc::new(backend));
    router_with_chat_config(Arc::new(state), cfg)
}

async fn send_req(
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

async fn send_raw_bytes(
    app: &Router,
    key: &str,
    method: &str,
    uri: &str,
    raw: Vec<u8>,
    extra_headers: &[(&str, &str)],
) -> Response {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .header(header::CONTENT_TYPE, "application/json");
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
    }
    app.clone()
        .oneshot(builder.body(Body::from(raw)).unwrap())
        .await
        .unwrap()
}

async fn body_json(resp: Response) -> Value {
    let bytes = to_bytes(resp.into_body(), 64 * 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn post_chat(app: &Router, key: &str, extra: Value) -> (StatusCode, Value) {
    let mut body = json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": false
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        body[k] = v.clone();
    }
    let resp = send_req(
        app,
        Some(key),
        "POST",
        "/openai/v1/chat/completions",
        Some(body),
    )
    .await;
    let status = resp.status();
    (status, body_json(resp).await)
}

fn completion_json(text: &str) -> Value {
    json!({
        "id": "chatcmpl-w13",
        "object": "chat.completion",
        "created": 1700000000,
        "model": "upstream-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop"
        }]
    })
}

fn sse_chunk(text: &str) -> String {
    let v = json!({
        "id": "chunk-w13",
        "object": "chat.completion.chunk",
        "created": 1700000000,
        "model": "upstream-model",
        "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]
    });
    format!("data: {}\n\n", v)
}

// ---------------------------------------------------------------------------
// sec-1 / new-ops-2: helm template chart secret/storage checks (runs in cargo test)
// ---------------------------------------------------------------------------

const CHART_CHECK_PYTHON: &str = r#"
import sys, yaml
docs = list(yaml.safe_load_all(sys.stdin))
errors = []
found_ui = False
found_api = False
for d in docs:
    if not isinstance(d, dict) or d.get('kind') != 'Deployment':
        continue
    spec = d.get('spec', {}).get('template', {}).get('spec', {})
    for c in spec.get('containers', []) or []:
        envs = c.get('env') or []
        names = [e.get('name') for e in envs]
        if len(names) != len(set(names)):
            errors.append('duplicate env names in container ' + str(c.get('name')))
        byname = {}
        for e in envs:
            n = e.get('name')
            byname[n] = e
            v = e.get('value')
            if v is not None and str(v) == 'test-key':
                errors.append('literal test-key value in env ' + str(n))
        if 'OPENAI_API_KEY' in byname:
            found_ui = True
            e = byname['OPENAI_API_KEY']
            ref = (e.get('valueFrom') or {}).get('secretKeyRef') or {}
            if 'value' in e or ref.get('name') != 'api-auth' or ref.get('key') != 'token':
                errors.append('UI OPENAI_API_KEY must be valueFrom.secretKeyRef api-auth/token')
        if 'COWABUNGA_API_KEY' in byname:
            found_api = True
            k = byname['COWABUNGA_API_KEY']
            ref = (k.get('valueFrom') or {}).get('secretKeyRef') or {}
            if 'value' in k or ref.get('name') != 'api-auth' or ref.get('key') != 'token':
                errors.append('API COWABUNGA_API_KEY must be valueFrom.secretKeyRef api-auth/token')
            if str(byname.get('COWABUNGA_DEV_MODE', {}).get('value')) != '0':
                errors.append('COWABUNGA_DEV_MODE must be "0"')
            if 'COWABUNGA_ALLOW_INMEMORY' in byname:
                v = str(byname['COWABUNGA_ALLOW_INMEMORY'].get('value', '')).strip().lower()
                if v in ('1', 'true'):
                    errors.append('COWABUNGA_ALLOW_INMEMORY enabled in packaged manifest')
            turl = byname.get('TURSO_URL', {}).get('value')
            if not isinstance(turl, str) or not turl:
                errors.append('TURSO_URL missing or empty')
            elif '://' in turl and not (turl.startswith('libsql://') or turl.startswith('https://')):
                errors.append('TURSO_URL unsupported non-TLS scheme: ' + turl)
if not found_ui and not found_api:
    errors.append('no API or UI deployment env found in rendered chart')
if errors:
    print('; '.join(errors), file=sys.stderr)
    sys.exit(1)
sys.exit(0)
"#;

fn tool_path_env() -> String {
    format!(
        "/opt/homebrew/bin:/usr/local/bin:{}",
        std::env::var("PATH").unwrap_or_default()
    )
}

fn python_bin() -> String {
    std::env::var("PYTHON_BIN").unwrap_or_else(|_| "python3".to_string())
}

fn helm_yaml_tooling_available() -> bool {
    let helm_ok = std::process::Command::new(helm_bin())
        .arg("version")
        .env("PATH", tool_path_env())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !helm_ok {
        return false;
    }
    std::process::Command::new(python_bin())
        .args(["-c", "import yaml"])
        .env("PATH", tool_path_env())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn helm_bin() -> PathBuf {
    if let Ok(h) = std::env::var("HELM_BIN") {
        return PathBuf::from(h);
    }
    PathBuf::from("helm")
}

fn run_helm_template(
    repo: &Path,
    chart: &Path,
    values_file: Option<&Path>,
    extra_set: &[&str],
) -> String {
    let mut cmd = Command::new(helm_bin());
    cmd.current_dir(repo)
        .env("PATH", tool_path_env())
        .arg("template")
        .arg("release-check")
        .arg(chart);
    if let Some(vf) = values_file {
        cmd.arg("-f").arg(vf);
    }
    for s in extra_set {
        cmd.arg("--set").arg(s);
    }
    let out = cmd.output().expect("failed to spawn helm binary");
    assert!(
        out.status.success(),
        "helm template failed for {}: {}",
        chart.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("helm output utf8")
}

fn validate_rendered_yaml(rendered: &str) -> Result<(), String> {
    let out = Command::new(python_bin())
        .env("PATH", tool_path_env())
        .arg("-c")
        .arg(CHART_CHECK_PYTHON)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .take()
                .expect("stdin pipe")
                .write_all(rendered.as_bytes())?;
            child.wait_with_output()
        })
        .expect("python3 yaml validator must run");
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).to_string())
    }
}

#[test]
fn helm_chart_secret_and_storage_contract_and_negative_overrides() {
    if !helm_yaml_tooling_available() {
        eprintln!("helm or PyYAML unavailable; skipping external helm smoke check");
        return;
    }
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let api_chart = repo.join("packages/api/chart");
    let ui_chart = repo.join("packages/ui/chart");

    for (chart, files) in [
        (
            &api_chart,
            vec![
                None,
                Some(repo.join("packages/api/values/upstream-values.yaml")),
                Some(repo.join("packages/api/values/registry1-values.yaml")),
            ],
        ),
        (
            &ui_chart,
            vec![
                None,
                Some(repo.join("packages/ui/values/upstream-values.yaml")),
            ],
        ),
    ] {
        for vf in files {
            if let Some(ref f) = vf {
                assert!(f.exists(), "values file must exist: {}", f.display());
            }
            let rendered = run_helm_template(&repo, chart, vf.as_deref(), &[]);
            assert!(
                validate_rendered_yaml(&rendered).is_ok(),
                "chart {} values {:?} failed contract: {:?}",
                chart.display(),
                vf,
                validate_rendered_yaml(&rendered).err()
            );
        }
    }

    // Negative override 1: non-dev COWABUNGA_ALLOW_INMEMORY=1 must trip gate.
    let tmp_dir = std::env::temp_dir();
    let bad_allow = tmp_dir.join(format!("cb-bad-allow-{}.yaml", uuid::Uuid::new_v4()));
    std::fs::write(
        &bad_allow,
        "api:\n  env:\n    - name: COWABUNGA_DEV_MODE\n      value: \"0\"\n    - name: TURSO_URL\n      value: /data/cowabunga.db\n    - name: COWABUNGA_ALLOW_INMEMORY\n      value: \"1\"\n",
    )
    .unwrap();
    let rendered_bad1 = run_helm_template(&repo, &api_chart, Some(&bad_allow), &[]);
    let err1 =
        validate_rendered_yaml(&rendered_bad1).expect_err("bad allow_inmemory override must fail");
    assert!(err1.contains("COWABUNGA_ALLOW_INMEMORY"), "err: {err1}");
    let _ = std::fs::remove_file(&bad_allow);

    // Negative override 2: UI literal OPENAI_API_KEY: test-key must trip gate.
    let bad_ui = tmp_dir.join(format!("cb-bad-ui-{}.yaml", uuid::Uuid::new_v4()));
    std::fs::write(
        &bad_ui,
        "env:\n  - name: OPENAI_API_KEY\n    value: test-key\n",
    )
    .unwrap();
    let rendered_bad2 = run_helm_template(&repo, &ui_chart, Some(&bad_ui), &[]);
    let err2 =
        validate_rendered_yaml(&rendered_bad2).expect_err("literal test-key override must fail");
    assert!(
        err2.contains("test-key") || err2.contains("OPENAI_API_KEY"),
        "err: {err2}"
    );
    let _ = std::fs::remove_file(&bad_ui);
}

// ---------------------------------------------------------------------------
// ChatGuard tests: abuse-new-4, sec-r2-2, corr-r2-3, corr-c-1, corr-c-2
// ---------------------------------------------------------------------------

struct InflightCounter(Arc<AtomicUsize>);
impl Drop for InflightCounter {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn held_sse_reply(
    hold: Arc<AtomicBool>,
    release_gen: Arc<AtomicUsize>,
    current_gen: usize,
    in_flight: Arc<AtomicUsize>,
    max_seen: Arc<AtomicUsize>,
) -> MockReply {
    MockReply::raw(move |mut stream| {
        let hold = hold.clone();
        let release_gen = release_gen.clone();
        let in_flight = in_flight.clone();
        let max_seen = max_seen.clone();
        async move {
            in_flight.fetch_add(1, Ordering::SeqCst);
            let cur = in_flight.load(Ordering::SeqCst);
            max_seen.fetch_max(cur, Ordering::SeqCst);
            let _guard = InflightCounter(in_flight);

            if write_sse_head(&mut stream).await.is_err() {
                return;
            }
            if stream
                .write_all(sse_chunk("held-chunk").as_bytes())
                .await
                .is_err()
                || stream.flush().await.is_err()
            {
                return;
            }

            let mut buf = [0u8; 128];
            loop {
                if !hold.load(Ordering::SeqCst) || release_gen.load(Ordering::SeqCst) != current_gen
                {
                    let _ = stream.write_all(b"data: [DONE]\n\n").await;
                    let _ = stream.shutdown().await;
                    break;
                }
                tokio::select! {
                    r = stream.read(&mut buf) => {
                        let _ = r;
                        break;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                }
            }
        }
    })
}

async fn send_stream_request(
    app: &Router,
    key: &str,
    max_tokens: i64,
    xff: Option<&str>,
) -> Response {
    let body = json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": "stream test"}],
        "stream": true,
        "max_tokens": max_tokens
    });
    let mut builder = Request::post("/openai/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(ip) = xff {
        builder = builder.header("X-Forwarded-For", ip);
    }
    app.clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn stream_concurrency_cap_holds_permits_for_sse_lifetime_and_releases() {
    let hold = Arc::new(AtomicBool::new(true));
    let release_gen = Arc::new(AtomicUsize::new(0));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));

    let server = MockServer::start({
        let hold = hold.clone();
        let release_gen = release_gen.clone();
        let in_flight = in_flight.clone();
        let max_seen = max_seen.clone();
        move |_| {
            let cur_gen = release_gen.load(Ordering::SeqCst);
            held_sse_reply(
                hold.clone(),
                release_gen.clone(),
                cur_gen,
                in_flight.clone(),
                max_seen.clone(),
            )
        }
    })
    .await;

    let cfg = ChatGuardConfig {
        stream_concurrency_limit: 2,
        rate_limit: 100,
        concurrency_limit: 2,
        ..ChatGuardConfig::default()
    };
    let app =
        app_for_base_url_with_guard(server.base_url(), &[("stream-key", "sk-1", "user-S")], cfg)
            .await;

    let mut handles = Vec::new();
    for _ in 0..8 {
        let app = app.clone();
        handles.push(tokio::spawn(async move {
            send_stream_request(&app, "stream-key", 32000, None).await
        }));
    }
    let mut ok_resps = Vec::new();
    let mut rejected = 0usize;
    for h in handles {
        let resp = h.await.unwrap();
        if resp.status() == StatusCode::OK {
            ok_resps.push(resp);
        } else {
            assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
            let v = body_json(resp).await;
            assert!(v["error"]["message"].is_string());
            assert_eq!(
                v["error"]["code"],
                json!("stream_concurrency_limit_exceeded")
            );
            rejected += 1;
        }
    }
    assert_eq!(ok_resps.len(), 2, "exactly 2 streams admitted under cap");
    assert_eq!(rejected, 6, "remaining 6 concurrent streams must get 429");
    assert_eq!(max_seen.load(Ordering::SeqCst), 2);
    assert_eq!(server.count(), 2, "only 2 streams may reach upstream");

    // Drop one response body (client disconnect): permit returns, next stream succeeds.
    let dropped = ok_resps.pop().unwrap();
    drop(dropped);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let replacement = send_stream_request(&app, "stream-key", 32000, None).await;
    assert_eq!(replacement.status(), StatusCode::OK);
    // Both slots full again.
    let extra = send_stream_request(&app, "stream-key", 32000, None).await;
    assert_eq!(extra.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(extra);

    // Normal completion release: let all held streams finish with [DONE], consume bodies.
    hold.store(false, Ordering::SeqCst);
    let bodies = futures::stream::iter(ok_resps.into_iter().chain(std::iter::once(replacement)))
        .map(|r| async move { to_bytes(r.into_body(), 16 * 1024 * 1024).await.unwrap() })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    assert!(
        bodies
            .iter()
            .all(|b| String::from_utf8_lossy(b).contains("[DONE]"))
    );

    // All permits released on normal completion: new stream allowed.
    hold.store(true, Ordering::SeqCst);
    release_gen.fetch_add(1, Ordering::SeqCst);
    let after_complete = send_stream_request(&app, "stream-key", 32000, None).await;
    assert_eq!(after_complete.status(), StatusCode::OK);
    drop(after_complete);
}

#[tokio::test]
async fn stream_permit_releases_on_clean_done_and_mid_stream_disconnect() {
    // 1) Normal [DONE] completion with limit 1 releases permit.
    let server_done = MockServer::start(|_| {
        MockReply::sse_text(&format!("{}data: [DONE]\n\n", sse_chunk("done-body")))
    })
    .await;
    let cfg = ChatGuardConfig {
        stream_concurrency_limit: 1,
        rate_limit: 100,
        ..ChatGuardConfig::default()
    };
    let app =
        app_for_base_url_with_guard(server_done.base_url(), &[("k1", "id1", "u1")], cfg.clone())
            .await;
    for round in 0..3 {
        let r = send_stream_request(&app, "k1", 32000, None).await;
        assert_eq!(r.status(), StatusCode::OK, "round {round}");
        let b = to_bytes(r.into_body(), 16 * 1024 * 1024).await.unwrap();
        assert!(String::from_utf8_lossy(&b).contains("[DONE]"));
    }

    // 2) Mid-stream client disconnect with limit 1 releases permit and closes upstream.
    let server_hold = MockServer::start(|_| {
        MockReply::raw(|mut stream| async move {
            if write_sse_head(&mut stream).await.is_err() {
                return;
            }
            let _ = stream.write_all(sse_chunk("first-part").as_bytes()).await;
            let _ = stream.flush().await;
            let mut buf = [0u8; 64];
            // Hold until client disconnects (EOF), with bounded server-side cap.
            let _ = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await;
        })
    })
    .await;
    let app2 =
        app_for_base_url_with_guard(server_hold.base_url(), &[("k1", "id1", "u1")], cfg).await;
    for _ in 0..3 {
        let r = send_stream_request(&app2, "k1", 32000, None).await;
        assert_eq!(r.status(), StatusCode::OK);
        // Drop response mid-stream before upstream finishes -> permit released.
        drop(r);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn stream_budget_independent_per_key_xff_rotation_and_sliding_rate_burst() {
    let hold = Arc::new(AtomicBool::new(true));
    let release_gen = Arc::new(AtomicUsize::new(0));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let server = MockServer::start({
        let hold = hold.clone();
        let release_gen = release_gen.clone();
        let in_flight = in_flight.clone();
        let max_seen = max_seen.clone();
        move |_| {
            let cur_gen = release_gen.load(Ordering::SeqCst);
            held_sse_reply(
                hold.clone(),
                release_gen.clone(),
                cur_gen,
                in_flight.clone(),
                max_seen.clone(),
            )
        }
    })
    .await;
    let cfg = ChatGuardConfig {
        stream_concurrency_limit: 1,
        rate_limit: 100,
        ..ChatGuardConfig::default()
    };
    let app = app_for_base_url_with_guard(
        server.base_url(),
        &[("key-a", "ka", "ua"), ("key-b", "kb", "ub")],
        cfg,
    )
    .await;

    let a1 = send_stream_request(&app, "key-a", 32000, Some("10.0.0.1")).await;
    assert_eq!(a1.status(), StatusCode::OK);
    // Same key A with rotated XFF is still capped.
    let a2 = send_stream_request(&app, "key-a", 32000, Some("10.0.0.2")).await;
    assert_eq!(a2.status(), StatusCode::TOO_MANY_REQUESTS);
    let _ = body_json(a2).await;
    // Distinct key B has its own independent stream budget despite XFF overlap.
    let b1 = send_stream_request(&app, "key-b", 32000, Some("10.0.0.1")).await;
    assert_eq!(b1.status(), StatusCode::OK);

    drop(a1);
    drop(b1);
    hold.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Sliding-window rate limit: burst > rate_limit rejected atomically, no fixed-window burst.
    let fast_server = MockServer::start(|_| MockReply::ok_json(completion_json("fast"))).await;
    let rate_cfg = ChatGuardConfig {
        rate_limit: 5,
        rate_window: Duration::from_secs(60),
        concurrency_limit: 20,
        ..ChatGuardConfig::default()
    };
    let rate_app =
        app_for_base_url_with_guard(fast_server.base_url(), &[("key-a", "ka", "ua")], rate_cfg)
            .await;
    let results = futures::stream::iter(0..12)
        .map(|_| {
            let app = rate_app.clone();
            async move {
                send_raw_bytes(
                    &app,
                    "key-a",
                    "POST",
                    "/openai/v1/chat/completions",
                    json!({"model": "test-model", "messages": [{"role": "user", "content": "x"}], "stream": false, "max_tokens": 16}).to_string().into_bytes(),
                    &[("X-Forwarded-For", "10.1.1.1")],
                )
                .await
                .status()
            }
        })
        .buffer_unordered(12)
        .collect::<Vec<_>>()
        .await;
    let ok_count = results.iter().filter(|s| **s == StatusCode::OK).count();
    let rejected_count = results
        .iter()
        .filter(|s| **s == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert_eq!(ok_count, 5, "at most rate_limit burst admitted");
    assert_eq!(rejected_count, 7);
    assert_eq!(fast_server.count(), 5);
}

#[tokio::test]
async fn corr_r2_3_concurrency_zero_keeps_timeout_and_two_slot_cap_with_timeout() {
    let saw_disconnect = Arc::new(AtomicBool::new(false));
    let slow_started = Arc::new(AtomicUsize::new(0));
    let two_slow_notify = Arc::new(Notify::new());
    let server = MockServer::start({
        let saw_disconnect = saw_disconnect.clone();
        let slow_started = slow_started.clone();
        let two_slow_notify = two_slow_notify.clone();
        move |req: common::RecordedRequest| {
            let is_slow = String::from_utf8_lossy(&req.body).contains("slow-stall");
            let saw_disconnect = saw_disconnect.clone();
            let slow_started = slow_started.clone();
            let two_slow_notify = two_slow_notify.clone();
            MockReply::raw(move |mut stream| {
                let saw_disconnect = saw_disconnect.clone();
                let slow_started = slow_started.clone();
                let two_slow_notify = two_slow_notify.clone();
                async move {
                    if !is_slow {
                        let body = serde_json::to_vec(&completion_json("fast-ok")).unwrap();
                        let _ = write_simple_response(&mut stream, 200, "application/json", &body)
                            .await;
                        return;
                    }
                    if slow_started.fetch_add(1, Ordering::SeqCst) + 1 >= 2 {
                        two_slow_notify.notify_waiters();
                    }
                    let mut buf = [0u8; 128];
                    tokio::select! {
                        r = stream.read(&mut buf) => {
                            if matches!(r, Ok(0)) || r.is_err() {
                                saw_disconnect.store(true, Ordering::SeqCst);
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_millis(1500)) => {}
                    }
                }
            })
        }
    })
    .await;

    // concurrency_limit = 0 disables ONLY concurrency cap; timeout still applies.
    let cfg0 = ChatGuardConfig {
        concurrency_limit: 0,
        non_stream_timeout: Duration::from_millis(150),
        rate_limit: 0,
        ..ChatGuardConfig::default()
    };
    let app0 = app_for_base_url_with_guard(server.base_url(), &[("k1", "id1", "u1")], cfg0).await;
    let t0 = Instant::now();
    let (st, body) = post_chat(
        &app0,
        "k1",
        json!({"messages": [{"role": "user", "content": "slow-stall"}]}),
    )
    .await;
    let elapsed = t0.elapsed();
    assert_eq!(st, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(body["error"]["code"], json!("upstream_timeout"));
    assert!(
        elapsed >= Duration::from_millis(120) && elapsed < Duration::from_millis(800),
        "timeout fired at {elapsed:?}"
    );
    let (st_fast, _) = post_chat(&app0, "k1", json!({})).await;
    assert_eq!(st_fast, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(saw_disconnect.load(Ordering::SeqCst));

    // Companion concurrency_limit = 2: 3rd gets 429, slow requests still 504 on timeout.
    saw_disconnect.store(false, Ordering::SeqCst);
    let cfg2 = ChatGuardConfig {
        concurrency_limit: 2,
        non_stream_timeout: Duration::from_millis(600),
        rate_limit: 0,
        ..ChatGuardConfig::default()
    };
    let app2 = app_for_base_url_with_guard(server.base_url(), &[("k2", "id2", "u2")], cfg2).await;
    let a1 = {
        let app = app2.clone();
        tokio::spawn(async move {
            post_chat(
                &app,
                "k2",
                json!({"messages": [{"role": "user", "content": "slow-stall"}]}),
            )
            .await
        })
    };
    let a2 = {
        let app = app2.clone();
        tokio::spawn(async move {
            post_chat(
                &app,
                "k2",
                json!({"messages": [{"role": "user", "content": "slow-stall"}]}),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(2), two_slow_notify.notified())
        .await
        .expect("two slow requests should be in flight");
    let (st3, body3) = post_chat(&app2, "k2", json!({})).await;
    assert_eq!(st3, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body3["error"]["code"], json!("concurrency_limit_exceeded"));

    let r1 = a1.await.unwrap();
    let r2 = a2.await.unwrap();
    assert_eq!(r1.0, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(r2.0, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(r1.1["error"]["code"], json!("upstream_timeout"));
    assert_eq!(r2.1["error"]["code"], json!("upstream_timeout"));
}

#[tokio::test]
async fn corr_c_1_secs_zero_config_serves_fast_requests_without_immediate_504() {
    let server = MockServer::start(|_| MockReply::ok_json(completion_json("ok"))).await;
    let cfg = ChatGuardConfig::from_lookup(|k| match k {
        "COWABUNGA_NON_STREAM_TIMEOUT_SECS" => Some("0".to_string()),
        _ => None,
    });
    assert_eq!(cfg.non_stream_timeout, Duration::from_secs(90));
    let app = app_for_base_url_with_guard(server.base_url(), &[("k1", "id1", "u1")], cfg).await;
    let (st, body) = post_chat(&app, "k1", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["choices"][0]["message"]["content"], "ok");
}

#[tokio::test]
async fn corr_c_2_aligned_body_budget_accepts_schema_prompts_and_bounds_oversize() {
    let server = MockServer::start(|_| MockReply::ok_json(completion_json("upstream-ok"))).await;
    let app = app_for_base_url_with_guard(
        server.base_url(),
        &[("k1", "id1", "u1")],
        ChatGuardConfig::default(),
    )
    .await;

    // (1) Prompt > 2 MiB bytes but well inside char budget passes guard AND axum Json limit.
    let over_2m = format!("{}{}", "a".repeat(2 * 1024 * 1024), "tail");
    assert!(over_2m.len() > 2 * 1024 * 1024);
    let raw = serde_json::to_vec(&json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": over_2m}],
        "stream": false
    }))
    .unwrap();
    let before = server.count();
    let resp = send_raw_bytes(&app, "k1", "POST", "/openai/v1/chat/completions", raw, &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(server.count(), before + 1);

    // (2a) Multi-byte CJK prompt at exact schema MAX_PROMPT_CHARS boundary passes.
    let cjk = "\u{6f22}".repeat(MAX_PROMPT_CHARS);
    assert_eq!(cjk.chars().count(), MAX_PROMPT_CHARS);
    let cjk_raw = serde_json::to_vec(&json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": cjk}],
        "stream": true
    }))
    .unwrap();
    assert!(cjk_raw.len() < GUARD_BODY_LIMIT_BYTES);
    assert!(cjk_raw.len() > 2 * 1024 * 1024);
    // Stream request against non-SSE mock returns non-2xx from upstream or error,
    // crucially NOT middleware 413 and not handler 400 validation rejection.
    let before = server.count();
    let resp = send_raw_bytes(
        &app,
        "k1",
        "POST",
        "/openai/v1/chat/completions",
        cjk_raw,
        &[],
    )
    .await;
    assert_ne!(
        resp.status(),
        StatusCode::PAYLOAD_TOO_LARGE,
        "CJK schema prompt must not 413"
    );
    assert_eq!(
        server.count(),
        before + 1,
        "CJK schema prompt must reach upstream"
    );

    // (2b) JSON-escaped control chars (\uXXXX 6-byte expansion) near char budget not 413.
    let ctrl = "\u{1}".repeat(1_200_000);
    let ctrl_raw = serde_json::to_vec(&json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": ctrl}],
        "stream": false
    }))
    .unwrap();
    assert!(ctrl_raw.len() > 2 * 1024 * 1024);
    assert!(ctrl_raw.len() < GUARD_BODY_LIMIT_BYTES);
    let before = server.count();
    let resp = send_raw_bytes(
        &app,
        "k1",
        "POST",
        "/openai/v1/chat/completions",
        ctrl_raw,
        &[],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(server.count(), before + 1);

    // (3) Bodies above the aligned 32 MiB middleware byte cap get clean 413 request_too_large.
    let too_big_str = "z".repeat(GUARD_BODY_LIMIT_BYTES);
    let too_big_raw = serde_json::to_vec(&json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": too_big_str}],
        "stream": false
    }))
    .unwrap();
    assert!(too_big_raw.len() > GUARD_BODY_LIMIT_BYTES);
    let before = server.count();
    let resp = send_raw_bytes(
        &app,
        "k1",
        "POST",
        "/openai/v1/chat/completions",
        too_big_raw,
        &[],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body = body_json(resp).await;
    assert!(body["error"].is_object());
    assert!(body["error"]["message"].is_string());
    assert_eq!(body["error"]["code"], json!("request_too_large"));
    assert_eq!(server.count(), before);
}

// ---------------------------------------------------------------------------
// ThreadStore tests: abuse-new-3, corr-r2-1 / spec-5
// ---------------------------------------------------------------------------

async fn threads_router_with_storage(storage: std::sync::Arc<dyn cowabunga_db::Storage>) -> Router {
    let state =
        AppState::new(storage, Arc::new(ModelRegistry::new())).with_threads(ThreadStore::default());
    cowabunga_api::router::router(std::sync::Arc::new(state))
}

async fn threads_memory_router(num_users: usize) -> Router {
    let storage = MemoryStorage::new();
    for i in 0..num_users {
        storage
            .add_api_key(
                format!("tk-{i}"),
                ApiKeyRecord {
                    id: format!("key-{i}"),
                    user_id: format!("user-{i}"),
                    name: "test".to_string(),
                    scopes: Vec::new(),
                    allowed_models: Vec::new(),
                    allowed_cidrs: Vec::new(),
                    workspace_id: None,
                },
            )
            .await;
    }
    threads_router_with_storage(std::sync::Arc::new(storage)).await
}

async fn create_thread_for(app: &Router, key: &str, meta: Value) -> String {
    let resp = send_req(
        app,
        Some(key),
        "POST",
        "/openai/v1/threads",
        Some(json!({"metadata": meta})),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    body_json(resp).await["id"].as_str().unwrap().to_string()
}

async fn post_thread_message(app: &Router, key: &str, tid: &str, text: &str) -> String {
    let resp = send_req(
        app,
        Some(key),
        "POST",
        &format!("/openai/v1/threads/{tid}/messages"),
        Some(json!({"role": "user", "content": text})),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    body_json(resp).await["id"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abuse_new_3_global_thread_cap_backpressure_never_evicts_other_owners() {
    // libSQL-backed storage with 11 distinct users at default limits (200/owner, 2000 global).
    let path = std::env::temp_dir()
        .join(format!("cb-w13-cap-{}.db", uuid::Uuid::new_v4()))
        .to_string_lossy()
        .to_string();
    let libsql_store = LibsqlStorage::new(LibsqlConfig {
        url: path.clone(),
        auth_token: None,
    })
    .await
    .unwrap();

    let db = libsql::Builder::new_local(&path).build().await.unwrap();
    let conn = db.connect().unwrap();
    for i in 0..11 {
        let raw_key = format!("libsql-user-key-{i}");
        let hash = hex::encode(Sha256::digest(raw_key.as_bytes()));
        let uid = format!("libsql-user-{i}");
        conn.execute(
            "INSERT INTO users (id, email, is_active) VALUES (?1, ?2, TRUE)",
            libsql::params![uid.clone(), format!("{uid}@test.local")],
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO api_keys (id, user_id, key_hash, name, is_active) VALUES (?1, ?2, ?3, 'user-key', TRUE)",
            libsql::params![format!("lkey-{i}"), uid, hash],
        )
        .await
        .unwrap();
    }

    let app = threads_router_with_storage(std::sync::Arc::new(libsql_store)).await;

    // 10 users x 200 threads = 2000 threads fill global cap (default limits, ThreadStore default).
    let mut creations = Vec::new();
    for u in 0..10 {
        for _ in 0..200 {
            creations.push((u, format!("libsql-user-key-{u}")));
        }
    }
    let created: Vec<(usize, String)> = futures::stream::iter(creations)
        .map(|(u, key)| {
            let app = app.clone();
            async move {
                let tid = create_thread_for(&app, &key, json!({"u": u})).await;
                (u, tid)
            }
        })
        .buffer_unordered(64)
        .collect()
        .await;
    assert_eq!(created.len(), 2000);

    // Seed 1 message on every thread so message GET integrity can be checked for all 2000.
    let seeded: Vec<(usize, String, String)> =
        futures::stream::iter(created.clone().into_iter().enumerate())
            .map(|(idx, (u, tid))| {
                let app = app.clone();
                async move {
                    let text = format!("seed-msg-{idx}");
                    let _mid =
                        post_thread_message(&app, &format!("libsql-user-key-{u}"), &tid, &text)
                            .await;
                    (u, tid, text)
                }
            })
            .buffer_unordered(64)
            .collect()
            .await;
    assert_eq!(seeded.len(), 2000);

    // 11th user's first create at full global capacity returns 429 (not evicting victims).
    let flood_resp = send_req(
        &app,
        Some("libsql-user-key-10"),
        "POST",
        "/openai/v1/threads",
        Some(json!({})),
    )
    .await;
    assert_eq!(flood_resp.status(), StatusCode::TOO_MANY_REQUESTS);
    let flood_err = body_json(flood_resp).await;
    assert_eq!(
        flood_err["error"]["code"],
        json!("global_thread_quota_exceeded")
    );
    assert!(flood_err["error"]["message"].is_string());

    // Every one of the 2000 pre-existing threads and its message is still intact (200).
    let verified: usize = futures::stream::iter(seeded.clone().into_iter())
        .map(|(u, tid, text)| {
            let app = app.clone();
            async move {
                let key = format!("libsql-user-key-{u}");
                let r1 = send_req(
                    &app,
                    Some(&key),
                    "GET",
                    &format!("/openai/v1/threads/{tid}"),
                    None,
                )
                .await;
                if r1.status() != StatusCode::OK {
                    return false;
                }
                let r2 = send_req(
                    &app,
                    Some(&key),
                    "GET",
                    &format!("/openai/v1/threads/{tid}/messages?limit=10"),
                    None,
                )
                .await;
                if r2.status() != StatusCode::OK {
                    return false;
                }
                let body = body_json(r2).await;
                let arr = body["data"].as_array().cloned().unwrap_or_default();
                arr.len() == 1
                    && arr[0]["content"][0]["text"]["value"].as_str() == Some(text.as_str())
            }
        })
        .buffer_unordered(64)
        .filter(|ok| futures::future::ready(*ok))
        .count()
        .await;
    assert_eq!(
        verified, 2000,
        "all 2000 pre-existing victim threads/messages survive"
    );

    // Churn test at full global capacity: attacker (u0, full at 200 threads) alternates
    // DELETE own thread and POST new thread -> zero cross-owner deletions.
    let mut current_u0_tid = created.iter().find(|(u, _)| *u == 0).unwrap().1.clone();
    for _ in 0..25 {
        let del = send_req(
            &app,
            Some("libsql-user-key-0"),
            "DELETE",
            &format!("/openai/v1/threads/{current_u0_tid}"),
            None,
        )
        .await;
        assert_eq!(del.status(), StatusCode::OK);
        current_u0_tid = create_thread_for(&app, "libsql-user-key-0", json!({})).await;

        // Spot-check cross-owner victim from owner 5 during churn.
        if let Some((_, victim_tid)) = created.iter().find(|(u, _)| *u == 5) {
            let vr = send_req(
                &app,
                Some("libsql-user-key-5"),
                "GET",
                &format!("/openai/v1/threads/{victim_tid}"),
                None,
            )
            .await;
            assert_eq!(vr.status(), StatusCode::OK);
        }
    }

    // Exact owner-aware verification of all non-attacker threads after churn.
    let owner_threads: Vec<(usize, String)> = seeded
        .into_iter()
        .filter(|(u, _, _)| *u != 0)
        .map(|(u, tid, _)| (u, tid))
        .collect();
    let all_owner_ok: usize = futures::stream::iter(owner_threads)
        .map(|(u, tid)| {
            let app = app.clone();
            async move {
                let r = send_req(
                    &app,
                    Some(&format!("libsql-user-key-{u}")),
                    "GET",
                    &format!("/openai/v1/threads/{tid}"),
                    None,
                )
                .await;
                usize::from(r.status() == StatusCode::OK)
            }
        })
        .buffer_unordered(64)
        .collect::<Vec<usize>>()
        .await
        .into_iter()
        .sum::<usize>();
    assert_eq!(
        all_owner_ok, 1800,
        "zero cross-owner threads deleted by churn"
    );

    drop(app);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corr_r2_1_and_spec_5_before_cursor_adjacent_page_messages_and_threads() {
    for order in ["desc", "asc"] {
        // 1) Messages pagination with 12 items and limit=4.
        let app = threads_memory_router(2).await;
        let tid = create_thread_for(&app, "tk-0", json!({})).await;
        let mut content_to_id = Vec::new();
        for i in 0..12 {
            let mid = post_thread_message(&app, "tk-0", &tid, &format!("m{i}")).await;
            content_to_id.push((format!("m{i}"), mid));
        }
        let ordered_ids: Vec<String> = if order == "desc" {
            content_to_id
                .iter()
                .rev()
                .map(|(_, id)| id.clone())
                .collect()
        } else {
            content_to_id.iter().map(|(_, id)| id.clone()).collect()
        };

        let base = format!("/openai/v1/threads/{tid}/messages?limit=4&order={order}");
        let p1 = body_json(send_req(&app, Some("tk-0"), "GET", &base, None).await).await;
        let p1_ids = ids_of(&p1);
        assert_eq!(p1_ids, ordered_ids[0..4]);
        assert_eq!(p1["has_more"], json!(true));

        let p2_uri = format!("{base}&after={}", p1["last_id"].as_str().unwrap());
        let p2 = body_json(send_req(&app, Some("tk-0"), "GET", &p2_uri, None).await).await;
        let p2_ids = ids_of(&p2);
        assert_eq!(p2_ids, ordered_ids[4..8]);
        assert_eq!(p2["has_more"], json!(true));

        let p3_uri = format!("{base}&after={}", p2["last_id"].as_str().unwrap());
        let p3 = body_json(send_req(&app, Some("tk-0"), "GET", &p3_uri, None).await).await;
        let p3_ids = ids_of(&p3);
        assert_eq!(p3_ids, ordered_ids[8..12]);
        assert_eq!(p3["has_more"], json!(false));

        // Round-trip back via before=<current_page.first_id> without after.
        let b2_uri = format!("{base}&before={}", p3["first_id"].as_str().unwrap());
        let b2 = body_json(send_req(&app, Some("tk-0"), "GET", &b2_uri, None).await).await;
        assert_eq!(ids_of(&b2), p2_ids);
        assert_eq!(b2["has_more"], json!(true));

        let b1_uri = format!("{base}&before={}", b2["first_id"].as_str().unwrap());
        let b1 = body_json(send_req(&app, Some("tk-0"), "GET", &b1_uri, None).await).await;
        assert_eq!(ids_of(&b1), p1_ids);
        assert_eq!(b1["has_more"], json!(false));
        assert_eq!(b1["first_id"], json!(p1_ids[0]));
        assert_eq!(b1["last_id"], json!(p1_ids[3]));

        // Wide bounded after+before window wider than limit=3.
        let wide_uri = format!(
            "/openai/v1/threads/{tid}/messages?order=asc&limit=3&after={}&before={}",
            ordered_ids_asc(&content_to_id, "asc")[1],
            ordered_ids_asc(&content_to_id, "asc")[10]
        );
        let wide = body_json(send_req(&app, Some("tk-0"), "GET", &wide_uri, None).await).await;
        let asc_all = ordered_ids_asc(&content_to_id, "asc");
        // Window start = idx(1)+1 = 2, end = idx(10) = 10; slice_end=10, slice_start=max(2, 7)=7 -> indices 7..10.
        assert_eq!(ids_of(&wide), asc_all[7..10].to_vec());
        assert_eq!(wide["has_more"], json!(true));

        // 2) Threads list pagination with 12 threads and limit=4, plus another owner's noise.
        let t_app = threads_memory_router(2).await;
        let mut t_ids = Vec::new();
        for i in 0..12 {
            let t = create_thread_for(&t_app, "tk-0", json!({"idx": i})).await;
            t_ids.push(t);
        }
        create_thread_for(&t_app, "tk-1", json!({})).await;
        let ordered_t: Vec<String> = if order == "desc" {
            t_ids.iter().rev().cloned().collect()
        } else {
            t_ids.clone()
        };
        let tbase = format!("/openai/v1/threads?limit=4&order={order}");
        let tp1 = body_json(send_req(&t_app, Some("tk-0"), "GET", &tbase, None).await).await;
        let tp2 = body_json(
            send_req(
                &t_app,
                Some("tk-0"),
                "GET",
                &format!("{tbase}&after={}", tp1["last_id"].as_str().unwrap()),
                None,
            )
            .await,
        )
        .await;
        let tp3 = body_json(
            send_req(
                &t_app,
                Some("tk-0"),
                "GET",
                &format!("{tbase}&after={}", tp2["last_id"].as_str().unwrap()),
                None,
            )
            .await,
        )
        .await;
        assert_eq!(ids_of(&tp1), ordered_t[0..4]);
        assert_eq!(ids_of(&tp2), ordered_t[4..8]);
        assert_eq!(ids_of(&tp3), ordered_t[8..12]);
        assert_eq!(tp3["has_more"], json!(false));

        let tb2 = body_json(
            send_req(
                &t_app,
                Some("tk-0"),
                "GET",
                &format!("{tbase}&before={}", tp3["first_id"].as_str().unwrap()),
                None,
            )
            .await,
        )
        .await;
        let tb1 = body_json(
            send_req(
                &t_app,
                Some("tk-0"),
                "GET",
                &format!("{tbase}&before={}", tb2["first_id"].as_str().unwrap()),
                None,
            )
            .await,
        )
        .await;
        assert_eq!(ids_of(&tb2), ids_of(&tp2));
        assert_eq!(tb2["has_more"], json!(true));
        assert_eq!(ids_of(&tb1), ids_of(&tp1));
        assert_eq!(tb1["has_more"], json!(false));

        // Wide bounded window for threads list too.
        let tw_uri = format!(
            "{tbase}&limit=3&after={}&before={}",
            ordered_t[1], ordered_t[10]
        );
        let tw = body_json(send_req(&t_app, Some("tk-0"), "GET", &tw_uri, None).await).await;
        assert_eq!(ids_of(&tw), ordered_t[7..10].to_vec());
        assert_eq!(tw["has_more"], json!(true));

        // 3) C's exact 6-item limit=2 desc example for messages (['m4','m3'] for before=P3.first_id).
        if order == "desc" {
            let s_app = threads_memory_router(1).await;
            let stid = create_thread_for(&s_app, "tk-0", json!({})).await;
            for i in 1..=6 {
                post_thread_message(&s_app, "tk-0", &stid, &format!("m{i}")).await;
            }
            let mbase = format!("/openai/v1/threads/{stid}/messages?limit=2");
            let sp1 = body_json(send_req(&s_app, Some("tk-0"), "GET", &mbase, None).await).await;
            let sp2 = body_json(
                send_req(
                    &s_app,
                    Some("tk-0"),
                    "GET",
                    &format!("{mbase}&after={}", sp1["last_id"].as_str().unwrap()),
                    None,
                )
                .await,
            )
            .await;
            let sp3 = body_json(
                send_req(
                    &s_app,
                    Some("tk-0"),
                    "GET",
                    &format!("{mbase}&after={}", sp2["last_id"].as_str().unwrap()),
                    None,
                )
                .await,
            )
            .await;
            let sb2 = body_json(
                send_req(
                    &s_app,
                    Some("tk-0"),
                    "GET",
                    &format!("{mbase}&before={}", sp3["first_id"].as_str().unwrap()),
                    None,
                )
                .await,
            )
            .await;
            let texts: Vec<&str> = sb2["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["content"][0]["text"]["value"].as_str().unwrap())
                .collect();
            assert_eq!(texts, vec!["m4", "m3"]);
            assert_eq!(sb2["has_more"], json!(true));
            assert_eq!(sb2["first_id"], json!(sb2["data"][0]["id"]));
            assert_eq!(sb2["last_id"], json!(sb2["data"][1]["id"]));
        }
    }
}

fn ids_of(page: &Value) -> Vec<String> {
    page["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap().to_string())
        .collect()
}

fn ordered_ids_asc(content_to_id: &[(String, String)], _order: &str) -> Vec<String> {
    content_to_id.iter().map(|(_, id)| id.clone()).collect()
}

const SDK_PAGINATION_SCRIPT: &str = r#"
const mod = require(process.env.CB_OPENAI_MOD);
const OpenAI = mod.default || mod;
const client = new OpenAI({
  apiKey: process.env.CB_API_KEY,
  baseURL: process.env.CB_BASE_URL,
});

const more = (pg) => pg.body.has_more;
const firstId = (pg) => pg.body.first_id || (pg.data[0] && pg.data[0].id);
const lastId = (pg) => pg.body.last_id || (pg.data[pg.data.length - 1] && pg.data[pg.data.length - 1].id);

(async () => {
  for (const order of ['desc', 'asc']) {
    const t = await client.beta.threads.create({});
    try {
      for (let i = 0; i < 12; i++) {
        await client.beta.threads.messages.create(t.id, { role: 'user', content: 'msg-' + i });
      }
      const p1 = await client.beta.threads.messages.list(t.id, { limit: 4, order });
      const p2 = await client.beta.threads.messages.list(t.id, { limit: 4, order, after: lastId(p1) });
      const p3 = await client.beta.threads.messages.list(t.id, { limit: 4, order, after: lastId(p2) });
      if (p1.data.length !== 4 || p2.data.length !== 4 || p3.data.length !== 4) {
        throw new Error('unexpected page lengths');
      }
      if (more(p3) !== false || more(p2) !== true) throw new Error('has_more wrong on p2/p3');
      const allForward = [...p1.data, ...p2.data, ...p3.data].map(m => m.id);
      if (new Set(allForward).size !== 12) throw new Error('forward pages duplicated or skipped items');

      // messages.list(tid, { limit, before }) adjacent-page assertions.
      const b2 = await client.beta.threads.messages.list(t.id, { limit: 4, order, before: firstId(p3) });
      const b1 = await client.beta.threads.messages.list(t.id, { limit: 4, order, before: firstId(b2) });
      const eqIds = (a, b) => JSON.stringify(a.map(x => x.id)) === JSON.stringify(b.map(x => x.id));
      if (!eqIds(b2.data, p2.data)) throw new Error('before did not return adjacent P2');
      if (!eqIds(b1.data, p1.data)) throw new Error('second before did not return P1');
      if (more(b2) !== true || more(b1) !== false) throw new Error('backwards has_more wrong');
      if (firstId(b2) !== b2.data[0].id || lastId(b2) !== b2.data[b2.data.length - 1].id) {
        throw new Error('first_id/last_id mismatch on b2');
      }

      // Manual before pagination loop must terminate with no repeats.
      const seen = [];
      let cur = b2;
      seen.push(...cur.data.map(m => m.id));
      let steps = 0;
      while (more(cur) && steps < 10) {
        cur = await client.beta.threads.messages.list(t.id, { limit: 4, order, before: firstId(cur) });
        seen.push(...cur.data.map(m => m.id));
        steps++;
      }
      if (more(cur) || new Set(seen).size !== 8 || seen.length !== 8) {
        throw new Error('manual before loop failed to terminate cleanly');
      }

      // SDK async iterator (auto pagination) must terminate with no repeats or skips.
      const iterAll = [];
      for await (const item of client.beta.threads.messages.list(t.id, { limit: 4, order })) {
        iterAll.push(item.id);
        if (iterAll.length > 50) throw new Error('auto iterator did not terminate');
      }
      if (iterAll.length !== 12 || new Set(iterAll).size !== 12 || !eqIds(iterAll.map(id => ({ id })), p1.data.concat(p2.data, p3.data))) {
        throw new Error('auto iterator items wrong: ' + JSON.stringify(iterAll));
      }

    } finally {
      await client.beta.threads.del(t.id);
    }
  }

  // Structured 404 error.message check through SDK.
  let got404 = false;
  try {
    await client.beta.threads.messages.list('thread_missing_sdk_check', { limit: 1 });
  } catch (err) {
    if (err.status === 404 && err.error && typeof err.error.message === 'string') {
      got404 = true;
    } else {
      throw err;
    }
  }
  if (!got404) throw new Error('missing thread did not yield 404 error.message');

  console.log('OPENAI_4582_PAGINATION_OK');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spec_5_openai_4_58_2_sdk_pagination_and_termination() {
    let Some(sdk_dir) = common::openai_sdk_4_58_module_dir().await else {
        eprintln!(
            "openai@4.58.2 npm SDK unavailable in this environment; skipping optional JS SDK pagination smoke check"
        );
        return;
    };

    let app = threads_memory_router(1).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let node_fut = tokio::process::Command::new("node")
        .arg("-e")
        .arg(SDK_PAGINATION_SCRIPT)
        .env("CB_OPENAI_MOD", &sdk_dir)
        .env("CB_BASE_URL", format!("http://{addr}/openai/v1"))
        .env("CB_API_KEY", "tk-0")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let script = tokio::time::timeout(Duration::from_secs(60), node_fut)
        .await
        .expect("node pagination script timed out")
        .expect("node binary must run");
    server_handle.abort();
    assert!(
        script.status.success(),
        "openai@4.58.2 script failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&script.stdout),
        String::from_utf8_lossy(&script.stderr)
    );
    assert!(
        String::from_utf8_lossy(&script.stdout).contains("OPENAI_4582_PAGINATION_OK"),
        "stdout: {}",
        String::from_utf8_lossy(&script.stdout)
    );
}
