//! Pack 3 OpenAPI spec import and tool execution endpoints.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    extract::{Extension, Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cowabunga_db::StorageError;
use serde_json::{Map, Value, json};

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error, not_found_error};
use crate::ssrf::{fetch_text_bounded, validate_outbound_url};
use crate::state::AppState;

const TOOL_KIND: &str = "openapi_tool";
const MAX_TOOLS_PER_USER: usize = 100;
const MAX_TOOLS_PER_IMPORT: usize = 100;
const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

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
            tracing::warn!(error = %other, action, "openapi storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "OpenAPI tool storage failed",
                None,
            )
        }
    }
}

fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn trunc_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn sanitize_tool_name(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            cleaned.push(ch);
        } else {
            cleaned.push('_');
        }
    }
    while cleaned.contains("__") {
        cleaned = cleaned.replace("__", "_");
    }
    let cleaned = cleaned.trim_matches('_').to_string();
    let mut name = if cleaned.is_empty() {
        "op_tool".to_string()
    } else {
        cleaned
    };
    if !name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
        name = format!("op_{name}");
    }
    trunc_chars(&name, 64)
}

fn unique_tool_name(base: &str, used: &mut HashSet<String>) -> String {
    let base = sanitize_tool_name(base);
    if used.insert(base.clone()) {
        return base;
    }
    for n in 2..10_000u32 {
        let suffix = format!("_{n}");
        let keep = 64usize.saturating_sub(suffix.len());
        let prefix = trunc_chars(&base, keep);
        let candidate = format!("{prefix}{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    format!("{}_{}", &base[..base.len().min(52)], now_ms())
}

fn resolve_refs_inner(
    val: &Value,
    root: &Value,
    depth: usize,
    active_refs: &mut Vec<String>,
) -> Value {
    if depth > 4 {
        return val.clone();
    }
    match val {
        Value::Object(map) => {
            if let Some(r) = map.get("$ref").and_then(Value::as_str) {
                if r.starts_with('#') && !active_refs.iter().any(|seen| seen == r) {
                    if let Some(target) = root.pointer(&r[1..]) {
                        active_refs.push(r.to_string());
                        let mut resolved = resolve_refs_inner(target, root, depth + 1, active_refs);
                        active_refs.pop();
                        if let (Some(dst), Some(src)) = (resolved.as_object_mut(), val.as_object())
                        {
                            for (k, v) in src {
                                if k != "$ref" {
                                    dst.insert(k.clone(), v.clone());
                                }
                            }
                        }
                        return resolved;
                    }
                }
            }
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(
                    k.clone(),
                    resolve_refs_inner(v, root, depth + 1, active_refs),
                );
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| resolve_refs_inner(v, root, depth + 1, active_refs))
                .collect(),
        ),
        _ => val.clone(),
    }
}

fn resolve_refs(val: &Value, root: &Value, depth: usize) -> Value {
    resolve_refs_inner(val, root, depth, &mut Vec::new())
}

/// Percent-encode a value for a URL path segment (RFC 3986 unreserved kept).
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn value_to_param_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(arr) => arr
            .iter()
            .map(value_to_param_string)
            .collect::<Vec<_>>()
            .join(","),
        other => other.to_string(),
    }
}

/// Build the outbound request URL from tool metadata and call arguments.
pub fn build_openapi_url(
    base: &str,
    path_template: &str,
    args: &Value,
    path_params: &[String],
    query_params: &[String],
) -> Result<reqwest::Url, String> {
    let mut path = path_template.to_string();
    for p in path_params {
        let placeholder = format!("{{{p}}}");
        if let Some(val) = args.get(p).filter(|v| !v.is_null()) {
            path = path.replace(&placeholder, &percent_encode(&value_to_param_string(val)));
        } else if path.contains(&placeholder) {
            return Err(format!("Missing path parameter '{p}'"));
        }
    }
    let joined = format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    );
    let mut url = reqwest::Url::parse(&joined).map_err(|_| "Invalid tool URL".to_string())?;
    for q in query_params {
        if let Some(val) = args.get(q).filter(|v| !v.is_null()) {
            match val {
                Value::Array(arr) => {
                    for item in arr {
                        let s = value_to_param_string(item);
                        url.query_pairs_mut().append_pair(q, &s);
                    }
                }
                other => {
                    let s = value_to_param_string(other);
                    url.query_pairs_mut().append_pair(q, &s);
                }
            }
        }
    }
    Ok(url)
}

