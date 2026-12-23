//! Pack 3 MCP server management and tool bridge (stdio and streamable HTTP).

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    extract::{Extension, Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cowabunga_db::StorageError;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error, not_found_error};
use crate::routes::webui_chats::valid_pack2_id;
use crate::ssrf::validate_outbound_url;
use crate::state::AppState;

const SERVER_KIND: &str = "mcp_server";
const MAX_SERVERS_PER_USER: usize = 32;
const MAX_RETURNED_TOOLS: usize = 128;
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn storage_error_response(err: &StorageError, action: &str) -> Response {
    match err {
        StorageError::Conflict(msg) => error_response(
            StatusCode::CONFLICT,
            "invalid_request_error",
            msg.clone(),
            None,
        ),
        other => {
            tracing::warn!(error = %other, action, "mcp storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "MCP server storage operation failed",
                None,
            )
        }
    }
}

fn valid_header_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_env_key(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && s.len() <= 64
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn scrub_secrets(msg: &str, secrets: &[String]) -> String {
    let mut out = msg.to_string();
    for s in secrets {
        if s.chars().count() >= 4 {
            out = out.replace(s.as_str(), "[redacted]");
        }
    }
    out.chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(200)
        .collect()
}

fn read_string_map(
    v: Option<&Value>,
    max_keys: usize,
    max_val_len: usize,
    key_pred: fn(&str) -> bool,
    allow_newline: bool,
) -> Result<Vec<(String, String)>, String> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(map)) => {
            if map.len() > max_keys {
                return Err(format!("Object may contain at most {max_keys} entries"));
            }
            let mut out = Vec::new();
            for (k, val) in map {
                if !key_pred(k) {
                    return Err(format!("Invalid key '{k}'"));
                }
                let Some(s) = val.as_str() else {
                    return Err(format!("Value for '{k}' must be a string"));
                };
                if s.len() > max_val_len || s.contains('\0') {
                    return Err(format!("Value for '{k}' exceeds limits or contains NUL"));
                }
                if !allow_newline && s.chars().any(char::is_control) {
                    return Err(format!("Value for '{k}' contains control characters"));
                }
                out.push((k.clone(), s.to_string()));
            }
            Ok(out)
        }
        Some(_) => Err("Expected a string-to-string object".to_string()),
    }
}

