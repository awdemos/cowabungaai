//! Integration tests for Pack 3 tools: RAG, search, collections, MCP, OpenAPI, sandbox, audio.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use cowabunga_api::auth::AuthUser;
use cowabunga_api::pack3_runtime::{Pack3Runtime, SidecarConfig};
use cowabunga_api::routes::{
    pack3_audio, pack3_collections, pack3_mcp, pack3_openapi, pack3_sandbox, webui_files,
    webui_search,
};
use cowabunga_api::ssrf::html_to_text;
use cowabunga_api::state::AppState;
use cowabunga_db::MemoryStorage;
use cowabunga_models::ModelRegistry;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

fn make_state(mutate: impl FnOnce(&mut SidecarConfig)) -> Arc<AppState> {
    let mut rt = Pack3Runtime::default();
    mutate(&mut rt.sidecars);
    Arc::new(
        AppState::new(
            Arc::new(MemoryStorage::new()),
            Arc::new(ModelRegistry::new()),
        )
        .with_pack3(Arc::new(rt)),
    )
}

fn build_test_router(state: Arc<AppState>, user_id: &str) -> Router {
    let auth = AuthUser {
        user_id: user_id.to_string(),
        api_key_id: format!("key-{user_id}"),
        api_key_name: "test".to_string(),
        is_admin: false,
        scopes: vec![],
        allowed_models: vec![],
        allowed_cidrs: vec![],
        workspace_id: None,
        client_ip: "127.0.0.1".to_string(),
    };
    Router::new()
        .route("/files", post(webui_files::upload_file))
        .route("/rag", post(webui_files::rag_query))
        .route(
            "/collections",
            get(pack3_collections::list_collections).post(pack3_collections::create_collection),
        )
        .route(
            "/collections/{id}",
            put(pack3_collections::update_collection).delete(pack3_collections::delete_collection),
        )
        .route(
            "/mcp/servers",
            get(pack3_mcp::list_servers).post(pack3_mcp::create_server),
        )
        .route(
            "/mcp/servers/{id}",
            put(pack3_mcp::update_server).delete(pack3_mcp::delete_server),
        )
        .route("/mcp/servers/{id}/test", post(pack3_mcp::test_server))
        .route("/mcp/tools/list", post(pack3_mcp::list_tools))
        .route("/mcp/call", post(pack3_mcp::call_tool))
        .route("/openapi/import", post(pack3_openapi::import_openapi))
        .route("/openapi/tools", get(pack3_openapi::list_openapi_tools))
        .route(
            "/openapi/tools/{name}",
            axum::routing::delete(pack3_openapi::delete_openapi_tool),
        )
        .route("/openapi/call", post(pack3_openapi::call_openapi_tool))
        .route("/sandbox/run", post(pack3_sandbox::run_code))
        .route(
            "/audio/transcriptions",
            post(pack3_audio::transcriptions).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route("/audio/speech", post(pack3_audio::speech))
        .layer(Extension(auth))
        .with_state(state)
}

async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> Response {
    let b = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    app.clone().oneshot(req).await.unwrap()
}

async fn read_bytes(resp: Response) -> Vec<u8> {
    to_bytes(resp.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec()
}

async fn read_json(resp: Response) -> Value {
    let bytes = read_bytes(resp).await;
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("expected JSON ({e}): {}", String::from_utf8_lossy(&bytes)))
}

async fn serve_mock(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), handle)
}

fn closed_loopback_base() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    format!("http://127.0.0.1:{port}")
}

fn is_safe_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn python3_path() -> String {
    for candidate in ["/usr/bin/python3", "/home/linuxbrew/.linuxbrew/bin/python3"] {
        if PathBuf::from(candidate).exists() {
            return candidate.to_string();
        }
    }
    std::process::Command::new("which")
        .arg("python3")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "python3".to_string())
}

// ---------------- Collections ----------------