fn substitute_server_vars(template: &str, vars: Option<&Value>) -> String {
    let mut out = template.to_string();
    if let Some(map) = vars.and_then(Value::as_object) {
        for (name, spec) in map {
            if let Some(def) = spec.get("default").and_then(Value::as_str) {
                out = out.replace(&format!("{{{name}}}"), def);
            }
        }
    }
    out
}

fn path_placeholder_names(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = path;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        if let Some(end) = after.find('}') {
            let name = &after[..end];
            if !name.is_empty()
                && !name.contains('/')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !out.iter().any(|x| x == name)
            {
                out.push(name.to_string());
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    out
}

struct ExtractedTool {
    name: String,
    description: String,
    parameters: Value,
    payload: Value,
}

fn extract_tools(spec: &Value, base_url: &str, allow_private: bool) -> Vec<ExtractedTool> {
    let mut extracted = Vec::new();
    let mut used_names = HashSet::new();
    let Some(paths) = spec.get("paths").and_then(Value::as_object) else {
        return extracted;
    };
    let spec_title = spec
        .get("info")
        .and_then(|i| i.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("OpenAPI")
        .to_string();

    let mut path_entries: Vec<(&String, &Value)> = paths.iter().collect();
    path_entries.sort_by(|a, b| a.0.cmp(b.0));

    for (path, item) in path_entries {
        if !path.starts_with('/') || !item.is_object() {
            continue;
        }
        for method in METHODS {
            if extracted.len() >= MAX_TOOLS_PER_IMPORT {
                return extracted;
            }
            let Some(op) = item.get(method).filter(|v| v.is_object()) else {
                continue;
            };

            let mut param_map: BTreeMap<(String, String), Value> = BTreeMap::new();
            for source in [item.get("parameters"), op.get("parameters")] {
                if let Some(arr) = source.and_then(Value::as_array) {
                    for raw_p in arr {
                        let p = resolve_refs(raw_p, spec, 0);
                        let (Some(name), Some(loc)) = (
                            p.get("name").and_then(Value::as_str),
                            p.get("in").and_then(Value::as_str),
                        ) else {
                            continue;
                        };
                        param_map.insert((loc.to_string(), name.to_string()), p);
                    }
                }
            }

            let mut path_params: Vec<String> = Vec::new();
            let mut query_params: Vec<String> = Vec::new();
            let mut properties = Map::new();
            let mut required: Vec<String> = Vec::new();
            let mut swagger_body_schema: Option<Value> = None;

            for ((loc, name), p) in &param_map {
                if loc == "path" {
                    if !path_params.contains(name) {
                        path_params.push(name.clone());
                    }
                    if !required.contains(name) {
                        required.push(name.clone());
                    }
                } else if loc == "query" {
                    if !query_params.contains(name) {
                        query_params.push(name.clone());
                    }
                    if p.get("required").and_then(Value::as_bool) == Some(true)
                        && !required.contains(name)
                    {
                        required.push(name.clone());
                    }
                } else if loc == "body" {
                    swagger_body_schema = p.get("schema").cloned();
                    continue;
                } else {
                    continue;
                }

                let mut schema = p
                    .get("schema")
                    .filter(|s| s.is_object())
                    .cloned()
                    .or_else(|| {
                        p.get("type").and_then(Value::as_str).map(|t| {
                            let mut m = Map::new();
                            m.insert("type".to_string(), json!(t));
                            if let Some(items) = p.get("items") {
                                m.insert("items".to_string(), items.clone());
                            }
                            if let Some(en) = p.get("enum") {
                                m.insert("enum".to_string(), en.clone());
                            }
                            Value::Object(m)
                        })
                    })
                    .unwrap_or_else(|| json!({ "type": "string" }));
                if let Some(desc) = p.get("description").and_then(Value::as_str) {
                    if let Some(m) = schema.as_object_mut() {
                        m.entry("description".to_string())
                            .or_insert_with(|| json!(desc));
                    }
                }
                properties.insert(name.clone(), schema);
            }

            for ph in path_placeholder_names(path) {
                if !path_params.contains(&ph) {
                    path_params.push(ph.clone());
                }
                if !required.contains(&ph) {
                    required.push(ph.clone());
                }
                if !properties.contains_key(&ph) {
                    properties.insert(ph, json!({ "type": "string" }));
                }
            }

            let mut body_fields: Vec<String> = Vec::new();
            let mut body_passthrough = false;
            let body_schema: Option<Value> = op
                .get("requestBody")
                .map(|rb| resolve_refs(rb, spec, 0))
                .and_then(|rb| {
                    let content = rb.get("content")?.as_object()?;
                    let ct = if content.contains_key("application/json") {
                        "application/json"
                    } else {
                        content
                            .keys()
                            .find(|k| k.contains("json"))
                            .map(String::as_str)?
                    };
                    content.get(ct)?.get("schema").cloned()
                })
                .or(swagger_body_schema);

            if let Some(schema) = body_schema {
                let resolved_schema = resolve_refs(&schema, spec, 0);
                let empty_map = Map::new();
                let props = resolved_schema
                    .get("properties")
                    .and_then(Value::as_object)
                    .unwrap_or(&empty_map);
                for (k, v) in props {
                    body_fields.push(k.clone());
                    if !properties.contains_key(k) {
                        properties.insert(k.clone(), v.clone());
                    }
                }
                if props.is_empty() {
                    body_passthrough = true;
                } else if let Some(req_arr) =
                    resolved_schema.get("required").and_then(Value::as_array)
                {
                    for r in req_arr {
                        if let Some(name) = r.as_str() {
                            if properties.contains_key(name)
                                && !required.contains(&name.to_string())
                            {
                                required.push(name.to_string());
                            }
                        }
                    }
                }
            }

            required.retain(|r| properties.contains_key(r));
            let raw_name = op
                .get("operationId")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    let clean_path = path
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                        .collect::<String>();
                    format!("{method}_{clean_path}")
                });
            let name = unique_tool_name(&raw_name, &mut used_names);
            let description = op
                .get("summary")
                .or_else(|| op.get("description"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| trunc_chars(s.trim(), 1000))
                .unwrap_or_else(|| trunc_chars(&format!("{method} {path}"), 1000));

            let parameters = json!({
                "type": "object",
                "properties": Value::Object(properties),
                "required": required,
            });
            let method_upper = method.to_ascii_uppercase();
            let payload = json!({
                "name": name,
                "description": description,
                "parameters": parameters,
                "baseUrl": base_url,
                "method": method_upper,
                "path": path,
                "pathParams": path_params,
                "queryParams": query_params,
                "bodyFields": body_fields,
                "bodyPassthrough": body_passthrough,
                "allowPrivate": allow_private,
                "specTitle": spec_title,
            });
            extracted.push(ExtractedTool {
                name,
                description,
                parameters,
                payload,
            });
        }
    }
    extracted
}

fn resolve_base_url(body: &Value, spec: &Value, spec_url: Option<&str>) -> Result<String, String> {
    let first_server = spec
        .get("servers")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first());
    let vars = first_server.and_then(|s| s.get("variables"));

    let candidate = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            first_server
                .and_then(|s| s.get("url"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| {
            spec.get("host").and_then(Value::as_str).map(|host| {
                let scheme = spec
                    .get("schemes")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .unwrap_or("https");
                let prefix = spec
                    .get("basePath")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim_end_matches('/');
                format!("{scheme}://{host}{prefix}")
            })
        });

    let Some(raw) = candidate else {
        return Err("Field 'baseUrl' is required (no servers entry in spec)".to_string());
    };
    let mut resolved = substitute_server_vars(&raw, vars);
    if resolved.starts_with('/') {
        let origin = spec_url
            .and_then(|u| reqwest::Url::parse(u).ok())
            .and_then(|u| {
                u.host_str().map(|h| {
                    let scheme = u.scheme();
                    match u.port() {
                        Some(p) => format!("{scheme}://{h}:{p}"),
                        None => format!("{scheme}://{h}"),
                    }
                })
            })
            .ok_or_else(|| "Relative server URL requires an absolute 'baseUrl'".to_string())?;
        resolved = format!("{origin}{resolved}");
    }
    if resolved.contains('{') || resolved.contains('}') {
        return Err("baseUrl contains unresolved template variables".to_string());
    }
    Ok(resolved.trim_end_matches('/').to_string())
}

pub async fn import_openapi(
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
    let allow_private = match body.get("allowPrivate").filter(|v| !v.is_null()) {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return invalid_request_error("Field 'allowPrivate' must be a boolean"),
    };

    let mut fetched_url: Option<String> = None;
    let spec: Value = if let Some(url) = body
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match fetch_text_bounded(url, allow_private, 3_000_000, Duration::from_secs(10)).await {
            Ok((status, text)) if (200..300).contains(&status) => {
                match serde_json::from_str::<Value>(&text) {
                    Ok(v) => {
                        fetched_url = Some(url.to_string());
                        v
                    }
                    Err(_) => return invalid_request_error("Fetched spec is not valid JSON"),
                }
            }
            Ok(_) => return invalid_request_error("Failed to fetch OpenAPI spec from url"),
            Err(msg) => return invalid_request_error(format!("Failed to fetch spec: {msg}")),
        }
    } else {
        match body.get("spec") {
            Some(Value::Object(_)) => body.get("spec").cloned().unwrap_or(Value::Null),
            Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
                Ok(v) if v.is_object() => v,
                _ => {
                    return invalid_request_error("Field 'spec' string is not a valid JSON object");
                }
            },
            _ => return invalid_request_error("Either 'spec' or 'url' is required"),
        }
    };

    if !spec.get("paths").is_some_and(Value::is_object) {
        return invalid_request_error("Spec must be an OpenAPI object with 'paths'");
    }

    let base_url = match resolve_base_url(&body, &spec, fetched_url.as_deref()) {
        Ok(b) => b,
        Err(msg) => return invalid_request_error(msg),
    };
    if let Err(msg) = validate_outbound_url(&base_url, allow_private).await {
        return invalid_request_error(format!("baseUrl is not allowed: {msg}"));
    }

    let extracted = extract_tools(&spec, &base_url, allow_private);
    let existing = match state.storage.list_webui_kv(&auth.user_id, TOOL_KIND).await {
        Ok(rows) => rows,
        Err(err) => return storage_error_response(&err, "import_openapi_list"),
    };
    let new_names: HashSet<&str> = extracted.iter().map(|t| t.name.as_str()).collect();
    let kept_existing = existing
        .iter()
        .filter(|r| !new_names.contains(r.id.as_str()))
        .count();
    if kept_existing + extracted.len() > MAX_TOOLS_PER_USER {
        return invalid_request_error("OpenAPI tool limit of 100 per user would be exceeded");
    }

    let ts = now_ms();
    let spec_title = spec
        .get("info")
        .and_then(|i| i.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("OpenAPI")
        .to_string();
    for tool in &extracted {
        let Ok(payload_json) = serde_json::to_string(&tool.payload) else {
            return invalid_request_error("Failed to serialize tool payload");
        };
        if let Err(err) = state
            .storage
            .upsert_webui_kv(&auth.user_id, TOOL_KIND, &tool.name, &payload_json, ts)
            .await
        {
            return storage_error_response(&err, "import_openapi_upsert");
        }
    }

    let tools: Vec<Value> = extracted
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
        })
        .collect();
    (
        StatusCode::OK,
        Json(json!({
            "tools": tools,
            "count": tools.len(),
            "specTitle": spec_title,
        })),
    )
        .into_response()
}