async fn build_server_payload(body: &Value, existing: Option<&Value>) -> Result<Value, String> {
    if !body.is_object() {
        return Err("Body must be a JSON object".to_string());
    }
    let merged_field = |key: &str| -> Option<Value> {
        if let Some(v) = body.get(key).filter(|v| !v.is_null()) {
            Some(v.clone())
        } else {
            existing.and_then(|e| e.get(key)).cloned()
        }
    };

    let name = match merged_field("name").and_then(|v| v.as_str().map(str::to_string)) {
        Some(raw) => {
            let n = raw.trim();
            if !(1..=64).contains(&n.chars().count()) || n.chars().any(char::is_control) {
                return Err(
                    "Field 'name' must be 1..64 characters without control characters".into(),
                );
            }
            n.to_string()
        }
        None => return Err("Field 'name' is required".to_string()),
    };

    let transport = merged_field("transport")
        .and_then(|v| v.as_str().map(str::to_string))
        .ok_or_else(|| "Field 'transport' must be 'http' or 'stdio'".to_string())?;
    if transport != "http" && transport != "stdio" {
        return Err("Field 'transport' must be 'http' or 'stdio'".to_string());
    }

    let bool_field = |key: &str, default: bool| -> Result<bool, String> {
        match body.get(key).filter(|v| !v.is_null()) {
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(format!("Field '{key}' must be a boolean")),
            None => Ok(existing
                .and_then(|e| e.get(key))
                .and_then(Value::as_bool)
                .unwrap_or(default)),
        }
    };
    let enabled = bool_field("enabled", true)?;
    let require_approval = bool_field("requireApproval", true)?;
    let allow_private = bool_field("allowPrivate", false)?;

    let mut out = Map::new();
    out.insert("name".to_string(), json!(name));
    out.insert("transport".to_string(), json!(transport));
    out.insert("enabled".to_string(), json!(enabled));
    out.insert("requireApproval".to_string(), json!(require_approval));
    out.insert("allowPrivate".to_string(), json!(allow_private));

    if transport == "http" {
        let url = merged_field("url")
            .and_then(|v| v.as_str().map(str::to_string))
            .ok_or_else(|| "Field 'url' is required for http transport".to_string())?;
        validate_outbound_url(&url, allow_private)
            .await
            .map_err(|e| format!("MCP url is not allowed: {e}"))?;
        let headers = read_string_map(
            body.get("headers")
                .filter(|v| !v.is_null())
                .or_else(|| existing.and_then(|e| e.get("headers"))),
            20,
            1000,
            valid_header_name,
            false,
        )?;
        let mut hmap = Map::new();
        for (k, v) in headers {
            hmap.insert(k, Value::String(v));
        }
        out.insert("url".to_string(), json!(url));
        out.insert("headers".to_string(), Value::Object(hmap));
    } else {
        let command = merged_field("command")
            .and_then(|v| v.as_str().map(str::to_string))
            .ok_or_else(|| "Field 'command' is required for stdio transport".to_string())?;
        let trimmed_cmd = command.trim();
        if trimmed_cmd.is_empty()
            || trimmed_cmd.chars().count() > 200
            || command.contains('\0')
            || command.contains('\r')
            || command.contains('\n')
            || command.contains(';')
            || command.contains('`')
            || command.contains("$(")
        {
            return Err("Field 'command' is invalid or contains forbidden characters".to_string());
        }

        let args_val = body
            .get("args")
            .filter(|v| !v.is_null())
            .cloned()
            .or_else(|| existing.and_then(|e| e.get("args")).cloned());
        let mut args: Vec<String> = Vec::new();
        if let Some(av) = args_val {
            let Value::Array(arr) = av else {
                return Err("Field 'args' must be an array of strings".to_string());
            };
            if arr.len() > 32 {
                return Err("Field 'args' may contain at most 32 items".to_string());
            }
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err("Field 'args' entries must be strings".to_string());
                };
                if s.len() > 500 || s.contains('\0') {
                    return Err("Field 'args' entry exceeds 500 chars or contains NUL".to_string());
                }
                args.push(s.to_string());
            }
        }

        let env_map = read_string_map(
            body.get("env")
                .filter(|v| !v.is_null())
                .or_else(|| existing.and_then(|e| e.get("env"))),
            30,
            1000,
            valid_env_key,
            false,
        )?;
        let mut emap = Map::new();
        for (k, v) in env_map {
            emap.insert(k, Value::String(v));
        }
        out.insert("command".to_string(), json!(trimmed_cmd));
        out.insert("args".to_string(), json!(args));
        out.insert("env".to_string(), Value::Object(emap));
    }

    Ok(Value::Object(out))
}

struct McpEndpoint {
    transport: String,
    url: String,
    command: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    allow_private: bool,
}

impl McpEndpoint {
    fn from_value(v: &Value) -> Result<Self, String> {
        let transport = v
            .get("transport")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let url = v
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let command = v
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let args = v
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let to_pairs = |val: Option<&Value>| -> Vec<(String, String)> {
            val.and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(Self {
            transport,
            url,
            command,
            args,
            env: to_pairs(v.get("env")),
            headers: to_pairs(v.get("headers")),
            allow_private: v
                .get("allowPrivate")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    fn secret_values(&self) -> Vec<String> {
        self.env
            .iter()
            .map(|(_, v)| v.clone())
            .chain(self.headers.iter().map(|(_, v)| v.clone()))
            .collect()
    }
}

enum McpOp {
    ListTools,
    CallTool { name: String, arguments: Value },
}

fn initialize_body() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "cowabungaai", "version": "0.1.0" }
        }
    })
}

fn initialized_notification() -> Value {
    json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
}