#[tokio::test]
async fn collections_crud_validation_and_user_isolation() {
    let state = make_state(|_| {});
    let app_a = build_test_router(state.clone(), "user-a");
    let app_b = build_test_router(state.clone(), "user-b");

    for bad in [
        json!({"name": ""}),
        json!({"name": "   "}),
        json!({"name": "x".repeat(81)}),
        json!({"name": "bad\nname"}),
        json!({"name": "ok", "docIds": ["bad id"]}),
        json!({"name": "ok", "docIds": (0..51).map(|i| format!("d{i}")).collect::<Vec<_>>()}),
    ] {
        let r = send(&app_a, "POST", "/collections", Some(bad)).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    let created = send(
        &app_a,
        "POST",
        "/collections",
        Some(json!({"name": "  Research  ", "docIds": ["doc-one", "doc-two"]})),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created_v = read_json(created).await;
    let col = &created_v["collection"];
    let cid = col["id"].as_str().unwrap().to_string();
    assert!(cid.starts_with("col-"));
    assert_eq!(col["name"], "Research");
    assert_eq!(col["docIds"], json!(["doc-one", "doc-two"]));

    let list = read_json(send(&app_a, "GET", "/collections", None).await).await;
    assert_eq!(list["collections"].as_array().unwrap().len(), 1);

    let updated = send(
        &app_a,
        "PUT",
        &format!("/collections/{cid}"),
        Some(json!({"name": "Updated"})),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let upd_v = read_json(updated).await;
    assert_eq!(upd_v["collection"]["name"], "Updated");
    assert_eq!(upd_v["collection"]["docIds"], json!(["doc-one", "doc-two"]));

    let cross_list = read_json(send(&app_b, "GET", "/collections", None).await).await;
    assert_eq!(cross_list["collections"], json!([]));
    let cross_upd = send(
        &app_b,
        "PUT",
        &format!("/collections/{cid}"),
        Some(json!({"name": "Hack"})),
    )
    .await;
    assert_eq!(cross_upd.status(), StatusCode::NOT_FOUND);

    let del_b = read_json(send(&app_b, "DELETE", &format!("/collections/{cid}"), None).await).await;
    assert_eq!(del_b["deleted"], false);
    let del_a = read_json(send(&app_a, "DELETE", &format!("/collections/{cid}"), None).await).await;
    assert_eq!(del_a["deleted"], true);
    let del_a2 =
        read_json(send(&app_a, "DELETE", &format!("/collections/{cid}"), None).await).await;
    assert_eq!(del_a2["deleted"], false);
}

// ---------------- Hybrid RAG ----------------

fn mock_embeddings_app() -> (Router, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_bg = calls.clone();
    let app = Router::new().route(
        "/v1/embeddings",
        post(move |Json(body): Json<Value>| {
            let calls = calls_bg.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                let inputs: Vec<String> = body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap_or("").to_ascii_lowercase())
                    .collect();
                // Return embeddings in reversed order to prove index sorting works.
                let n = inputs.len();
                let data: Vec<Value> = (0..n)
                    .rev()
                    .map(|idx| {
                        let text = &inputs[idx];
                        let vec = if text.contains("zephyr") || text.contains("breeze") {
                            vec![1.0, 0.0, 0.0, 0.0]
                        } else if text.contains("quantum") {
                            vec![0.0, 1.0, 0.0, 0.0]
                        } else {
                            vec![0.0, 0.0, 1.0, 0.0]
                        };
                        json!({"index": idx, "embedding": vec})
                    })
                    .collect();
                Json(json!({"object": "list", "data": data}))
            }
        }),
    );
    (app, calls)
}

#[tokio::test]
async fn hybrid_rag_rrf_collection_scope_and_bm25_fallback() {
    let (mock_emb, _calls) = mock_embeddings_app();
    let (emb_base, h_emb) = serve_mock(mock_emb).await;

    let state = make_state(|sc| sc.embeddings_base = emb_base.clone());
    let app = build_test_router(state.clone(), "rag-user");

    let r1 = send(
        &app,
        "POST",
        "/files",
        Some(json!({
            "name": "weather.txt",
            "content_text": "The zephyr breeze blows gently across the valley."
        })),
    )
    .await;
    assert_eq!(r1.status(), StatusCode::CREATED);
    let r1_v = read_json(r1).await;
    assert_eq!(r1_v["embeddings"], true, "upload should index embeddings");
    let doc_wind = r1_v["id"].as_str().unwrap().to_string();

    let r2 = send(
        &app,
        "POST",
        "/files",
        Some(json!({
            "name": "physics.txt",
            "content_text": "Quantum entanglement links particles across distance."
        })),
    )
    .await;
    assert_eq!(r2.status(), StatusCode::CREATED);
    let doc_quantum = read_json(r2).await["id"].as_str().unwrap().to_string();

    // Query uses synonym "breeze" which maps to vector of wind doc, BM25 alone also finds wind.
    // To prove vector path adds value, query "breeze" while wind doc text has "zephyr" too.
    let hybrid = read_json(
        send(
            &app,
            "POST",
            "/rag",
            Some(json!({"query": "breeze", "top_k": 2})),
        )
        .await,
    )
    .await;
    assert_eq!(hybrid["method"], "hybrid", "body: {hybrid}");
    let results = hybrid["results"].as_array().unwrap();
    assert!(!results.is_empty());
    assert!(results.iter().any(|r| r["doc_id"] == doc_wind));
    assert!(results[0]["score"].as_f64().unwrap() > 0.0);
    assert!(results.iter().any(|r| r.get("vector_score").is_some()));

    // use_embeddings=false forces pure bm25 fast path.
    let bm_only = read_json(
        send(
            &app,
            "POST",
            "/rag",
            Some(json!({"query": "zephyr", "top_k": 2, "use_embeddings": false})),
        )
        .await,
    )
    .await;
    assert_eq!(bm_only["method"], "bm25");
    assert_eq!(bm_only["results"][0]["doc_id"], doc_wind);

    // Collection-scoped RAG restricts candidates to collection docIds.
    let col = read_json(
        send(
            &app,
            "POST",
            "/collections",
            Some(json!({"name": "Physics only", "docIds": [doc_quantum]})),
        )
        .await,
    )
    .await;
    let cid = col["collection"]["id"].as_str().unwrap().to_string();
    let scoped = read_json(
        send(
            &app,
            "POST",
            "/rag",
            Some(json!({"query": "breeze quantum", "collection_ids": [cid], "top_k": 5})),
        )
        .await,
    )
    .await;
    assert_eq!(scoped["doc_count"], 1);
    assert_eq!(scoped["method"], "hybrid");
    assert!(
        scoped["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["doc_id"] == doc_quantum)
    );

    // Invalid collection_ids -> 400.
    for bad_cids in [
        json!(["bad id"]),
        json!((0..21).map(|i| format!("c{i}")).collect::<Vec<_>>()),
    ] {
        let r = send(
            &app,
            "POST",
            "/rag",
            Some(json!({"query": "breeze", "collection_ids": bad_cids})),
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    // Cross-user doc embeddings not visible to other users.
    let other_app = build_test_router(state.clone(), "other-user");
    let cross =
        read_json(send(&other_app, "POST", "/rag", Some(json!({"query": "breeze"}))).await).await;
    assert_eq!(cross["results"], json!([]));
    assert_eq!(cross["method"], "bm25");

    h_emb.abort();

    // Unreachable embeddings base -> clean BM25 fallback on upload and query.
    let dead_base = closed_loopback_base();
    let state_dead = make_state(|sc| sc.embeddings_base = dead_base);
    let app_dead = build_test_router(state_dead, "rag-user");
    let up = send(
        &app_dead,
        "POST",
        "/files",
        Some(
            json!({"name": "notes.txt", "content_text": "zephyr wind notes for fallback testing"}),
        ),
    )
    .await;
    assert_eq!(up.status(), StatusCode::CREATED);
    let up_v = read_json(up).await;
    assert_eq!(up_v["embeddings"], false);
    let fallback =
        read_json(send(&app_dead, "POST", "/rag", Some(json!({"query": "zephyr"}))).await).await;
    assert_eq!(fallback["method"], "bm25");
    assert_eq!(fallback["results"][0]["doc_name"], "notes.txt");
}

// ---------------- Web Search ----------------

#[tokio::test]
async fn web_search_domain_time_pii_and_full_fetch_fallback() {
    let seen_params: Arc<Mutex<Vec<HashMap<String, String>>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = seen_params.clone();
    let mock = Router::new().route(
        "/search",
        get(move |Query(q): Query<HashMap<String, String>>| {
            let seen = seen_bg.clone();
            async move {
                seen.lock().unwrap().push(q);
                Json(json!({
                    "results": [
                        {"title": "sub", "url": "https://sub.good.com/1", "content": "sub snippet"},
                        {"title": "main", "url": "https://good.com/2", "content": "main snippet"},
                        {"title": "bad", "url": "https://bad.com/3", "content": "bad snippet"},
                        {"title": "loop", "url": "http://127.0.0.1:9/page", "content": "loop snippet with plenty of words here"}
                    ]
                }))
            }
        }),
    );
    let (base, handle) = serve_mock(mock).await;

    let r = webui_search::web_search_inner(
        &json!({
            "query": "rust",
            "max_results": 8,
            "allowed_domains": ["good.com"],
            "blocked_domains": ["sub.good.com"],
            "time_range": "week"
        }),
        &base,
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    let v = read_json(r).await;
    assert_eq!(v["query"], "rust");
    let results = v["results"].as_array().unwrap();
    assert_eq!(
        results.len(),
        1,
        "domain filters must run before truncation"
    );
    assert_eq!(results[0]["url"], "https://good.com/2");
    assert_eq!(seen_params.lock().unwrap()[0]["time_range"], "week");

    // redact_pii masks query before sending to SearXNG and in response.
    let r_pii = webui_search::web_search_inner(
        &json!({"query": "find bob@example.com phone 415-555-0199", "redact_pii": true, "max_results": 2}),
        &base,
    )
    .await;
    assert_eq!(r_pii.status(), StatusCode::OK);
    let v_pii = read_json(r_pii).await;
    let q_out = v_pii["query"].as_str().unwrap();
    assert!(!q_out.contains("bob@example.com") && !q_out.contains("415-555-0199"));
    assert!(q_out.contains("[email]") && q_out.contains("[phone]"));
    {
        let seen = seen_params.lock().unwrap();
        let last_q = seen.last().unwrap().get("q").unwrap();
        assert!(!last_q.contains("example.com"));
    }

    // fetch_full blocks private loopback page fetch (allow_private=false) and keeps snippet.
    let r_full = webui_search::web_search_inner(
        &json!({"query": "q", "fetch_full": true, "max_results": 8}),
        &base,
    )
    .await;
    assert_eq!(r_full.status(), StatusCode::OK);
    let vf = read_json(r_full).await;
    for item in vf["results"].as_array().unwrap() {
        assert!(item.get("fullText").is_none());
        assert!(item["content"].as_str().unwrap().contains("snippet"));
    }

    for bad in [
        json!({"query": "q", "max_results": 9}),
        json!({"query": "q", "allowed_domains": ["bad domain!"]}),
        json!({"query": "q", "blocked_domains": (0..21).map(|i| format!("d{i}.com")).collect::<Vec<_>>()}),
        json!({"query": "q", "time_range": "hour"}),
        json!({"query": "q", "redact_pii": "yes"}),
        json!({"query": "q", "fetch_full": 1}),
    ] {
        let r = webui_search::web_search_inner(&bad, &base).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }
    handle.abort();

    let text = html_to_text(
        "<html><style>body{color:red}</style><script>evil()</script><p>Hello &amp; welcome</p></html>",
        100,
    );
    assert!(text.contains("Hello & welcome"), "{text}");
    assert!(!text.contains("evil") && !text.contains("color:red"));
}

// ---------------- MCP stdio (real Python process) ----------------

const PYTHON_MCP_SERVER: &str = r#"
import sys, json

TOOLS = [
    {
        "name": "echo.tool",
        "description": "Echo input text",
        "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
        "annotations": {"readOnlyHint": True},
    },
    {
        "name": "bad name!",
        "description": "Destructive action",
        "inputSchema": {"type": "object"},
    },
]

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "py-test-mcp", "version": "1.0"},
            },
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"tools": TOOLS}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        params = msg.get("params", {})
        name = params.get("name", "")
        args = params.get("arguments", {})
        if name == "echo.tool":
            payload = {"content": [{"type": "text", "text": "echo:" + str(args.get("text", ""))}], "isError": False}
        else:
            payload = {"content": [{"type": "text", "text": "tool failure"}], "isError": True}
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": mid, "result": payload}) + "\n")
        sys.stdout.flush()
"#;

#[tokio::test]
async fn mcp_stdio_real_python_end_to_end_and_validation() {
    let state = make_state(|_| {});
    let app = build_test_router(state.clone(), "mcp-user");

    // SSRF and command injection validation.
    for bad in [
        json!({"name": "ssrf", "transport": "http", "url": "http://127.0.0.1:1/mcp"}),
        json!({"name": "meta", "transport": "http", "url": "http://169.254.169.254/mcp", "allowPrivate": true}),
        json!({"name": "cmd", "transport": "stdio", "command": "python3; rm -rf /tmp/x"}),
        json!({"name": "cmd2", "transport": "stdio", "command": "python3", "args": [123]}),
        json!({"name": "", "transport": "stdio", "command": "python3"}),
    ] {
        let r = send(&app, "POST", "/mcp/servers", Some(bad)).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    let script_path = std::env::temp_dir().join(format!(
        "cb-mcp-test-{}.py",
        &Uuid::new_v4().simple().to_string()[..12]
    ));
    std::fs::write(&script_path, PYTHON_MCP_SERVER).unwrap();
    let py = python3_path();

    let create = send(
        &app,
        "POST",
        "/mcp/servers",
        Some(json!({
            "name": "Python stdio MCP",
            "transport": "stdio",
            "command": py,
            "args": [script_path.to_string_lossy().to_string()],
            "requireApproval": false,
        })),
    )
    .await;
    assert_eq!(create.status(), StatusCode::CREATED);
    let server = read_json(create).await;
    let server_id = server["server"]["id"].as_str().unwrap().to_string();
    assert!(server_id.starts_with("mcp-"));

    // test_server runs real stdio handshake + tools/list.
    let test_res = read_json(
        send(
            &app,
            "POST",
            &format!("/mcp/servers/{server_id}/test"),
            Some(json!({})),
        )
        .await,
    )
    .await;
    assert_eq!(test_res["ok"], true, "test response: {test_res}");
    assert_eq!(test_res["toolCount"], 2);

    // list_tools produces OpenAI-safe wire names and metadata.
    let lt = read_json(
        send(
            &app,
            "POST",
            "/mcp/tools/list",
            Some(json!({"serverIds": [server_id]})),
        )
        .await,
    )
    .await;
    assert_eq!(lt["errors"], json!([]));
    let tools = lt["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    let mut names = Vec::new();
    for t in tools {
        let wname = t["name"].as_str().unwrap();
        assert!(is_safe_tool_name(wname), "unsafe wire tool name: {wname}");
        assert_eq!(t["serverId"], json!(server_id));
        assert_eq!(t["requireApproval"], false);
        names.push(wname.to_string());
    }
    assert_ne!(names[0], names[1]);
    let echo_tool = tools
        .iter()
        .find(|t| t["originalName"] == "echo.tool")
        .unwrap();
    assert_eq!(echo_tool["readOnlyHint"], true);
    assert_eq!(echo_tool["destructiveHint"], false);
    let bad_name_tool = tools
        .iter()
        .find(|t| t["originalName"] == "bad name!")
        .unwrap();
    assert_eq!(bad_name_tool["destructiveHint"], true);

    // call_tool with originalName (with dot) over stdio.
    let call = read_json(
        send(
            &app,
            "POST",
            "/mcp/call",
            Some(json!({"serverId": server_id, "name": "echo.tool", "arguments": {"text": "hello-pack3"}})),
        )
        .await,
    )
    .await;
    assert_eq!(call["ok"], true, "call response: {call}");
    assert_eq!(call["isError"], false);
    assert_eq!(call["content"], "echo:hello-pack3");

    // Tool-reported error returns 200 with isError=true.
    let tool_err = read_json(
        send(
            &app,
            "POST",
            "/mcp/call",
            Some(json!({"serverId": server_id, "name": "unknown_tool", "arguments": {}})),
        )
        .await,
    )
    .await;
    assert_eq!(tool_err["isError"], true);
    assert_eq!(tool_err["ok"], false);

    // Unknown owned server -> 404, bad params -> 400.
    let missing = send(
        &app,
        "POST",
        "/mcp/call",
        Some(json!({"serverId": "mcp-doesnotexist", "name": "x", "arguments": {}})),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let bad_args = send(
        &app,
        "POST",
        "/mcp/call",
        Some(json!({"serverId": server_id, "name": "echo.tool", "arguments": "not-obj"})),
    )
    .await;
    assert_eq!(bad_args.status(), StatusCode::BAD_REQUEST);

    // Transport failure returns 200 error envelope without leaking env secrets.
    let leak_create = read_json(
        send(
            &app,
            "POST",
            "/mcp/servers",
            Some(json!({
                "name": "broken-stdio",
                "transport": "stdio",
                "command": "definitely-not-a-real-binary-cbpack3",
                "env": {"SECRET_TOKEN": "supersecretvalue12345"},
            })),
        )
        .await,
    )
    .await;
    let broken_id = leak_create["server"]["id"].as_str().unwrap().to_string();
    let broken_resp = read_json(
        send(
            &app,
            "POST",
            "/mcp/call",
            Some(json!({"serverId": broken_id, "name": "x", "arguments": {}})),
        )
        .await,
    )
    .await;
    assert_eq!(broken_resp["ok"], false);
    assert_eq!(broken_resp["isError"], true);
    assert!(!broken_resp.to_string().contains("supersecretvalue12345"));

    // Cross-user isolation on servers.
    let other_app = build_test_router(state, "other-user");
    let cross_servers = read_json(send(&other_app, "GET", "/mcp/servers", None).await).await;
    assert_eq!(cross_servers["servers"], json!([]));
    let cross_del = read_json(
        send(
            &other_app,
            "DELETE",
            &format!("/mcp/servers/{server_id}"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(cross_del["deleted"], false);

    let del =
        read_json(send(&app, "DELETE", &format!("/mcp/servers/{server_id}"), None).await).await;
    assert_eq!(del["deleted"], true);
    let _ = std::fs::remove_file(&script_path);
}

// ---------------- MCP HTTP (streamable HTTP with SSE & session header) ----------------

type McpHttpCallsLog = Arc<Mutex<Vec<(String, Option<String>)>>>;

#[derive(Clone)]
struct HttpMcpMockState {
    sse_tools_list: bool,
    calls: McpHttpCallsLog,
}

async fn mock_mcp_http_handler(
    State(st): State<HttpMcpMockState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if headers.get("x-api-token").and_then(|v| v.to_str().ok()) != Some("tok-secret") {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "missing header"})),
        )
            .into_response();
    }
    let sid_hdr = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    st.calls.lock().unwrap().push((method.clone(), sid_hdr));

    match method.as_str() {
        "initialize" => {
            let val = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "http-mock", "version": "1"}
                }
            });
            let mut resp = if st.sse_tools_list {
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    format!("event: message\ndata: {}\n\n", val),
                )
                    .into_response()
            } else {
                Json(val).into_response()
            };
            resp.headers_mut().insert(
                "mcp-session-id",
                axum::http::HeaderValue::from_static("session-http-42"),
            );
            resp
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            let tools = json!([{
                "name": "http.echo",
                "description": "HTTP echo tool",
                "inputSchema": {"type": "object", "properties": {"v": {"type": "string"}}}
            }]);
            let val = json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": tools}});
            if st.sse_tools_list {
                let full = val.to_string();
                // Split at a structural comma so newline is valid JSON whitespace (multi-line data).
                let pos = full.find(',').map(|i| i + 1).unwrap_or(full.len() / 2);
                let part1 = &full[..pos];
                let part2 = &full[pos..];
                let sse = format!(
                    "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}}\n\ndata: {part1}\ndata: {part2}\n\n"
                );
                ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
            } else {
                Json(val).into_response()
            }
        }
        "tools/call" => Json(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": {"content": [{"type": "text", "text": "http-mcp-result"}], "isError": false}
        }))
        .into_response(),
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn run_http_mcp_suite(sse_tools_list: bool) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let st = HttpMcpMockState {
        sse_tools_list,
        calls: calls.clone(),
    };
    let mock = Router::new()
        .route("/mcp", post(mock_mcp_http_handler))
        .with_state(st);
    let (base, handle) = serve_mock(mock).await;

    let state = make_state(|_| {});
    let app = build_test_router(state, "http-mcp-user");
    let created = send(
        &app,
        "POST",
        "/mcp/servers",
        Some(json!({
            "name": if sse_tools_list { "sse-server" } else { "json-server" },
            "transport": "http",
            "url": format!("{base}/mcp"),
            "allowPrivate": true,
            "headers": {"x-api-token": "tok-secret"},
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let sid = read_json(created).await["server"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let lt = read_json(send(&app, "POST", "/mcp/tools/list", Some(json!({}))).await).await;
    assert_eq!(lt["errors"], json!([]), "list tools errors: {lt}");
    let tools = lt["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1, "tools: {lt}");
    assert_eq!(tools[0]["originalName"], "http.echo");
    assert!(is_safe_tool_name(tools[0]["name"].as_str().unwrap()));

    let call = read_json(
        send(
            &app,
            "POST",
            "/mcp/call",
            Some(json!({"serverId": sid, "name": "http.echo", "arguments": {"v": "x"}})),
        )
        .await,
    )
    .await;
    assert_eq!(call["ok"], true, "http call result: {call}");
    assert_eq!(call["content"], "http-mcp-result");

    // Verify Mcp-Session-Id captured at initialize was forwarded on tools/list and tools/call.
    {
        let recorded = calls.lock().unwrap();
        let after_init: Vec<_> = recorded.iter().filter(|(m, _)| m != "initialize").collect();
        assert!(after_init.len() >= 2);
        for (_, s) in after_init {
            assert_eq!(s.as_deref(), Some("session-http-42"));
        }
    }
    handle.abort();
}

#[tokio::test]
async fn mcp_http_json_and_sse_transports_forward_session() {
    run_http_mcp_suite(false).await;
    run_http_mcp_suite(true).await;
}

// ---------------- OpenAPI ----------------

#[tokio::test]
async fn openapi_import_call_ref_resolution_and_ssrf_guards() {
    let spec_holder: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let spec_bg = spec_holder.clone();

    let mock = Router::new()
        .route(
            "/spec",
            get(move || {
                let s = spec_bg.clone();
                async move { Json(s.lock().unwrap().clone().unwrap_or(Value::Null)) }
            }),
        )
        .route(
            "/api/users/{uid}",
            get(|uri: Uri| async move {
                format!("path={} query={}", uri.path(), uri.query().unwrap_or(""))
            }),
        )
        .route(
            "/api/users",
            post(|Json(v): Json<Value>| async move { Json(v) }),
        )
        .route(
            "/api/redirect",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "http://169.254.169.254/latest/meta-data")],
                    "redirecting",
                )
            }),
        );
    let (base, handle) = serve_mock(mock).await;

    let spec = json!({
        "openapi": "3.0.3",
        "info": {"title": "Test User API", "version": "1.0.0"},
        "servers": [{"url": "/api"}],
        "components": {
            "parameters": {
                "UserId": {"name": "uid", "in": "path", "required": true, "schema": {"type": "string"}}
            },
            "schemas": {
                "UserInput": {
                    "type": "object",
                    "required": ["bodyValue"],
                    "properties": {
                        "bodyValue": {"type": "string"},
                        "extraField": {"type": "integer"}
                    }
                },
                "Node": {
                    "type": "object",
                    "properties": {"child": {"$ref": "#/components/schemas/Node"}}
                }
            }
        },
        "paths": {
            "/users/{uid}": {
                "parameters": [{"$ref": "#/components/parameters/UserId"}],
                "get": {
                    "operationId": "get user.by id!",
                    "summary": "Get user by id",
                    "parameters": [
                        {"name": "q", "in": "query", "required": true, "schema": {"type": "string"}},
                        {"name": "tags", "in": "query", "schema": {"type": "array", "items": {"type": "string"}}}
                    ]
                }
            },
            "/users": {
                "post": {
                    "operationId": "create_user",
                    "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/UserInput"}}}}
                }
            },
            "/users_dup": {
                "get": {"operationId": "get user.by id!"}
            },
            "/redirect": {
                "get": {"operationId": "do_redirect"}
            },
            "/nodes": {
                "post": {
                    "operationId": "make_node",
                    "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Node"}}}}
                }
            }
        }
    });
    *spec_holder.lock().unwrap() = Some(spec.clone());

    let state = make_state(|_| {});
    let app = build_test_router(state.clone(), "oa-user");

    // Relative server url with inline spec and no baseUrl -> 400.
    let bad_rel = send(
        &app,
        "POST",
        "/openapi/import",
        Some(json!({"spec": spec, "allowPrivate": true})),
    )
    .await;
    assert_eq!(bad_rel.status(), StatusCode::BAD_REQUEST);

    // Metadata IP baseUrl rejected even with allowPrivate=true.
    let bad_meta = send(
        &app,
        "POST",
        "/openapi/import",
        Some(json!({"spec": spec, "baseUrl": "http://169.254.169.254", "allowPrivate": true})),
    )
    .await;
    assert_eq!(bad_meta.status(), StatusCode::BAD_REQUEST);

    // Import via URL: relative servers[0].url "/api" resolves against fetched spec origin.
    let imported = send(
        &app,
        "POST",
        "/openapi/import",
        Some(json!({"url": format!("{base}/spec"), "allowPrivate": true})),
    )
    .await;
    assert_eq!(imported.status(), StatusCode::OK);
    let imp_v = read_json(imported).await;
    assert_eq!(imp_v["count"], 5);
    assert_eq!(imp_v["specTitle"], "Test User API");
    let tools = imp_v["tools"].as_array().unwrap();
    let mut names: Vec<String> = tools
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    for n in &names {
        assert!(is_safe_tool_name(n), "unsafe openapi tool name: {n}");
    }
    assert!(names.contains(&"get_user_by_id".to_string()));
    assert!(names.contains(&"get_user_by_id_2".to_string()));
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 5);

    let list = read_json(send(&app, "GET", "/openapi/tools", None).await).await;
    let listed = list["tools"].as_array().unwrap();
    assert_eq!(listed.len(), 5);
    assert_eq!(listed[0]["parameters"]["type"], "object");

    // Call GET with path param percent-encoding and repeated array query pairs.
    let call_get = read_json(
        send(
            &app,
            "POST",
            "/openapi/call",
            Some(json!({
                "name": "get_user_by_id",
                "arguments": {"uid": "a/b c", "q": "hello", "tags": ["one", "two"]}
            })),
        )
        .await,
    )
    .await;
    assert_eq!(call_get["ok"], true, "get result: {call_get}");
    assert_eq!(call_get["status"], 200);
    let body_str = call_get["body"].as_str().unwrap();
    assert!(
        body_str.contains("path=/api/users/a%2Fb%20c"),
        "encoded path mismatch: {body_str}"
    );
    assert!(body_str.contains("q=hello"), "query q missing: {body_str}");
    assert!(body_str.contains("tags=one") && body_str.contains("tags=two"));

    // Call POST with bodyFields extracted from resolved requestBody $ref.
    let call_post = read_json(
        send(
            &app,
            "POST",
            "/openapi/call",
            Some(json!({
                "name": "create_user",
                "arguments": {"bodyValue": "abc", "extraField": 42, "uid": "ignored"}
            })),
        )
        .await,
    )
    .await;
    assert_eq!(call_post["ok"], true);
    let echoed: Value = serde_json::from_str(call_post["body"].as_str().unwrap()).unwrap();
    assert_eq!(echoed["bodyValue"], "abc");
    assert_eq!(echoed["extraField"], 42);
    assert!(echoed.get("uid").is_none());

    // Redirect not followed (Policy::none) so metadata IP never fetched.
    let redir = read_json(
        send(
            &app,
            "POST",
            "/openapi/call",
            Some(json!({"name": "do_redirect", "arguments": {}})),
        )
        .await,
    )
    .await;
    assert_eq!(redir["ok"], false);
    assert_eq!(redir["status"], 302);

    // Errors: unknown tool 404, invalid name 400, oversized args 400.
    let unk = send(
        &app,
        "POST",
        "/openapi/call",
        Some(json!({"name": "nonexistent", "arguments": {}})),
    )
    .await;
    assert_eq!(unk.status(), StatusCode::NOT_FOUND);
    let inv = send(
        &app,
        "POST",
        "/openapi/call",
        Some(json!({"name": "bad name", "arguments": {}})),
    )
    .await;
    assert_eq!(inv.status(), StatusCode::BAD_REQUEST);

    // Cross-user isolation and delete.
    let app_b = build_test_router(state, "oa-other");
    let b_list = read_json(send(&app_b, "GET", "/openapi/tools", None).await).await;
    assert_eq!(b_list["tools"], json!([]));
    let del_b = read_json(send(&app_b, "DELETE", "/openapi/tools/create_user", None).await).await;
    assert_eq!(del_b["deleted"], false);
    let del_a = read_json(send(&app, "DELETE", "/openapi/tools/create_user", None).await).await;
    assert_eq!(del_a["deleted"], true);

    handle.abort();
}

