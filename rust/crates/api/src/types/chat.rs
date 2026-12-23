//! OpenAI-compatible chat completion types.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::ApiError;

pub const MAX_TOKENS_CAP: i64 = 32_768;
pub const MAX_STOP_SEQUENCES: usize = 4;
pub const MAX_MESSAGES: usize = 4_096;
/// Maximum total prompt characters. Aligned with `GUARD_BODY_LIMIT_BYTES`
/// (32 MiB) in `router.rs`: worst-case JSON escaping (`\uXXXX`, 6 bytes/char)
/// for this budget is 24 MiB plus envelope overhead, so any prompt accepted
/// here fits within the chat guard and axum body byte budget without 413.
pub const MAX_PROMPT_CHARS: usize = 4 * 1024 * 1024;
pub const MAX_USER_CHARS: usize = 256;

/// Request body for `POST /v1/chat/completions`.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatCompletionRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub max_tokens: Option<i64>,
    #[serde(default)]
    pub max_completion_tokens: Option<i64>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub top_p: Option<f32>,
    #[serde(default)]
    pub stop: Option<StopSequences>,
    pub functions: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub stream_options: Option<StreamOptions>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ChatCompletionRequest {
    pub fn validate(&self) -> Result<(), ApiError> {
        for (field, value) in [
            ("max_tokens", self.max_tokens),
            ("max_completion_tokens", self.max_completion_tokens),
        ] {
            if let Some(v) = value {
                if !(1..=MAX_TOKENS_CAP).contains(&v) {
                    return Err(ApiError::InvalidRequest(format!(
                        "{field} must be an integer between 1 and {MAX_TOKENS_CAP}"
                    )));
                }
            }
        }
        if let Some(t) = self.temperature {
            if !t.is_finite() || !(0.0..=2.0).contains(&t) {
                return Err(ApiError::InvalidRequest(
                    "temperature must be between 0 and 2".to_string(),
                ));
            }
        }
        if let Some(p) = self.top_p {
            if !p.is_finite() || p <= 0.0 || p > 1.0 {
                return Err(ApiError::InvalidRequest(
                    "top_p must be greater than 0 and at most 1".to_string(),
                ));
            }
        }
        if let Some(v) = self.extra.get("top_k").filter(|v| !v.is_null()) {
            if !v.as_i64().is_some_and(|k| (0..=200).contains(&k)) {
                return Err(ApiError::InvalidRequest(
                    "top_k must be an integer between 0 and 200 (0 disables top_k)".to_string(),
                ));
            }
        }
        for field in ["frequency_penalty", "presence_penalty"] {
            if let Some(v) = self.extra.get(field).filter(|v| !v.is_null()) {
                if !v
                    .as_f64()
                    .is_some_and(|f| f.is_finite() && (-2.0..=2.0).contains(&f))
                {
                    return Err(ApiError::InvalidRequest(format!(
                        "{field} must be a number between -2 and 2"
                    )));
                }
            }
        }
        if let Some(v) = self.extra.get("seed").filter(|v| !v.is_null()) {
            if !v.as_u64().is_some_and(|s| s <= u32::MAX as u64) {
                return Err(ApiError::InvalidRequest(
                    "seed must be a non-negative integer up to 4294967295".to_string(),
                ));
            }
        }
        if self.messages.is_empty() {
            return Err(ApiError::InvalidRequest(
                "messages must not be empty".to_string(),
            ));
        }
        if self.messages.len() > MAX_MESSAGES {
            return Err(ApiError::InvalidRequest(format!(
                "too many messages (maximum {MAX_MESSAGES})"
            )));
        }
        self.validate_tools_and_tool_choice()?;
        let mut total_chars = 0usize;
        let mut total_image_url_chars = 0usize;
        for message in &self.messages {
            match message.role.as_str() {
                "system" | "developer" | "user" | "assistant" | "tool" => {}
                _ => {
                    let role_preview: String = message.role.chars().take(64).collect();
                    return Err(ApiError::InvalidRequest(format!(
                        "unsupported message role '{role_preview}'; expected system, developer, user, assistant, or tool"
                    )));
                }
            }
            total_chars = total_chars.saturating_add(message.content_as_string().chars().count());
            if message.role == "tool" {
                if let Some(content) = &message.content {
                    if !content.is_string() {
                        return Err(ApiError::InvalidRequest(
                            "tool message content must be a string".to_string(),
                        ));
                    }
                }
            }
            if let Some(Value::Array(parts)) = &message.content {
                if parts.len() > MAX_CONTENT_PARTS {
                    return Err(ApiError::InvalidRequest(format!(
                        "message content array may contain at most {MAX_CONTENT_PARTS} parts"
                    )));
                }
                for part in parts {
                    let Some(obj) = part.as_object() else {
                        return Err(ApiError::InvalidRequest(
                            "content parts must be objects".to_string(),
                        ));
                    };
                    match obj.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if obj.get("text").and_then(Value::as_str).is_none() {
                                return Err(ApiError::InvalidRequest(
                                    "text content part requires a string 'text' field".to_string(),
                                ));
                            }
                        }
                        Some("image_url") => {
                            let url = obj
                                .get("image_url")
                                .and_then(|v| v.get("url"))
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    ApiError::InvalidRequest(
                                        "image_url content part requires image_url.url string"
                                            .to_string(),
                                    )
                                })?;
                            if !is_valid_image_url(url) {
                                return Err(ApiError::InvalidRequest(
                                    "image_url must be a data:image/png;base64, data:image/jpeg;base64, or data:image/webp;base64, URL up to 8000000 chars, or an http(s) URL up to 2048 chars"
                                        .to_string(),
                                ));
                            }
                            total_image_url_chars =
                                total_image_url_chars.saturating_add(url.chars().count());
                            if total_image_url_chars > MAX_TOTAL_IMAGE_URL_CHARS {
                                return Err(ApiError::InvalidRequest(
                                    "total image URL characters exceed maximum budget".to_string(),
                                ));
                            }
                        }
                        _ => {
                            return Err(ApiError::InvalidRequest(
                                "unsupported content part type; expected 'text' or 'image_url'"
                                    .to_string(),
                            ));
                        }
                    }
                }
            }
            if let Some(v) = message.extra.get("tool_calls").filter(|v| !v.is_null()) {
                let Some(arr) = v.as_array() else {
                    return Err(ApiError::InvalidRequest(
                        "message tool_calls must be an array".to_string(),
                    ));
                };
                if arr.len() > MAX_TOOL_CALLS {
                    return Err(ApiError::InvalidRequest(format!(
                        "message tool_calls may contain at most {MAX_TOOL_CALLS} items"
                    )));
                }
                for tc in arr {
                    let valid = tc
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| !id.is_empty() && id.chars().count() <= 128)
                        && tc
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                            .is_some_and(is_safe_function_name)
                        && tc
                            .get("function")
                            .and_then(|f| f.get("arguments"))
                            .and_then(Value::as_str)
                            .is_some_and(|a| a.chars().count() <= 16000);
                    if !valid {
                        return Err(ApiError::InvalidRequest(
                            "each tool_call requires id (1..128 chars) and function with safe name and arguments string (<=16000 chars)"
                                .to_string(),
                        ));
                    }
                }
            }
            if let Some(v) = message.extra.get("tool_call_id").filter(|v| !v.is_null()) {
                if !v
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s.chars().count() <= 128)
                {
                    return Err(ApiError::InvalidRequest(
                        "tool_call_id must be a non-empty string of at most 128 characters"
                            .to_string(),
                    ));
                }
            }
        }
        if total_chars > MAX_PROMPT_CHARS {
            return Err(ApiError::InvalidRequest(
                "prompt exceeds maximum character budget".to_string(),
            ));
        }
        if let Some(stop) = &self.stop {
            stop.validate()?;
        }
        if let Some(effort) = self.extra.get("reasoning_effort") {
            match effort.as_str() {
                Some(s) if !s.trim().is_empty() => {}
                _ => {
                    return Err(ApiError::InvalidRequest(
                        "reasoning_effort must be a non-empty string".to_string(),
                    ));
                }
            }
        }
        if let Some(n) = self.extra.get("n") {
            if !n.is_null() && n.as_i64() != Some(1) {
                return Err(ApiError::InvalidRequest(
                    "parameter n must be 1 or omitted; multi-sampling is not supported".to_string(),
                ));
            }
        }
        if let Some(user) = self.extra.get("user") {
            if !user.is_null() {
                let valid = user.as_str().is_some_and(|s| {
                    let len = s.chars().count();
                    len > 0 && len <= MAX_USER_CHARS
                });
                if !valid {
                    return Err(ApiError::InvalidRequest(format!(
                        "user must be a non-empty string of at most {MAX_USER_CHARS} characters"
                    )));
                }
            }
        }
        if let Some(parallel) = self.extra.get("parallel_tool_calls") {
            if !parallel.is_null() && !parallel.is_boolean() {
                return Err(ApiError::InvalidRequest(
                    "parallel_tool_calls must be a boolean".to_string(),
                ));
            }
        }
        if let Some(functions) = &self.functions {
            for f in functions {
                let valid_name = f
                    .get("name")
                    .and_then(|name| name.as_str())
                    .is_some_and(|name| !name.is_empty());
                if !valid_name {
                    return Err(ApiError::InvalidRequest(
                        "functions entries must be objects with a non-empty function.name"
                            .to_string(),
                    ));
                }
            }
        }
        if let Some(function_call) = self.extra.get("function_call") {
            if !function_call.is_null() && !is_valid_function_call(function_call) {
                return Err(ApiError::InvalidRequest(
                    "function_call must be \"none\", \"auto\", or an object {\"name\": \"<name>\"}"
                        .to_string(),
                ));
            }
        }
        validate_response_format(self.extra.get("response_format"))?;
        Ok(())
    }

    fn validate_tools_and_tool_choice(&self) -> Result<(), ApiError> {
        if let Some(v) = self.extra.get("tools").filter(|v| !v.is_null()) {
            let Some(arr) = v.as_array() else {
                return Err(ApiError::InvalidRequest(
                    "tools must be an array".to_string(),
                ));
            };
            if arr.len() > MAX_TOOLS {
                return Err(ApiError::InvalidRequest(format!(
                    "tools may contain at most {MAX_TOOLS} items"
                )));
            }
            for item in arr {
                let valid = item
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .is_some_and(is_safe_function_name);
                if !valid {
                    return Err(ApiError::InvalidRequest(
                        "each tool must be an object with function.name matching [A-Za-z0-9_-]{1,64}"
                            .to_string(),
                    ));
                }
            }
            let size = serde_json::to_string(v)
                .map(|s| s.len())
                .unwrap_or(usize::MAX);
            if size > MAX_TOOLS_BYTES {
                return Err(ApiError::InvalidRequest(format!(
                    "tools serialized size must not exceed {MAX_TOOLS_BYTES} bytes"
                )));
            }
        }
        if let Some(v) = self.extra.get("tool_choice").filter(|v| !v.is_null()) {
            let ok = match v {
                Value::String(s) => matches!(s.as_str(), "auto" | "none" | "required"),
                Value::Object(_) => {
                    v.get("type").and_then(Value::as_str) == Some("function")
                        && v.get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                            .is_some_and(is_safe_function_name)
                }
                _ => false,
            };
            if !ok {
                return Err(ApiError::InvalidRequest(
                    "tool_choice must be \"auto\", \"none\", \"required\", or {\"type\":\"function\",\"function\":{\"name\":\"...\"}}"
                        .to_string(),
                ));
            }
        }
        Ok(())
    }
}