fn op_request_body(op: &McpOp) -> Value {
    match op {
        McpOp::ListTools => json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
        McpOp::CallTool { name, arguments } => json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }),
    }
}

fn match_rpc_value(
    v: &Value,
    expected_id: u64,
    secrets: &[String],
) -> Result<Option<Value>, String> {
    if v.get("id").and_then(Value::as_u64) != Some(expected_id) {
        return Ok(None);
    }
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("MCP JSON-RPC error");
        return Err(format!("MCP error: {}", scrub_secrets(msg, secrets)));
    }
    Ok(Some(v.get("result").cloned().unwrap_or(Value::Null)))
}

fn extract_rpc_from_body(
    content_type: &str,
    text: &str,
    expected_id: u64,
    secrets: &[String],
) -> Result<Value, String> {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        if let Some(result) = parse_sse_rpc(trimmed, expected_id, secrets)? {
            return Ok(result);
        }
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if let Some(result) = match_rpc_value(&v, expected_id, secrets)? {
            return Ok(result);
        }
    }
    if content_type.contains("text/event-stream") || trimmed.contains("data:") {
        if let Some(result) = parse_sse_rpc(trimmed, expected_id, secrets)? {
            return Ok(result);
        }
    }
    for line in trimmed.lines() {
        let l = line.trim();
        if !l.starts_with('{') {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(l) {
            if let Some(result) = match_rpc_value(&v, expected_id, secrets)? {
                return Ok(result);
            }
        }
    }
    Err("MCP response missing matching JSON-RPC result".to_string())
}

fn parse_sse_rpc(
    text: &str,
    expected_id: u64,
    secrets: &[String],
) -> Result<Option<Value>, String> {
    let mut data_lines: Vec<String> = Vec::new();
    let flush = |data_lines: &mut Vec<String>| -> Result<Option<Value>, String> {
        if data_lines.is_empty() {
            return Ok(None);
        }
        let joined = data_lines.join("\n");
        data_lines.clear();
        if let Ok(v) = serde_json::from_str::<Value>(&joined) {
            return match_rpc_value(&v, expected_id, secrets);
        }
        Ok(None)
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(found) = flush(&mut data_lines)? {
                return Ok(Some(found));
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        }
    }
    flush(&mut data_lines)
}

async fn http_post(
    client: &reqwest::Client,
    cfg: &McpEndpoint,
    session_id: &mut Option<String>,
    body: &Value,
    expected_id: Option<u64>,
) -> Result<Value, String> {
    let target = validate_outbound_url(&cfg.url, cfg.allow_private)
        .await
        .map_err(|_| "MCP URL failed outbound validation".to_string())?;
    let mut headers = HeaderMap::new();
    for (k, v) in &cfg.headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/event-stream"),
    );
    if let Some(sid) = session_id.as_deref() {
        if let Ok(val) = HeaderValue::from_str(sid) {
            headers.insert(HeaderName::from_static("mcp-session-id"), val);
        }
    }

    let mut resp = client
        .post(target)
        .headers(headers)
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("MCP HTTP request failed: {}", e.without_url()))?;

    if let Some(sid) = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 512)
    {
        *session_id = Some(sid.to_string());
    }

    let status = resp.status();
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| "MCP HTTP response read failed".to_string())?
    {
        if buf.len().saturating_add(chunk.len()) > 4_000_000 {
            return Err("MCP HTTP response exceeded size limit".to_string());
        }
        buf.extend_from_slice(&chunk);
    }

    if expected_id.is_none() {
        return Ok(Value::Null);
    }
    if !status.is_success() {
        return Err(format!("MCP HTTP status {}", status.as_u16()));
    }
    let text = String::from_utf8_lossy(&buf);
    extract_rpc_from_body(
        &content_type,
        &text,
        expected_id.unwrap_or(0),
        &cfg.secret_values(),
    )
}