pub async fn list_openapi_tools(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state.storage.list_webui_kv(&auth.user_id, TOOL_KIND).await {
        Ok(rows) => {
            let mut tools: Vec<Value> = rows
                .iter()
                .filter_map(|r| serde_json::from_str::<Value>(&r.payload_json).ok())
                .map(|v| {
                    json!({
                        "name": v.get("name").cloned().unwrap_or(Value::Null),
                        "description": v.get("description").cloned().unwrap_or(json!("")),
                        "parameters": v.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object"})),
                    })
                })
                .collect();
            tools.sort_by(|a, b| {
                a.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .cmp(b.get("name").and_then(Value::as_str).unwrap_or(""))
            });
            (StatusCode::OK, Json(json!({ "tools": tools }))).into_response()
        }
        Err(err) => storage_error_response(&err, "list_openapi_tools"),
    }
}

pub async fn delete_openapi_tool(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(name): Path<String>,
) -> Response {
    if !valid_tool_name(&name) {
        return invalid_request_error("Invalid tool name");
    }
    match state
        .storage
        .delete_webui_kv(&auth.user_id, TOOL_KIND, &name)
        .await
    {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "name": name, "deleted": deleted })),
        )
            .into_response(),
        Err(err) => storage_error_response(&err, "delete_openapi_tool"),
    }
}