pub const MAX_TOOLS: usize = 16;
pub const MAX_TOOLS_BYTES: usize = 65_536;
pub const MAX_TOOL_CALLS: usize = 16;
pub const MAX_CONTENT_PARTS: usize = 16;
pub const MAX_TOTAL_IMAGE_URL_CHARS: usize = 24_000_000;

const MAX_RESPONSE_FORMAT_BYTES: usize = 65_536;
const MAX_JSON_SCHEMA_BYTES: usize = 32_768;

fn validate_response_format(value: Option<&Value>) -> Result<(), ApiError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let Some(obj) = value.as_object() else {
        return Err(ApiError::InvalidRequest(
            "response_format must be a JSON object".to_string(),
        ));
    };
    let size = serde_json::to_string(value)
        .map(|s| s.len())
        .unwrap_or(usize::MAX);
    if size > MAX_RESPONSE_FORMAT_BYTES {
        return Err(ApiError::InvalidRequest(
            "response_format serialized size must not exceed 65536 bytes".to_string(),
        ));
    }
    match obj.get("type").and_then(Value::as_str) {
        Some("json_object") => Ok(()),
        Some("json_schema") => {
            let js = obj
                .get("json_schema")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    ApiError::InvalidRequest(
                        "response_format with type json_schema requires a json_schema object"
                            .to_string(),
                    )
                })?;
            let name_ok = js
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(is_safe_function_name);
            if !name_ok {
                return Err(ApiError::InvalidRequest(
                    "response_format json_schema.name must match [A-Za-z0-9_-]{1,64}".to_string(),
                ));
            }
            let Some(schema) = js.get("schema").filter(|s| s.is_object()) else {
                return Err(ApiError::InvalidRequest(
                    "response_format json_schema.schema must be an object".to_string(),
                ));
            };
            let schema_size = serde_json::to_string(schema)
                .map(|s| s.len())
                .unwrap_or(usize::MAX);
            if schema_size > MAX_JSON_SCHEMA_BYTES {
                return Err(ApiError::InvalidRequest(
                    "response_format json_schema.schema serialized size must not exceed 32768 bytes"
                        .to_string(),
                ));
            }
            Ok(())
        }
        _ => Err(ApiError::InvalidRequest(
            "response_format.type must be \"json_object\" or \"json_schema\"".to_string(),
        )),
    }
}

