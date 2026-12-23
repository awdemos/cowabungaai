//! OpenAI-compatible chat completion types.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::ApiError;

pub const MAX_TOKENS_CAP: i64 = 32_768;
pub const MAX_STOP_SEQUENCES: usize = 4;
pub const MAX_MESSAGES: usize = 4_096;
pub const MAX_PROMPT_CHARS: usize = 4 * 1024 * 1024;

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
        let mut total_chars = 0usize;
        for message in &self.messages {
            match message.role.as_str() {
                "system" | "user" | "assistant" | "tool" => {}
                _ => {
                    let role_preview: String = message.role.chars().take(64).collect();
                    return Err(ApiError::InvalidRequest(format!(
                        "unsupported message role '{role_preview}'; expected system, user, assistant, or tool"
                    )));
                }
            }
            total_chars = total_chars.saturating_add(message.content_as_string().chars().count());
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
        Ok(())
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