fn string_list_field(payload: &Value, key: &str) -> Vec<String> {
    payload
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub async fn call_openapi_tool(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object with 'name' and 'arguments'");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let Some(name) = body.get("name").and_then(Value::as_str) else {
        return invalid_request_error("Field 'name' must be a string");
    };
    if !valid_tool_name(name) {
        return invalid_request_error("Field 'name' is invalid");
    }
    let empty_args = json!({});
    let args = body
        .get("arguments")
        .filter(|v| !v.is_null())
        .unwrap_or(&empty_args);
    if !args.is_object() {
        return invalid_request_error("Field 'arguments' must be a JSON object");
    }
    if serde_json::to_string(args)
        .map(|s| s.len() > 32_768)
        .unwrap_or(true)
    {
        return invalid_request_error("Field 'arguments' exceeds 32KB");
    }

    let row = match state
        .storage
        .get_webui_kv(&auth.user_id, TOOL_KIND, name)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return not_found_error("OpenAPI tool was not found"),
        Err(err) => return storage_error_response(&err, "call_openapi_tool_get"),
    };
    let Ok(tool) = serde_json::from_str::<Value>(&row.payload_json) else {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "Stored tool definition is corrupted",
            None,
        );
    };

    let base = tool.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let path = tool.get("path").and_then(Value::as_str).unwrap_or("");
    let path_params = string_list_field(&tool, "pathParams");
    let query_params = string_list_field(&tool, "queryParams");
    let body_fields = string_list_field(&tool, "bodyFields");
    let body_passthrough = tool
        .get("bodyPassthrough")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_private = tool
        .get("allowPrivate")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let method_str = tool.get("method").and_then(Value::as_str).unwrap_or("GET");
    let Ok(method) = reqwest::Method::from_bytes(method_str.as_bytes()) else {
        return invalid_request_error("Stored tool method is invalid");
    };

    let url = match build_openapi_url(base, path, args, &path_params, &query_params) {
        Ok(u) => u,
        Err(msg) => return invalid_request_error(msg),
    };
    if let Err(msg) = validate_outbound_url(url.as_str(), allow_private).await {
        return invalid_request_error(format!("Tool URL is not permitted: {msg}"));
    }

    let mut body_map = Map::new();
    if method != reqwest::Method::GET
        && method != reqwest::Method::HEAD
        && method != reqwest::Method::DELETE
    {
        if body_passthrough {
            let path_set: HashSet<&str> = path_params.iter().map(String::as_str).collect();
            let query_set: HashSet<&str> = query_params.iter().map(String::as_str).collect();
            if let Some(obj) = args.as_object() {
                for (k, v) in obj {
                    if !path_set.contains(k.as_str()) && !query_set.contains(k.as_str()) {
                        body_map.insert(k.clone(), v.clone());
                    }
                }
            }
        } else if let Some(obj) = args.as_object() {
            for f in &body_fields {
                if let Some(v) = obj.get(f) {
                    body_map.insert(f.clone(), v.clone());
                }
            }
        }
    }

    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return error_response(
                StatusCode::BAD_GATEWAY,
                "server_error",
                "Failed to build HTTP client",
                None,
            );
        }
    };
    let mut req = client.request(method, url);
    if !body_map.is_empty() {
        req = req.json(&Value::Object(body_map));
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e.without_url(), "OpenAPI tool request failed");
            return error_response(
                StatusCode::BAD_GATEWAY,
                "server_error",
                "OpenAPI tool request failed",
                None,
            );
        }
    };
    let status = resp.status();
    let mut resp = resp;
    let mut buf: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                if buf.len().saturating_add(chunk.len()) > 512_000 {
                    let remaining = 512_000usize.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..remaining.min(chunk.len())]);
                    truncated = true;
                    break;
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    let full_text = String::from_utf8_lossy(&buf).into_owned();
    let char_count = full_text.chars().count();
    let body_str = trunc_chars(&full_text, 32_000);
    if char_count > 32_000 {
        truncated = true;
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": status.is_success(),
            "status": status.as_u16(),
            "body": body_str,
            "truncated": truncated,
        })),
    )
        .into_response()
}