fn is_safe_function_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_image_url(url: &str) -> bool {
    for prefix in [
        "data:image/png;base64,",
        "data:image/jpeg;base64,",
        "data:image/webp;base64,",
    ] {
        if url.starts_with(prefix) {
            return url.chars().count() <= 8_000_000;
        }
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        return url.chars().count() <= 2048;
    }
    false
}

fn is_valid_function_call(value: &Value) -> bool {
    match value {
        Value::String(s) => s == "auto" || s == "none",
        Value::Object(obj) => obj
            .get("name")
            .and_then(|n| n.as_str())
            .is_some_and(|n| !n.is_empty()),
        _ => false,
    }
}

/// OpenAI `stop` parameter: either a single string or an array of strings.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum StopSequences {
    One(String),
    Many(Vec<String>),
}

impl StopSequences {
    pub fn validate(&self) -> Result<(), ApiError> {
        match self {
            StopSequences::One(s) => {
                if s.is_empty() {
                    return Err(ApiError::InvalidRequest(
                        "stop sequence must not be empty".to_string(),
                    ));
                }
            }
            StopSequences::Many(items) => {
                if items.len() > MAX_STOP_SEQUENCES {
                    return Err(ApiError::InvalidRequest(format!(
                        "stop may contain at most {MAX_STOP_SEQUENCES} sequences"
                    )));
                }
                if items.iter().any(|s| s.is_empty()) {
                    return Err(ApiError::InvalidRequest(
                        "stop sequences must not be empty strings".to_string(),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn to_vec(&self) -> Vec<String> {
        match self {
            StopSequences::One(s) => vec![s.clone()],
            StopSequences::Many(items) => items.clone(),
        }
    }
}

/// Options for streaming responses.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct StreamOptions {
    #[serde(default)]
    pub include_usage: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A chat message. Extra OpenAI fields (`tool_calls`, `tool_call_id`, etc.) are
/// preserved verbatim in `extra` for round-tripping to OpenAI backends.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ChatMessage {
    /// Return content as a plain string. If content is an array of text blocks,
    /// concatenate the text parts.
    pub fn content_as_string(&self) -> String {
        match &self.content {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Array(parts)) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join(""),
            _ => String::new(),
        }
    }
}

/// Non-streaming chat completion response.
#[derive(Debug, Clone, Serialize)]
pub struct ChatCompletionResponse {
    pub id: String,
    pub object: &'static str,
    pub created: i64,
    pub model: String,
    pub choices: Vec<ChatChoice>,
    pub usage: Usage,
}

/// A single choice in a non-streaming response.
#[derive(Debug, Clone, Serialize)]
pub struct ChatChoice {
    pub index: usize,
    pub message: ChatMessage,
    pub finish_reason: Option<String>,
}

/// Token usage statistics.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: i32,
    pub completion_tokens: i32,
    pub total_tokens: i32,
}

/// Streaming chat completion chunk.
#[derive(Debug, Clone, Serialize)]
pub struct ChatCompletionChunk {
    pub id: String,
    pub object: &'static str,
    pub created: i64,
    pub model: String,
    pub choices: Vec<ChatStreamChoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// A single choice in a streaming chunk.
#[derive(Debug, Clone, Serialize)]
pub struct ChatStreamChoice {
    pub index: usize,
    pub delta: ChatDelta,
    pub finish_reason: Option<String>,
}

/// Delta content in a streaming chunk.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ChatDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
}

#[cfg(test)]
mod extra_sampling_tests {
    use super::*;
    use serde_json::json;

    fn validate_with(extra: Value) -> Result<(), ApiError> {
        let mut base = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}]
        });
        if let (Some(d), Some(s)) = (base.as_object_mut(), extra.as_object()) {
            for (k, v) in s {
                d.insert(k.clone(), v.clone());
            }
        }
        let req: ChatCompletionRequest = serde_json::from_value(base).unwrap();
        req.validate()
    }

    #[test]
    fn top_k_penalties_seed_validation_matches_contract() {
        assert!(validate_with(json!({"top_k": 0})).is_ok());
        assert!(validate_with(json!({"top_k": 40})).is_ok());
        assert!(validate_with(json!({"top_k": 200})).is_ok());
        for bad_k in [json!(-1), json!(201), json!(1.5), json!("40")] {
            assert!(
                validate_with(json!({"top_k": bad_k})).is_err(),
                "top_k {bad_k} must fail"
            );
        }

        assert!(validate_with(json!({"frequency_penalty": -2.0, "presence_penalty": 2.0})).is_ok());
        assert!(validate_with(json!({"frequency_penalty": 2.5})).is_err());
        assert!(validate_with(json!({"presence_penalty": -0.5})).is_ok());
        assert!(validate_with(json!({"presence_penalty": -2.5})).is_err());

        assert!(validate_with(json!({"seed": 0})).is_ok());
        assert!(validate_with(json!({"seed": 4294967295u64})).is_ok());
        assert!(validate_with(json!({"seed": -1})).is_err());
        assert!(validate_with(json!({"seed": 4294967296u64})).is_err());
    }

    fn validate_body(body: Value) -> Result<(), ApiError> {
        let req: ChatCompletionRequest = serde_json::from_value(body).unwrap();
        req.validate()
    }

    #[test]
    fn tools_and_tool_choice_validation_rules() {
        let good_tool = json!({"type": "function", "function": {"name": "calc_1-x", "parameters": {"type": "object"}}});
        assert!(validate_with(json!({"tools": [good_tool]})).is_ok());
        assert!(validate_with(json!({"tools": [], "tool_choice": "auto"})).is_ok());
        assert!(validate_with(json!({"tool_choice": "required"})).is_ok());
        assert!(
            validate_with(json!({"tool_choice": {"type": "function", "function": {"name": "f"}}}))
                .is_ok()
        );
        assert!(validate_with(json!({"tool_choice": Value::Null})).is_ok());

        assert!(validate_with(json!({"tools": "nope"})).is_err());
        let too_many = (0..17)
            .map(|_| json!({"type": "function", "function": {"name": "f"}}))
            .collect::<Vec<_>>();
        assert!(validate_with(json!({"tools": too_many})).is_err());
        for bad_tool in [
            json!({"function": {"name": ""}}),
            json!({"function": {"name": "has space"}}),
            json!({"function": {"name": "a".repeat(65)}}),
            json!({"function": {}}),
            json!("not-object"),
        ] {
            assert!(validate_with(json!({"tools": [bad_tool]})).is_err());
        }
        for bad_choice in [
            json!("sometimes"),
            json!(1),
            json!({"type": "function", "function": {"name": "bad name"}}),
            json!({"type": "other", "function": {"name": "ok"}}),
        ] {
            assert!(validate_with(json!({"tool_choice": bad_choice})).is_err());
        }
        let oversized = "x".repeat(70_000);
        assert!(
            validate_with(json!({"tools": [{"type": "function", "function": {"name": "f", "description": oversized}}]}))
                .is_err()
        );
    }

    #[test]
    fn tool_messages_tool_calls_and_multimodal_validation() {
        let ok = json!({
            "model": "m",
            "messages": [
                {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "ok"},
                {"role": "user", "content": [{"type": "text", "text": "describe"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}]}
            ]
        });
        assert!(validate_body(ok).is_ok());

        let http_img = json!({
            "model": "m",
            "messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]}]
        });
        assert!(validate_body(http_img).is_ok());

        for bad_messages in [
            json!([{"role": "tool", "tool_call_id": "c1", "content": {"x": 1}}]),
            json!([{"role": "tool", "tool_call_id": 123, "content": "ok"}]),
            json!([{"role": "assistant", "content": null, "tool_calls": [{"id": "", "function": {"name": "f", "arguments": ""}}]}]),
            json!([{"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "function": {"name": "bad name", "arguments": ""}}]}]),
            json!([{"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "function": {"name": "f", "arguments": "x".repeat(16001)}}]}]),
            json!([{"role": "assistant", "content": null, "tool_calls": "bad"}]),
            json!([{"role": "user", "content": [{"type": "text"}]}]),
            json!([{"role": "user", "content": [{"type": "audio_url", "audio_url": {"url": "x"}}]}]),
            json!([{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/gif;base64,AAAA"}}]}]),
            json!([{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "javascript:alert(1)"}}]}]),
            json!([{"role": "user", "content": (0..17).map(|_| json!({"type": "text", "text": "a"})).collect::<Vec<_>>()}]),
        ] {
            assert!(
                validate_body(json!({"model": "m", "messages": bad_messages})).is_err(),
                "expected rejection"
            );
        }

        let big_http = format!("https://example.com/{}", "a".repeat(3000));
        assert!(
            validate_body(json!({
                "model": "m",
                "messages": [
                    {"role": "user", "content": [{"type": "image_url", "image_url": {"url": big_http.clone()}}]}
                ]
            }))
            .is_err()
        );
    }

    #[test]
    fn response_format_validation_accepts_and_rejects_expected_shapes() {
        assert!(
            validate_body(json!({
                "model": "m",
                "messages": [{"role": "user", "content": "hi"}],
                "response_format": {"type": "json_object"}
            }))
            .is_ok()
        );
        assert!(
            validate_body(json!({
                "model": "m",
                "messages": [{"role": "user", "content": "hi"}],
                "response_format": null
            }))
            .is_ok()
        );
        assert!(
            validate_body(json!({
                "model": "m",
                "messages": [{"role": "user", "content": "hi"}],
                "response_format": {
                    "type": "json_schema",
                    "json_schema": {
                        "name": "my_schema-1",
                        "schema": {"type": "object", "properties": {"x": {"type": "integer"}}}
                    }
                }
            }))
            .is_ok()
        );
        for bad_rf in [
            json!("json_object"),
            json!({"type": "text"}),
            json!({"type": "json_schema"}),
            json!({"type": "json_schema", "json_schema": {"name": "bad name", "schema": {}}}),
            json!({"type": "json_schema", "json_schema": {"name": "", "schema": {}}}),
            json!({"type": "json_schema", "json_schema": {"name": "ok", "schema": "not-object"}}),
            json!({"type": "json_schema", "json_schema": {"name": "a".repeat(65), "schema": {}}}),
            json!({"type": "json_object", "pad": "x".repeat(70_000)}),
            json!({"type": "json_schema", "json_schema": {"name": "ok", "schema": {"d": "x".repeat(33_000)}}}),
        ] {
            assert!(
                validate_body(json!({
                    "model": "m",
                    "messages": [{"role": "user", "content": "hi"}],
                    "response_format": bad_rf
                }))
                .is_err(),
                "expected rejection for {bad_rf}"
            );
        }
    }
}