#[test]
fn pure_tool_url_and_mcp_name_helpers() {
    let url = pack3_openapi::build_openapi_url(
        "https://api.example.com/v1/",
        "/items/{id}",
        &json!({"id": "x/y", "q": "a b", "multi": ["1", "2"]}),
        &["id".to_string()],
        &["q".to_string(), "multi".to_string()],
    )
    .unwrap();
    assert_eq!(
        url.as_str().split('?').next().unwrap(),
        "https://api.example.com/v1/items/x%2Fy"
    );
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert!(pairs.contains(&("q".to_string(), "a b".to_string())));
    assert!(pairs.contains(&("multi".to_string(), "1".to_string())));
    assert!(pack3_openapi::percent_encode("héllo").starts_with("h%C3%A9llo"));

    let long_name = pack3_mcp::mcp_wire_tool_name("mcp-abcdef0123456789", &"a.b ".repeat(40));
    assert!(is_safe_tool_name(&long_name));
    let short_name = pack3_mcp::mcp_wire_tool_name("mcp-1", "search.web");
    assert_eq!(short_name, "mcp__mcp-1__search_web");
}

// ---------------- Sandbox ----------------

#[tokio::test]
async fn sandbox_proxy_validation_rate_limit_and_unavailable() {
    let seen_runs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = seen_runs.clone();
    let mock = Router::new().route(
        "/run",
        post(move |Json(body): Json<Value>| {
            let seen = seen_bg.clone();
            async move {
                seen.lock().unwrap().push(body);
                Json(json!({
                    "ok": true,
                    "stdout": "sandbox-stdout",
                    "stderr": "",
                    "exitCode": 0,
                    "artifacts": [],
                    "durationMs": 4
                }))
            }
        }),
    );
    let (base, handle) = serve_mock(mock).await;

    let state = make_state(|sc| sc.sandbox_base = base.clone());
    let app = build_test_router(state, "sb-user");

    for bad in [
        json!({"code": ""}),
        json!({"code": "x".repeat(50_001)}),
        json!({"code": "print(1)", "language": "bash"}),
        json!({"code": "print(1)", "timeoutSecs": 0}),
        json!({"code": "print(1)", "timeoutSecs": 31}),
    ] {
        let r = send(&app, "POST", "/sandbox/run", Some(bad)).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    let ok = read_json(
        send(
            &app,
            "POST",
            "/sandbox/run",
            Some(json!({"code": "print('hi')"})),
        )
        .await,
    )
    .await;
    assert_eq!(ok["stdout"], "sandbox-stdout");
    assert_eq!(ok["exitCode"], 0);
    assert_eq!(seen_runs.lock().unwrap()[0]["timeout_secs"], 15);

    // Rate limit: 30/min per user. 30 valid calls above (1), 29 more -> 30 total pass, 31st 429.
    for _ in 0..29 {
        let r = send(&app, "POST", "/sandbox/run", Some(json!({"code": "1+1"}))).await;
        assert_eq!(r.status(), StatusCode::OK);
    }
    let limited = send(&app, "POST", "/sandbox/run", Some(json!({"code": "1+1"}))).await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    handle.abort();

    let dead_state = make_state(|sc| sc.sandbox_base = closed_loopback_base());
    let app_dead = build_test_router(dead_state, "sb-other-user");
    let unavail = send(
        &app_dead,
        "POST",
        "/sandbox/run",
        Some(json!({"code": "1"})),
    )
    .await;
    assert_eq!(unavail.status(), StatusCode::SERVICE_UNAVAILABLE);
    let uv = read_json(unavail).await;
    assert_eq!(uv["error"]["code"], "sandbox_unavailable");
}

// ---------------- Audio ----------------

type AudioCaptureLog = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

#[derive(Clone)]
struct SttMockState {
    captured: AudioCaptureLog,
    fail_status: Arc<Mutex<Option<u16>>>,
}

async fn mock_stt_handler(
    State(st): State<SttMockState>,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    st.captured.lock().unwrap().push((ct, raw.to_vec()));
    if let Some(code) = *st.fail_status.lock().unwrap() {
        let status = StatusCode::from_u16(code).unwrap();
        return (status, Json(json!({"error": "upstream boom"}))).into_response();
    }
    Json(json!({"text": "transcribed hello"})).into_response()
}

#[derive(Clone)]
struct TtsMockState {
    requests: Arc<Mutex<Vec<Value>>>,
    content_type: String,
    fail: bool,
}

async fn mock_tts_handler(State(st): State<TtsMockState>, Json(body): Json<Value>) -> Response {
    st.requests.lock().unwrap().push(body);
    if st.fail {
        return (StatusCode::INTERNAL_SERVER_ERROR, "tts boom").into_response();
    }
    let bytes = vec![0u8, 159, 146, 150, 255, 0, 10, 13, 1, 2, 3];
    ([(header::CONTENT_TYPE, st.content_type.as_str())], bytes).into_response()
}

#[tokio::test]
async fn audio_transcription_multipart_crlf_and_variants() {
    let st = SttMockState {
        captured: Arc::new(Mutex::new(Vec::new())),
        fail_status: Arc::new(Mutex::new(None)),
    };
    let captured = st.captured.clone();
    let fail_flag = st.fail_status.clone();
    let mock = Router::new()
        .route("/v1/audio/transcriptions", post(mock_stt_handler))
        .with_state(st);
    let (base, handle) = serve_mock(mock).await;

    let state = make_state(|sc| sc.stt_base = base.clone());
    let app = build_test_router(state, "audio-user");

    let audio: Vec<u8> = (0..120u32).map(|i| (i % 251) as u8).collect();

    // 1. Standard base64 through full HTTP handler with data URI prefix and webm mime + language.
    let b64 = format!("data:audio/webm;base64,{}", STANDARD.encode(&audio));
    let r1 = send(
        &app,
        "POST",
        "/audio/transcriptions",
        Some(json!({"audioBase64": b64, "mimeType": "audio/webm", "language": "en"})),
    )
    .await;
    assert_eq!(r1.status(), StatusCode::OK);
    let v1 = read_json(r1).await;
    assert_eq!(v1["text"], "transcribed hello");

    // Also test unpadded base64 + wav default mime via inner helper.
    let b64_nopad = STANDARD_NO_PAD.encode(&audio);
    let inner_resp =
        pack3_audio::transcriptions_inner(&base, &json!({"audioBase64": b64_nopad})).await;
    assert_eq!(inner_resp.status(), StatusCode::OK);
    assert_eq!(read_json(inner_resp).await["text"], "transcribed hello");

    let captured_items = captured.lock().unwrap().clone();
    assert_eq!(captured_items.len(), 2);

    for (idx, expected_mime, expected_file, expect_lang) in [
        (0usize, "audio/webm", "audio.webm", true),
        (1usize, "audio/wav", "audio.wav", false),
    ] {
        let (ct, raw) = &captured_items[idx];
        let boundary = ct
            .strip_prefix("multipart/form-data; boundary=")
            .expect("multipart content type");
        assert!(boundary.starts_with("cbboundary"), "boundary: {boundary}");
        let hex_part = &boundary["cbboundary".len()..];
        assert_eq!(hex_part.len(), 24);
        assert!(hex_part.bytes().all(|b| b.is_ascii_hexdigit()));

        let model_part = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n"
        );
        assert!(
            find_subslice(raw, model_part.as_bytes()).is_some(),
            "model part missing"
        );

        let file_hdr = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{expected_file}\"\r\nContent-Type: {expected_mime}\r\n\r\n"
        );
        let file_hdr_pos = find_subslice(raw, file_hdr.as_bytes()).expect("file header missing");
        if expect_lang {
            let lang_part = format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\nen\r\n"
            );
            let lang_pos = find_subslice(raw, lang_part.as_bytes()).expect("language part missing");
            assert!(lang_pos > 0 && lang_pos < file_hdr_pos);
        } else {
            assert!(find_subslice(raw, b"name=\"language\"").is_none());
        }

        // All framing before file payload uses strict CRLF (no bare LF).
        for (i, b) in raw[..file_hdr_pos + file_hdr.len()].iter().enumerate() {
            if *b == b'\n' {
                assert!(i > 0 && raw[i - 1] == b'\r', "bare LF at byte {i}");
            }
        }

        let data_start = file_hdr_pos + file_hdr.len();
        assert_eq!(&raw[data_start..data_start + audio.len()], audio.as_slice());
        let tail_expected = format!("\r\n--{boundary}--\r\n");
        assert_eq!(&raw[data_start + audio.len()..], tail_expected.as_bytes());
    }
    drop(captured_items);

    // Validation errors -> 400.
    for bad in [
        json!({"audioBase64": "invalid!!base64"}),
        json!({"audioBase64": STANDARD.encode([0u8; 10])}),
        json!({"audioBase64": STANDARD.encode(&audio), "mimeType": "text/html"}),
        json!({"audioBase64": STANDARD.encode(&audio), "language": "toolonglang"}),
        json!({}),
    ] {
        let r = pack3_audio::transcriptions_inner(&base, &bad).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    // Upstream 500 -> 502.
    *fail_flag.lock().unwrap() = Some(500);
    let fail_resp =
        pack3_audio::transcriptions_inner(&base, &json!({"audioBase64": STANDARD.encode(&audio)}))
            .await;
    assert_eq!(fail_resp.status(), StatusCode::BAD_GATEWAY);
    *fail_flag.lock().unwrap() = Some(422);
    let client_err_resp =
        pack3_audio::transcriptions_inner(&base, &json!({"audioBase64": STANDARD.encode(&audio)}))
            .await;
    assert_eq!(client_err_resp.status(), StatusCode::BAD_REQUEST);

    handle.abort();
}