async fn execute_http_mcp(
    cfg: &McpEndpoint,
    op: &McpOp,
    timeout_dur: Duration,
) -> Result<Value, String> {
    let work = async {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| "Failed to build MCP HTTP client".to_string())?;
        let mut session_id: Option<String> = None;
        http_post(&client, cfg, &mut session_id, &initialize_body(), Some(1)).await?;
        let _ = http_post(
            &client,
            cfg,
            &mut session_id,
            &initialized_notification(),
            None,
        )
        .await;
        http_post(&client, cfg, &mut session_id, &op_request_body(op), Some(2)).await
    };
    match tokio::time::timeout(timeout_dur, work).await {
        Ok(r) => r,
        Err(_) => Err("MCP HTTP session timed out".to_string()),
    }
}

async fn stdio_write_line(
    stdin: &mut tokio::process::ChildStdin,
    body: &Value,
) -> Result<(), String> {
    let mut bytes =
        serde_json::to_vec(body).map_err(|_| "Failed to encode JSON-RPC".to_string())?;
    bytes.push(b'\n');
    stdin
        .write_all(&bytes)
        .await
        .map_err(|_| "MCP stdio write failed".to_string())?;
    stdin
        .flush()
        .await
        .map_err(|_| "MCP stdio flush failed".to_string())
}

async fn stdio_read_matching(
    reader: &mut BufReader<tokio::process::ChildStdout>,
    expected_id: u64,
    secrets: &[String],
) -> Result<Value, String> {
    for _ in 0..100 {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|_| "MCP stdio read failed".to_string())?;
        if n == 0 {
            return Err("MCP stdio process closed stdout unexpectedly".to_string());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            if let Some(result) = match_rpc_value(&v, expected_id, secrets)? {
                return Ok(result);
            }
        }
    }
    Err("MCP stdio response matching id not found".to_string())
}

async fn execute_stdio_mcp(
    cfg: &McpEndpoint,
    op: &McpOp,
    timeout_dur: Duration,
) -> Result<Value, String> {
    let mut command = Command::new(&cfg.command);
    command
        .args(&cfg.args)
        .envs(cfg.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .current_dir(std::env::temp_dir());

    let mut child = command
        .spawn()
        .map_err(|_| "Failed to spawn MCP stdio command".to_string())?;
    let mut stdin = match child.stdin.take() {
        Some(s) => s,
        None => {
            let _ = child.kill().await;
            return Err("MCP stdio stdin unavailable".to_string());
        }
    };
    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            let _ = child.kill().await;
            return Err("MCP stdio stdout unavailable".to_string());
        }
    };
    let mut reader = BufReader::new(stdout);
    let secrets = cfg.secret_values();

    let session = async {
        stdio_write_line(&mut stdin, &initialize_body()).await?;
        stdio_read_matching(&mut reader, 1, &secrets).await?;
        stdio_write_line(&mut stdin, &initialized_notification()).await?;
        stdio_write_line(&mut stdin, &op_request_body(op)).await?;
        stdio_read_matching(&mut reader, 2, &secrets).await
    };

    let result = tokio::time::timeout(timeout_dur, session).await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    match result {
        Ok(r) => r,
        Err(_) => Err("MCP stdio session timed out".to_string()),
    }
}

async fn execute_mcp(
    cfg_value: &Value,
    op: &McpOp,
    timeout_dur: Duration,
) -> Result<Value, String> {
    let cfg = McpEndpoint::from_value(cfg_value)?;
    match cfg.transport.as_str() {
        "http" => execute_http_mcp(&cfg, op, timeout_dur).await,
        "stdio" => execute_stdio_mcp(&cfg, op, timeout_dur).await,
        _ => Err("Unsupported MCP transport".to_string()),
    }
}

/// Build an OpenAI-safe MCP wire tool name matching `[A-Za-z0-9_-]{1,64}`.
pub fn mcp_wire_tool_name(server_id: &str, tool_name: &str) -> String {
    let clean_char = |c: char| {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            c
        } else {
            '_'
        }
    };
    let clean: String = tool_name.chars().map(clean_char).collect();
    let sid_clean: String = server_id.chars().map(clean_char).collect();
    let base = format!("mcp__{sid_clean}__{clean}");
    if base.len() <= 64 {
        return base;
    }
    let hash = hex::encode(Sha256::digest(
        format!("{server_id}:{tool_name}").as_bytes(),
    ));
    format!("{}_{}", &base[..55], &hash[..8])
}

