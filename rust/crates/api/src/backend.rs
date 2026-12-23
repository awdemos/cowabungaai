//! Backend client seam for gRPC model backends.

use std::collections::HashMap;

use async_trait::async_trait;
use cowabunga_sdk::generated::chat::{
    ChatCompletionChoice, ChatCompletionFinishReason,
    ChatCompletionRequest as GrpcChatCompletionRequest,
    ChatCompletionResponse as GrpcChatCompletionResponse, ChatItem, ChatRole, Usage,
    chat_completion_service_client::ChatCompletionServiceClient,
    chat_completion_stream_service_client::ChatCompletionStreamServiceClient,
};
use futures::stream::{BoxStream, StreamExt};
use tonic::transport::Channel;

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::types::ChatCompletionRequest;

/// Abstraction over the gRPC backend used to generate completions.
#[async_trait]
pub trait Backend: Send + Sync {
    /// Generate a single (non-streaming) chat completion.
    async fn complete(
        &self,
        auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<GrpcChatCompletionResponse, ApiError>;

    /// Generate a streaming chat completion.
    async fn complete_stream(
        &self,
        auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<BoxStream<'static, Result<GrpcChatCompletionResponse, ApiError>>, ApiError>;
}

/// A backend client that connects to gRPC model backend endpoints.
///
/// One connection (channel) is kept per model; unary and streaming service
/// clients are built on demand from the channel, so a single registration
/// supports both `complete` and `complete_stream`.
#[derive(Clone, Default)]
pub struct GrpcBackend {
    channels: HashMap<String, Channel>,
}

impl GrpcBackend {
    /// Create a backend with no configured endpoints. In a production deployment
    /// this would be populated from a config file or service discovery.
    pub fn new() -> Self {
        Self {
            channels: HashMap::new(),
        }
    }

    /// Register a backend endpoint for a model. Both the unary and streaming
    /// chat services are served from this one connection.
    pub async fn register(
        &mut self,
        model: impl Into<String>,
        dst: impl Into<tonic::transport::Endpoint>,
    ) -> Result<(), tonic::transport::Error> {
        let endpoint: tonic::transport::Endpoint = dst.into();
        let channel = endpoint.connect().await?;
        self.channels.insert(model.into(), channel);
        Ok(())
    }

    /// Whether a backend endpoint is registered for `model`.
    pub fn has_model(&self, model: &str) -> bool {
        self.channels.contains_key(model)
    }
}

/// Map an OpenAI role string onto the protobuf `ChatRole` enum.
fn role_to_proto(role: &str) -> ChatRole {
    match role {
        "system" => ChatRole::System,
        "user" => ChatRole::User,
        "function" => ChatRole::Function,
        _ => ChatRole::Assistant,
    }
}

fn build_grpc_request(request: &ChatCompletionRequest) -> GrpcChatCompletionRequest {
    let chat_items = request
        .messages
        .iter()
        .map(|message| ChatItem {
            role: role_to_proto(&message.role) as i32,
            content: message.content_as_string(),
        })
        .collect();
    let stop = match &request.stop {
        Some(stop) => vec![stop.clone()],
        None => Vec::new(),
    };
    GrpcChatCompletionRequest {
        chat_items,
        max_new_tokens: request.max_tokens,
        temperature: Some(request.temperature),
        top_k: None,
        top_p: Some(request.top_p),
        do_sample: None,
        n: None,
        stop,
        repetition_penalty: None,
        presence_penalty: None,
        frequency_penalty: None,
        best_of: None,
        logit_bias: Default::default(),
        return_full_text: None,
        truncate: None,
        typical_p: None,
        watermark: None,
        seed: None,
        user: None,
    }
}

#[async_trait]
impl Backend for GrpcBackend {
    async fn complete(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<GrpcChatCompletionResponse, ApiError> {
        let channel = self
            .channels
            .get(&request.model)
            .ok_or_else(|| ApiError::ModelNotAvailable(request.model.clone()))?;
        let mut client = ChatCompletionServiceClient::new(channel.clone());
        let response = client.chat_complete(build_grpc_request(&request)).await?;
        Ok(response.into_inner())
    }

    async fn complete_stream(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<BoxStream<'static, Result<GrpcChatCompletionResponse, ApiError>>, ApiError> {
        let channel = self
            .channels
            .get(&request.model)
            .ok_or_else(|| ApiError::ModelNotAvailable(request.model.clone()))?;
        let mut client = ChatCompletionStreamServiceClient::new(channel.clone());
        let response = client
            .chat_complete_stream(build_grpc_request(&request))
            .await?;
        let stream = response
            .into_inner()
            .map(|item| item.map_err(ApiError::Backend));
        Ok(stream.boxed())
    }
}

/// A stub backend that returns deterministic responses without a network hop.
/// Useful for tests and for bootstrapping the API before real backends are wired.
#[derive(Debug, Default, Clone)]
pub struct StubBackend;

#[async_trait]
impl Backend for StubBackend {
    async fn complete(
        &self,
        auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<GrpcChatCompletionResponse, ApiError> {
        let content = format!(
            "Hello {}, this is a stub response for model {}.",
            auth.user_id, request.model
        );
        let prompt_text: String = request
            .messages
            .iter()
            .map(|m| m.content_as_string())
            .collect::<Vec<_>>()
            .join("\n");
        let prompt_tokens =
            i32::try_from(prompt_text.split_whitespace().count()).unwrap_or(i32::MAX);
        let completion_tokens =
            i32::try_from(content.split_whitespace().count()).unwrap_or(i32::MAX);
        Ok(GrpcChatCompletionResponse {
            id: format!("stub-{}-complete", uuid::Uuid::new_v4()),
            object: "chat.completion".to_string(),
            created: chrono::Utc::now().timestamp(),
            choices: vec![ChatCompletionChoice {
                index: 0,
                chat_item: Some(ChatItem {
                    role: ChatRole::Assistant as i32,
                    content,
                }),
                finish_reason: ChatCompletionFinishReason::Stop as i32,
            }],
            usage: Some(Usage {
                prompt_tokens,
                completion_tokens,
                total_tokens: prompt_tokens.saturating_add(completion_tokens),
            }),
        })
    }

    async fn complete_stream(
        &self,
        auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<BoxStream<'static, Result<GrpcChatCompletionResponse, ApiError>>, ApiError> {
        let content = format!(
            "Hello {}, this is a stub stream for model {}.",
            auth.user_id, request.model
        );
        let model = request.model;
        let user_id = auth.user_id.clone();
        let words: Vec<String> = content.split_whitespace().map(String::from).collect();
        let stream = tokio_stream::iter(words.into_iter().enumerate()).then(move |(idx, word)| {
            let user_id = user_id.clone();
            let _model = model.clone();
            async move {
                let partial = if idx == 0 {
                    format!("Hello {}, this", user_id)
                } else {
                    word
                };
                Ok(GrpcChatCompletionResponse {
                    id: format!("stub-{}-stream", uuid::Uuid::new_v4()),
                    object: "chat.completion.chunk".to_string(),
                    created: chrono::Utc::now().timestamp(),
                    choices: vec![ChatCompletionChoice {
                        index: 0,
                        chat_item: Some(ChatItem {
                            role: ChatRole::Assistant as i32,
                            content: partial,
                        }),
                        finish_reason: ChatCompletionFinishReason::None as i32,
                    }],
                    usage: None,
                })
            }
        });
        Ok(stream.boxed())
    }
}


/// A backend that proxies requests to an existing OpenAI-compatible HTTP server
/// (such as a local llama.cpp or vLLM instance already serving Qwen4).
pub struct OpenAiCompatBackend {
    client: reqwest::Client,
    base_url: String,
    upstream_model: String,
    api_key: Option<String>,
}

impl OpenAiCompatBackend {
    pub fn new(base_url: String, upstream_model: String, api_key: Option<String>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("failed to build HTTP client");
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            upstream_model,
            api_key,
        }
    }

    fn build_body(&self, request: &ChatCompletionRequest, stream: bool) -> serde_json::Value {
        let mut body = serde_json::json!({
            "model": self.upstream_model,
            "messages": request.messages,
            "stream": stream,
            "max_tokens": request.max_tokens,
            "temperature": request.temperature,
            "top_p": request.top_p,
        });
        if let Some(stop) = &request.stop {
            body["stop"] = serde_json::Value::String(stop.clone());
        }
        if let Some(effort) = request.extra.get("reasoning_effort") {
            if let Some(e) = effort.as_str() {
                if matches!(e, "low" | "high" | "xhigh") {
                    body["reasoning_effort"] = serde_json::Value::String(e.to_string());
                }
            }
        }
        body
    }

    fn post(&self, body: &serde_json::Value) -> reqwest::RequestBuilder {
        let mut rb = self.client.post(format!("{}/chat/completions", self.base_url)).json(body);
        if let Some(key) = &self.api_key {
            if !key.is_empty() {
                rb = rb.bearer_auth(key);
            }
        }
        rb
    }

    fn map_response(resp: &serde_json::Value) -> GrpcChatCompletionResponse {
        let choice = resp.get("choices").and_then(|c| c.get(0));
        let msg = choice.and_then(|c| c.get("message"));
        let content = msg
            .and_then(|m| m.get("content"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let usage_v = resp.get("usage");
        let pt = usage_v
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32;
        let ct = usage_v
            .and_then(|u| u.get("completion_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32;
        let tt = usage_v
            .and_then(|u| u.get("total_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or((pt + ct) as i64) as i32;
        GrpcChatCompletionResponse {
            id: resp
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("chatcmpl-local")
                .to_string(),
            object: "chat.completion".to_string(),
            created: resp
                .get("created")
                .and_then(|v| v.as_i64())
                .unwrap_or_else(|| chrono::Utc::now().timestamp()),
            choices: vec![ChatCompletionChoice {
                index: 0,
                chat_item: Some(ChatItem {
                    role: ChatRole::Assistant as i32,
                    content,
                }),
                finish_reason: ChatCompletionFinishReason::Stop as i32,
            }],
            usage: Some(Usage {
                prompt_tokens: pt,
                completion_tokens: ct,
                total_tokens: tt,
            }),
        }
    }

    fn map_chunk(chunk: &serde_json::Value) -> GrpcChatCompletionResponse {
        let choice = chunk.get("choices").and_then(|c| c.get(0));
        let delta = choice.and_then(|c| c.get("delta"));
        let content = delta
            .and_then(|d| d.get("content"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let finish_reason = choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(|v| v.as_str());
        GrpcChatCompletionResponse {
            id: chunk
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("chatcmpl-stream")
                .to_string(),
            object: "chat.completion.chunk".to_string(),
            created: chunk
                .get("created")
                .and_then(|v| v.as_i64())
                .unwrap_or_else(|| chrono::Utc::now().timestamp()),
            choices: vec![ChatCompletionChoice {
                index: 0,
                chat_item: Some(ChatItem {
                    role: ChatRole::Assistant as i32,
                    content,
                }),
                finish_reason: if finish_reason.is_some() {
                    ChatCompletionFinishReason::Stop as i32
                } else {
                    ChatCompletionFinishReason::None as i32
                },
            }],
            usage: None,
        }
    }
}

#[async_trait]
impl Backend for OpenAiCompatBackend {
    async fn complete(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<GrpcChatCompletionResponse, ApiError> {
        let body = self.build_body(&request, false);
        let resp = self
            .post(&body)
            .timeout(std::time::Duration::from_secs(300))
            .send()
            .await
            .map_err(|e| ApiError::Backend(tonic::Status::unavailable(e.to_string())))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| ApiError::Backend(tonic::Status::internal(e.to_string())))?;
        if !status.is_success() {
            return Err(ApiError::Backend(tonic::Status::unavailable(format!(
                "upstream HTTP {}: {}",
                status.as_u16(),
                &text[..text.len().min(500)]
            ))));
        }
        let val: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("invalid upstream JSON: {e}")))?;
        Ok(Self::map_response(&val))
    }

    async fn complete_stream(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<BoxStream<'static, Result<GrpcChatCompletionResponse, ApiError>>, ApiError> {
        let body = self.build_body(&request, true);
        let resp = self
            .post(&body)
            .send()
            .await
            .map_err(|e| ApiError::Backend(tonic::Status::unavailable(e.to_string())))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(ApiError::Backend(tonic::Status::unavailable(format!(
                "upstream HTTP {}: {}",
                status.as_u16(),
                &text[..text.len().min(500)]
            ))));
        }
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(async move {
            use futures::StreamExt;
            let mut bytes_stream = resp.bytes_stream();
            let mut buf: Vec<u8> = Vec::new();
            while let Some(item) = bytes_stream.next().await {
                match item {
                    Ok(bytes) => {
                        buf.extend_from_slice(&bytes);
                        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                            let line: Vec<u8> = buf.drain(..=pos).collect();
                            let Ok(line_str) = std::str::from_utf8(&line) else { continue };
                            let trimmed = line_str.trim();
                            let Some(data) = trimmed.strip_prefix("data:") else { continue };
                            let data = data.trim();
                            if data.is_empty() {
                                continue;
                            }
                            if data == "[DONE]" {
                                return;
                            }
                            if let Ok(val) = serde_json::from_str::<serde_json::Value>(data) {
                                if tx.send(Ok(OpenAiCompatBackend::map_chunk(&val))).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    Err(err) => {
                        let _ = tx
                            .send(Err(ApiError::Backend(tonic::Status::unavailable(err.to_string()))))
                            .await;
                        return;
                    }
                }
            }
        });
        let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
        Ok(stream.boxed())
    }
}