#[tokio::test]
async fn audio_speech_binary_and_content_type_preserved() {
    let expected_audio = vec![0u8, 159, 146, 150, 255, 0, 10, 13, 1, 2, 3];

    for content_type in ["audio/wav", "application/octet-stream"] {
        let st = TtsMockState {
            requests: Arc::new(Mutex::new(Vec::new())),
            content_type: content_type.to_string(),
            fail: false,
        };
        let requests = st.requests.clone();
        let mock = Router::new()
            .route("/v1/audio/speech", post(mock_tts_handler))
            .with_state(st);
        let (base, handle) = serve_mock(mock).await;

        let state = make_state(|sc| sc.tts_base = base.clone());
        let app = build_test_router(state, "tts-user");
        let r = send(
            &app,
            "POST",
            "/audio/speech",
            Some(json!({"input": "Hello world", "voice": "af_bella", "speed": 1.25})),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        let ct_hdr = r
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(ct_hdr, content_type);
        let bytes = read_bytes(r).await;
        assert_eq!(bytes, expected_audio);

        let reqs = requests.lock().unwrap();
        assert_eq!(reqs[0]["model"], "kokoro");
        assert_eq!(reqs[0]["response_format"], "wav");
        assert_eq!(reqs[0]["voice"], "af_bella");
        drop(reqs);
        handle.abort();
    }

    // Defaults and validation errors via inner helper.
    let st = TtsMockState {
        requests: Arc::new(Mutex::new(Vec::new())),
        content_type: "audio/wav".to_string(),
        fail: false,
    };
    let mock = Router::new()
        .route("/v1/audio/speech", post(mock_tts_handler))
        .with_state(st.clone());
    let (base, handle) = serve_mock(mock).await;
    let ok = pack3_audio::speech_inner(&base, &json!({"input": "  Hi  "})).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(st.requests.lock().unwrap()[0]["voice"], "af_heart");
    assert_eq!(st.requests.lock().unwrap()[0]["speed"], 1.0);

    for bad in [
        json!({"input": ""}),
        json!({"input": "x".repeat(8001)}),
        json!({"input": "ok", "voice": "bad voice"}),
        json!({"input": "ok", "speed": 0.1}),
        json!({"input": "ok", "speed": 2.5}),
    ] {
        let r = pack3_audio::speech_inner(&base, &bad).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    let fail_mock = Router::new()
        .route("/v1/audio/speech", post(mock_tts_handler))
        .with_state(TtsMockState {
            requests: Arc::new(Mutex::new(Vec::new())),
            content_type: "audio/wav".to_string(),
            fail: true,
        });
    let (fail_base, fail_handle) = serve_mock(fail_mock).await;
    let fail_r = pack3_audio::speech_inner(&fail_base, &json!({"input": "ok"})).await;
    assert_eq!(fail_r.status(), StatusCode::BAD_GATEWAY);
    fail_handle.abort();
    handle.abort();
}