fn unique_wire_name(server_id: &str, original: &str, used: &mut HashSet<String>) -> String {
    let mut candidate = mcp_wire_tool_name(server_id, original);
    if used.insert(candidate.clone()) {
        return candidate;
    }
    for attempt in 1..10_000u32 {
        let h = hex::encode(Sha256::digest(
            format!("{server_id}:{original}:{attempt}").as_bytes(),
        ));
        candidate = format!("{}_{}", &candidate[..candidate.len().min(55)], &h[..8]);
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    candidate
}

pub async fn list_servers(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state
        .storage
        .list_webui_kv(&auth.user_id, SERVER_KIND)
        .await
    {
        Ok(rows) => {
            let servers: Vec<Value> = rows
                .iter()
                .filter_map(|r| serde_json::from_str::<Value>(&r.payload_json).ok())
                .filter(Value::is_object)
                .collect();
            (StatusCode::OK, Json(json!({ "servers": servers }))).into_response()
        }
        Err(err) => storage_error_response(&err, "list_servers"),
    }
}

pub async fn create_server(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let existing_rows = match state
        .storage
        .list_webui_kv(&auth.user_id, SERVER_KIND)
        .await
    {
        Ok(rows) => rows,
        Err(err) => return storage_error_response(&err, "create_server"),
    };
    if existing_rows.len() >= MAX_SERVERS_PER_USER {
        return error_response(
            StatusCode::CONFLICT,
            "invalid_request_error",
            "MCP server limit of 32 per user exceeded",
            None,
        );
    }

    let id = match body.get("id").filter(|v| !v.is_null()) {
        Some(Value::String(s)) if valid_pack2_id(s) => s.clone(),
        Some(_) => return invalid_request_error("Field 'id' is invalid"),
        None => format!("mcp-{}", &Uuid::new_v4().simple().to_string()[..16]),
    };
    if existing_rows.iter().any(|r| r.id == id) {
        return error_response(
            StatusCode::CONFLICT,
            "invalid_request_error",
            "MCP server id already exists",
            None,
        );
    }

    let mut cfg = match build_server_payload(&body, None).await {
        Ok(c) => c,
        Err(msg) => return invalid_request_error(msg),
    };
    let ts = now_ms();
    if let Some(obj) = cfg.as_object_mut() {
        obj.insert("id".to_string(), json!(id));
        obj.insert("createdAt".to_string(), json!(ts));
        obj.insert("updatedAt".to_string(), json!(ts));
    }
    let Ok(payload_json) = serde_json::to_string(&cfg) else {
        return invalid_request_error("Failed to serialize MCP server config");
    };
    match state
        .storage
        .upsert_webui_kv(&auth.user_id, SERVER_KIND, &id, &payload_json, ts)
        .await
    {
        Ok(()) => (StatusCode::CREATED, Json(json!({ "server": cfg }))).into_response(),
        Err(err) => storage_error_response(&err, "create_server"),
    }
}

pub async fn update_server(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if !valid_pack2_id(&id) {
        return invalid_request_error("Invalid MCP server id");
    }
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }

    let row = match state
        .storage
        .get_webui_kv(&auth.user_id, SERVER_KIND, &id)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return not_found_error("MCP server was not found"),
        Err(err) => return storage_error_response(&err, "update_server"),
    };
    let existing: Value = serde_json::from_str(&row.payload_json).unwrap_or_else(|_| json!({}));
    let mut cfg = match build_server_payload(&body, Some(&existing)).await {
        Ok(c) => c,
        Err(msg) => return invalid_request_error(msg),
    };
    let ts = now_ms();
    if let Some(obj) = cfg.as_object_mut() {
        obj.insert("id".to_string(), json!(id));
        obj.insert(
            "createdAt".to_string(),
            existing
                .get("createdAt")
                .cloned()
                .unwrap_or_else(|| json!(ts)),
        );
        obj.insert("updatedAt".to_string(), json!(ts));
    }
    let Ok(payload_json) = serde_json::to_string(&cfg) else {
        return invalid_request_error("Failed to serialize MCP server config");
    };
    match state
        .storage
        .upsert_webui_kv(&auth.user_id, SERVER_KIND, &id, &payload_json, ts)
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "server": cfg }))).into_response(),
        Err(err) => storage_error_response(&err, "update_server"),
    }
}

pub async fn delete_server(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    if !valid_pack2_id(&id) {
        return invalid_request_error("Invalid MCP server id");
    }
    match state
        .storage
        .delete_webui_kv(&auth.user_id, SERVER_KIND, &id)
        .await
    {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "id": id, "deleted": deleted })),
        )
            .into_response(),
        Err(err) => storage_error_response(&err, "delete_server"),
    }
}

pub async fn test_server(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    if !valid_pack2_id(&id) {
        return invalid_request_error("Invalid MCP server id");
    }
    let row = match state
        .storage
        .get_webui_kv(&auth.user_id, SERVER_KIND, &id)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return not_found_error("MCP server was not found"),
        Err(err) => return storage_error_response(&err, "test_server"),
    };
    let Ok(cfg) = serde_json::from_str::<Value>(&row.payload_json) else {
        return invalid_request_error("Stored MCP server config is invalid");
    };
    match execute_mcp(&cfg, &McpOp::ListTools, Duration::from_secs(20)).await {
        Ok(result) => {
            let tools = result
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "serverId": id,
                    "toolCount": tools.len(),
                    "tools": tools,
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::OK,
            Json(json!({ "ok": false, "serverId": id, "error": err })),
        )
            .into_response(),
    }
}

pub async fn list_tools(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let body = match payload {
        Ok(Json(v)) => v,
        Err(_) => json!({}),
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let filter_ids: Option<Vec<String>> = match body.get("serverIds").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_SERVERS_PER_USER {
                return invalid_request_error("Field 'serverIds' may contain at most 32 ids");
            }
            let mut ids = Vec::new();
            for v in arr {
                match v.as_str() {
                    Some(s) if valid_pack2_id(s) => ids.push(s.to_string()),
                    _ => return invalid_request_error("Invalid entry in 'serverIds'"),
                }
            }
            Some(ids)
        }
        Some(_) => return invalid_request_error("Field 'serverIds' must be an array of strings"),
    };

    let rows = match state
        .storage
        .list_webui_kv(&auth.user_id, SERVER_KIND)
        .await
    {
        Ok(r) => r,
        Err(err) => return storage_error_response(&err, "list_tools"),
    };

    let targets: Vec<(String, Value)> = rows
        .into_iter()
        .filter_map(|r| {
            let cfg = serde_json::from_str::<Value>(&r.payload_json).ok()?;
            let enabled = cfg.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            if !enabled {
                return None;
            }
            if let Some(ids) = &filter_ids {
                if !ids.contains(&r.id) {
                    return None;
                }
            }
            Some((r.id, cfg))
        })
        .collect();

    let results = futures::future::join_all(targets.into_iter().map(|(id, cfg)| {
        let sid = id.clone();
        async move {
            let res = execute_mcp(&cfg, &McpOp::ListTools, Duration::from_secs(10)).await;
            (sid, cfg, res)
        }
    }))
    .await;

    let mut tools: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut used_names: HashSet<String> = HashSet::new();

    for (server_id, cfg, res) in results {
        match res {
            Ok(result) => {
                let server_name = cfg
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&server_id)
                    .to_string();
                let require_approval = cfg
                    .get("requireApproval")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if let Some(arr) = result.get("tools").and_then(Value::as_array) {
                    for tool in arr {
                        if tools.len() >= MAX_RETURNED_TOOLS {
                            break;
                        }
                        let Some(original_name) = tool.get("name").and_then(Value::as_str) else {
                            continue;
                        };
                        if original_name.is_empty() || original_name.chars().count() > 256 {
                            continue;
                        }
                        let wire_name =
                            unique_wire_name(&server_id, original_name, &mut used_names);
                        let description = tool
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .chars()
                            .take(1024)
                            .collect::<String>();
                        let input_schema = tool
                            .get("inputSchema")
                            .filter(|s| s.is_object())
                            .cloned()
                            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                        let annotations = tool.get("annotations");
                        let read_only = annotations
                            .and_then(|a| a.get("readOnlyHint"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let destructive = annotations
                            .and_then(|a| a.get("destructiveHint"))
                            .and_then(Value::as_bool)
                            .unwrap_or(!read_only);
                        tools.push(json!({
                            "name": wire_name,
                            "serverId": server_id,
                            "serverName": server_name,
                            "originalName": original_name,
                            "description": description,
                            "inputSchema": input_schema,
                            "readOnlyHint": read_only,
                            "destructiveHint": destructive,
                            "requireApproval": require_approval,
                        }));
                    }
                }
            }
            Err(err) => {
                errors.push(json!({ "serverId": server_id, "error": err }));
            }
        }
    }

    (
        StatusCode::OK,
        Json(json!({ "tools": tools, "errors": errors })),
    )
        .into_response()
}

fn valid_tool_call_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'/' | b'-'))
}

pub async fn call_tool(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let Some(server_id) = body.get("serverId").and_then(Value::as_str) else {
        return invalid_request_error("Field 'serverId' is required");
    };
    if !valid_pack2_id(server_id) {
        return invalid_request_error("Field 'serverId' is invalid");
    }
    let Some(tool_name) = body.get("name").and_then(Value::as_str) else {
        return invalid_request_error("Field 'name' is required");
    };
    if !valid_tool_call_name(tool_name) {
        return invalid_request_error("Field 'name' is invalid");
    }
    let empty_args = json!({});
    let arguments = body
        .get("arguments")
        .filter(|v| !v.is_null())
        .unwrap_or(&empty_args);
    if !arguments.is_object() {
        return invalid_request_error("Field 'arguments' must be a JSON object");
    }
    if serde_json::to_string(arguments)
        .map(|s| s.len() > 32_768)
        .unwrap_or(true)
    {
        return invalid_request_error("Field 'arguments' exceeds 32KB");
    }

    let row = match state
        .storage
        .get_webui_kv(&auth.user_id, SERVER_KIND, server_id)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return not_found_error("MCP server was not found"),
        Err(err) => return storage_error_response(&err, "call_tool_get"),
    };
    let Ok(cfg) = serde_json::from_str::<Value>(&row.payload_json) else {
        return invalid_request_error("Stored MCP server config is invalid");
    };

    let op = McpOp::CallTool {
        name: tool_name.to_string(),
        arguments: arguments.clone(),
    };
    match execute_mcp(&cfg, &op, Duration::from_secs(25)).await {
        Ok(result) => {
            let is_error = result
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut texts: Vec<String> = Vec::new();
            if let Some(blocks) = result.get("content").and_then(Value::as_array) {
                for block in blocks {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        texts.push(t.to_string());
                    }
                }
            }
            let mut content = texts.join("\n");
            if content.is_empty() {
                if let Some(structured) = result.get("structuredContent") {
                    content = serde_json::to_string_pretty(structured)
                        .unwrap_or_else(|_| structured.to_string());
                } else if let Some(blocks) = result.get("content").and_then(Value::as_array) {
                    if !blocks.is_empty() {
                        content = result
                            .get("content")
                            .map(Value::to_string)
                            .unwrap_or_default();
                    }
                }
            }
            if content.is_empty() {
                content = result.to_string();
            }
            let content: String = content.chars().take(32_000).collect();
            (
                StatusCode::OK,
                Json(json!({ "ok": !is_error, "content": content, "isError": is_error })),
            )
                .into_response()
        }
        Err(msg) => (
            StatusCode::OK,
            Json(json!({
                "ok": false,
                "content": format!("MCP transport error: {msg}"),
                "isError": true,
            })),
        )
            .into_response(),
    }
}
