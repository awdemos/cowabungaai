//! Backend client seam for gRPC and OpenAI-compatible HTTP model backends.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use cowabunga_sdk::generated::chat::{
    ChatCompletionChoice, ChatCompletionFinishReason,
    ChatCompletionRequest as GrpcChatCompletionRequest,
    ChatCompletionResponse as GrpcChatCompletionResponse, ChatItem, ChatRole, Usage,
    chat_completion_service_client::ChatCompletionServiceClient,
    chat_completion_stream_service_client::ChatCompletionStreamServiceClient,
};
use futures::stream::{BoxStream, StreamExt};
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, mpsc};
use tonic::transport::Channel;

use crate::auth::AuthUser;
use crate::error::{ApiError, upstream_http_error};
use crate::types::ChatCompletionRequest;

pub const STREAM_HEADER_TIMEOUT: Duration = Duration::from_secs(60);
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
pub const MAX_SSE_BUFFER_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ERROR_BODY_BYTES: usize = 4096;
pub const MAX_SUCCESS_BODY_BYTES: usize = 64 * 1024 * 1024;

const UNARY_TIMEOUT: Duration = Duration::from_secs(300);
const ERROR_BODY_READ_TIMEOUT: Duration = Duration::from_secs(15);
const HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(2);
const HEALTH_CACHE_TTL: Duration = Duration::from_millis(1000);

/// OpenAI-native stream items:
/// - `Ok(Some(value))`: one OpenAI chunk JSON value (including `choices: []` usage chunks).
/// - `Ok(None)`: explicit clean completion marker; emit `data: [DONE]` once and stop.
/// - `Err(err)`: stream failure; emit an SSE error frame and never emit `[DONE]`.
pub type OpenAiChunkStream = BoxStream<'static, Result<Option<Value>, ApiError>>;

/// Abstraction over model backends used to generate completions.
#[async_trait]
pub trait Backend: Send + Sync {
    /// Generate a single (non-streaming) chat completion via protobuf mapping.
    async fn complete(
        &self,
        auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<GrpcChatCompletionResponse, ApiError>;

    /// Generate a streaming chat completion via protobuf mapping.
    async fn complete_stream(
        &self,
        auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<BoxStream<'static, Result<GrpcChatCompletionResponse, ApiError>>, ApiError>;

    /// OpenAI-native non-streaming completion. Default forwards via `complete`.
    async fn complete_openai(
        &self,
        auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<Value, ApiError> {
        let model = request.model.clone();
        let grpc = self.complete(auth, request).await?;
        Ok(openai_response_from_grpc(&grpc, &model))
    }

    /// OpenAI-native streaming completion. Default forwards via `complete_stream`.
    async fn complete_stream_openai(
        &self,
        auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<OpenAiChunkStream, ApiError> {
        let model = request.model.clone();
        let grpc_stream = self.complete_stream(auth, request).await?;
        let mapped = grpc_stream.scan((model, false), |(model, sent_role), item| {
            let out = match item {
                Ok(grpc) => Ok(Some(openai_chunk_from_grpc(&grpc, model, sent_role))),
                Err(err) => Err(err),
            };
            futures::future::ready(Some(out))
        });
        Ok(mapped
            .chain(futures::stream::once(async { Ok(None) }))
            .boxed())
    }

    /// Whether this backend is reachable and healthy. Default returns true and
    /// applies only to in-process `StubBackend`; network backends override it.
    async fn health_check(&self) -> bool {
        true
    }
}

/// A backend client that connects to gRPC model backend endpoints.
#[derive(Clone, Default)]
pub struct GrpcBackend {
    channels: HashMap<String, Channel>,
    endpoints: HashMap<String, String>,
}

impl GrpcBackend {
    /// Create a backend with no configured endpoints.
    pub fn new() -> Self {
        Self {
            channels: HashMap::new(),
            endpoints: HashMap::new(),
        }
    }

    /// Register a backend endpoint for a model.
    pub async fn register(
        &mut self,
        model: impl Into<String>,
        dst: impl Into<tonic::transport::Endpoint>,
    ) -> Result<(), tonic::transport::Error> {
        let endpoint: tonic::transport::Endpoint = dst.into();
        let channel = endpoint.connect().await?;
        let key = model.into();
        self.endpoints
            .insert(key.clone(), endpoint.uri().to_string());
        self.channels.insert(key, channel);
        Ok(())
    }

    /// Register an endpoint lazily without connecting immediately.
    pub fn register_lazy(
        &mut self,
        model: impl Into<String>,
        dst: impl Into<tonic::transport::Endpoint>,
    ) {
        let endpoint: tonic::transport::Endpoint = dst.into();
        let key = model.into();
        self.endpoints
            .insert(key.clone(), endpoint.uri().to_string());
        self.channels.insert(key, endpoint.connect_lazy());
    }

    /// Whether a backend endpoint is registered for `model`.
    pub fn has_model(&self, model: &str) -> bool {
        self.channels.contains_key(model)
    }
}

fn role_to_proto(role: &str) -> ChatRole {
    match role {
        "system" => ChatRole::System,
        "developer" => ChatRole::System,
        "user" => ChatRole::User,
        "function" => ChatRole::Function,
        _ => ChatRole::Assistant,
    }
}

fn role_from_proto(role: i32) -> String {
    match ChatRole::try_from(role) {
        Ok(ChatRole::System) => "system".to_string(),
        Ok(ChatRole::User) => "user".to_string(),
        Ok(ChatRole::Assistant) => "assistant".to_string(),
        Ok(ChatRole::Function) => "function".to_string(),
        _ => "assistant".to_string(),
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
    let stop = request
        .stop
        .as_ref()
        .map(|s| s.to_vec())
        .unwrap_or_default();
    let max_new_tokens = request
        .max_completion_tokens
        .or(request.max_tokens)
        .unwrap_or(4096)
        .clamp(1, i64::from(i32::MAX)) as i32;
    GrpcChatCompletionRequest {
        chat_items,
        max_new_tokens,
        temperature: request.temperature,
        top_k: None,
        top_p: request.top_p,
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
        request.validate()?;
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
        request.validate()?;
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

    /// Actively probe transport/HTTP2 reachability of ALL registered endpoints
    /// with bounded per-endpoint timeout. No health service or inference call needed.
    async fn health_check(&self) -> bool {
        if self.channels.is_empty() {
            return false;
        }
        if self.endpoints.is_empty() {
            let probes = self.channels.values().cloned().map(|channel| async move {
                let mut client = tonic::client::Grpc::new(channel);
                matches!(
                    tokio::time::timeout(Duration::from_secs(2), client.ready()).await,
                    Ok(Ok(()))
                )
            });
            return futures::future::join_all(probes)
                .await
                .into_iter()
                .all(|ok| ok);
        }

        let uris: Vec<String> = self.endpoints.values().cloned().collect();
        let probes = uris.into_iter().map(|uri| async move {
            let check = async {
                let endpoint = tonic::transport::Endpoint::from_shared(uri)
                    .ok()?
                    .connect_timeout(Duration::from_millis(1500));
                endpoint.connect().await.ok()
            };
            matches!(
                tokio::time::timeout(Duration::from_secs(2), check).await,
                Ok(Some(_))
            )
        });
        futures::future::join_all(probes)
            .await
            .into_iter()
            .all(|ok| ok)
    }
}

/// A deterministic in-process stub backend.
#[derive(Debug, Default, Clone)]
pub struct StubBackend;

fn stub_usage(prompt_text: &str, content: &str) -> Usage {
    let prompt_tokens = i32::try_from(prompt_text.split_whitespace().count()).unwrap_or(i32::MAX);
    let completion_tokens = i32::try_from(content.split_whitespace().count()).unwrap_or(i32::MAX);
    Usage {
        prompt_tokens,
        completion_tokens,
        total_tokens: prompt_tokens.saturating_add(completion_tokens),
    }
}

#[async_trait]
impl Backend for StubBackend {
    async fn complete(
        &self,
        auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<GrpcChatCompletionResponse, ApiError> {
        request.validate()?;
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
        let usage = stub_usage(&prompt_text, &content);
        Ok(GrpcChatCompletionResponse {
            id: format!("chatcmpl-stub-{}", uuid::Uuid::new_v4()),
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
            usage: Some(usage),
        })
    }

    async fn complete_stream(
        &self,
        auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<BoxStream<'static, Result<GrpcChatCompletionResponse, ApiError>>, ApiError> {
        request.validate()?;
        let content = format!(
            "Hello {}, this is a stub stream for model {}.",
            auth.user_id, request.model
        );
        let prompt_text: String = request
            .messages
            .iter()
            .map(|m| m.content_as_string())
            .collect::<Vec<_>>()
            .join("\n");
        let usage = stub_usage(&prompt_text, &content);
        let include_usage = request
            .stream_options
            .as_ref()
            .map(|o| o.include_usage)
            .unwrap_or(false);
        let id = format!("chatcmpl-stub-{}", uuid::Uuid::new_v4());
        let created = chrono::Utc::now().timestamp();

        let mut pieces: Vec<String> = content.split(' ').map(|w| format!("{w} ")).collect();
        if let Some(last) = pieces.last_mut() {
            last.pop();
        }
        let last_idx = pieces.len().saturating_sub(1);

        let mut items: Vec<GrpcChatCompletionResponse> = pieces
            .into_iter()
            .enumerate()
            .map(|(idx, piece)| GrpcChatCompletionResponse {
                id: id.clone(),
                object: "chat.completion.chunk".to_string(),
                created,
                choices: vec![ChatCompletionChoice {
                    index: 0,
                    chat_item: Some(ChatItem {
                        role: ChatRole::Assistant as i32,
                        content: piece,
                    }),
                    finish_reason: if idx == last_idx {
                        ChatCompletionFinishReason::Stop as i32
                    } else {
                        ChatCompletionFinishReason::None as i32
                    },
                }],
                usage: None,
            })
            .collect();

        if include_usage {
            items.push(GrpcChatCompletionResponse {
                id: id.clone(),
                object: "chat.completion.chunk".to_string(),
                created,
                choices: Vec::new(),
                usage: Some(usage),
            });
        }

        Ok(tokio_stream::iter(items.into_iter().map(Ok)).boxed())
    }
}

fn proto_finish_reason(reason: Option<&str>) -> i32 {
    match reason {
        Some("length") => ChatCompletionFinishReason::Length as i32,
        Some("stop") => ChatCompletionFinishReason::Stop as i32,
        Some("") | None => ChatCompletionFinishReason::None as i32,
        Some(_) => ChatCompletionFinishReason::Stop as i32,
    }
}

fn grpc_finish_reason_value(reason: i32) -> Value {
    match ChatCompletionFinishReason::try_from(reason) {
        Ok(ChatCompletionFinishReason::Stop) => Value::String("stop".to_string()),
        Ok(ChatCompletionFinishReason::Length) => Value::String("length".to_string()),
        _ => Value::Null,
    }
}

fn openai_usage_from_grpc(usage: &Usage) -> Value {
    json!({
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "total_tokens": usage.total_tokens,
    })
}

fn openai_response_from_grpc(grpc: &GrpcChatCompletionResponse, model: &str) -> Value {
    let choices: Vec<Value> = grpc
        .choices
        .iter()
        .map(|c| {
            let (role, content) = match &c.chat_item {
                Some(item) => (role_from_proto(item.role), item.content.clone()),
                None => ("assistant".to_string(), String::new()),
            };
            json!({
                "index": c.index,
                "message": {
                    "role": role,
                    "content": content,
                },
                "finish_reason": grpc_finish_reason_value(c.finish_reason),
            })
        })
        .collect();
    let usage = grpc
        .usage
        .as_ref()
        .map(openai_usage_from_grpc)
        .unwrap_or_else(|| json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}));
    json!({
        "id": grpc.id,
        "object": "chat.completion",
        "created": grpc.created,
        "model": model,
        "choices": choices,
        "usage": usage,
    })
}

fn openai_chunk_from_grpc(
    grpc: &GrpcChatCompletionResponse,
    model: &str,
    sent_role: &mut bool,
) -> Value {
    let choices: Vec<Value> = grpc
        .choices
        .iter()
        .map(|c| {
            let mut delta = Map::new();
            if let Some(item) = &c.chat_item {
                if !*sent_role {
                    delta.insert("role".to_string(), json!(role_from_proto(item.role)));
                    *sent_role = true;
                }
                delta.insert("content".to_string(), json!(item.content));
            }
            json!({
                "index": c.index,
                "delta": Value::Object(delta),
                "finish_reason": grpc_finish_reason_value(c.finish_reason),
            })
        })
        .collect();
    let mut chunk = json!({
        "id": grpc.id,
        "object": "chat.completion.chunk",
        "created": grpc.created,
        "model": model,
        "choices": choices,
    });
    if let Some(usage) = &grpc.usage {
        chunk["usage"] = openai_usage_from_grpc(usage);
    }
    chunk
}

fn saturating_i32(v: i64) -> i32 {
    i32::try_from(v.clamp(0, i64::from(i32::MAX))).unwrap_or(i32::MAX)
}

fn raw_token_count(usage_v: Option<&Value>, key: &str) -> i64 {
    usage_v
        .and_then(|u| u.get(key))
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        .max(0)
}

fn map_usage_value(usage_v: Option<&Value>) -> Option<Usage> {
    usage_v.filter(|u| u.is_object()).map(|u| {
        let raw_pt = raw_token_count(Some(u), "prompt_tokens");
        let raw_ct = raw_token_count(Some(u), "completion_tokens");
        let raw_tt = u
            .get("total_tokens")
            .and_then(|v| v.as_i64())
            .map(|n| n.max(0))
            .unwrap_or_else(|| raw_pt.saturating_add(raw_ct));
        Usage {
            prompt_tokens: saturating_i32(raw_pt),
            completion_tokens: saturating_i32(raw_ct),
            total_tokens: saturating_i32(raw_tt),
        }
    })
}

/// An OpenAI-compatible HTTP backend (llama.cpp, vLLM, etc.).
pub struct OpenAiCompatBackend {
    client: reqwest::Client,
    base_url: String,
    upstream_model: String,
    api_key: Option<String>,
    model_map: HashMap<String, String>,
    stream_header_timeout: Duration,
    stream_idle_timeout: Duration,
    health_cache: Mutex<Option<(Instant, bool)>>,
}

impl OpenAiCompatBackend {
    pub fn new(base_url: String, upstream_model: String, api_key: Option<String>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .expect("failed to build HTTP client");
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            upstream_model,
            api_key,
            model_map: HashMap::new(),
            stream_header_timeout: STREAM_HEADER_TIMEOUT,
            stream_idle_timeout: STREAM_IDLE_TIMEOUT,
            health_cache: Mutex::new(None),
        }
    }

    /// Map a public/client model name to a specific upstream model id.
    pub fn with_model_mapping(
        mut self,
        client_model: impl Into<String>,
        upstream_model: impl Into<String>,
    ) -> Self {
        self.model_map
            .insert(client_model.into(), upstream_model.into());
        self
    }

    /// Override streaming header-acquisition and per-read idle timeouts.
    pub fn with_stream_timeouts(
        mut self,
        header_timeout: Duration,
        idle_timeout: Duration,
    ) -> Self {
        self.stream_header_timeout = header_timeout;
        self.stream_idle_timeout = idle_timeout;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn upstream_model_for(&self, client_model: &str) -> String {
        self.model_map
            .get(client_model)
            .cloned()
            .unwrap_or_else(|| self.upstream_model.clone())
    }

    pub fn build_body(&self, request: &ChatCompletionRequest, stream: bool) -> Value {
        let mut body = Map::new();
        body.insert(
            "model".to_string(),
            json!(self.upstream_model_for(&request.model)),
        );
        body.insert(
            "messages".to_string(),
            serde_json::to_value(&request.messages).unwrap_or_else(|_| json!([])),
        );
        body.insert("stream".to_string(), Value::Bool(stream));

        if let Some(max_tokens) = request.max_completion_tokens.or(request.max_tokens) {
            body.insert("max_tokens".to_string(), json!(max_tokens));
        }
        if let Some(temperature) = request.temperature {
            body.insert("temperature".to_string(), json!(temperature));
        }
        if let Some(top_p) = request.top_p {
            body.insert("top_p".to_string(), json!(top_p));
        }
        if let Some(stop) = &request.stop {
            if let Ok(v) = serde_json::to_value(stop) {
                body.insert("stop".to_string(), v);
            }
        }
        if let Some(opts) = &request.stream_options {
            if let Ok(v) = serde_json::to_value(opts) {
                body.insert("stream_options".to_string(), v);
            }
        }
        for key in [
            "tool_choice",
            "response_format",
            "seed",
            "top_k",
            "frequency_penalty",
            "presence_penalty",
            "logprobs",
            "top_logprobs",
            "user",
            "parallel_tool_calls",
        ] {
            if let Some(v) = request.extra.get(key) {
                if !v.is_null() {
                    body.insert(key.to_string(), v.clone());
                }
            }
        }

        // Merge canonical tools with legacy `functions` mapped to tool objects.
        // Existing `tools` entries win on `function.name` conflicts.
        let mut merged_tools: Vec<Value> = request
            .extra
            .get("tools")
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default();
        let mut tool_names: std::collections::HashSet<String> = merged_tools
            .iter()
            .filter_map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .map(str::to_string)
            })
            .collect();
        if let Some(functions) = &request.functions {
            for f in functions {
                if let Some(name) = f.get("name").and_then(|n| n.as_str()) {
                    if tool_names.insert(name.to_string()) {
                        merged_tools.push(json!({
                            "type": "function",
                            "function": f.clone(),
                        }));
                    }
                }
            }
        }
        if !merged_tools.is_empty() {
            body.insert("tools".to_string(), Value::Array(merged_tools));
        }

        // Legacy `function_call` maps to `tool_choice` unless `tool_choice` was given.
        if body.get("tool_choice").is_none() {
            if let Some(function_call) = request.extra.get("function_call") {
                match function_call {
                    Value::String(s) if s == "auto" || s == "none" => {
                        body.insert("tool_choice".to_string(), json!(s));
                    }
                    Value::Object(_) => {
                        if let Some(name) = function_call.get("name").and_then(|n| n.as_str()) {
                            body.insert(
                                "tool_choice".to_string(),
                                json!({"type": "function", "function": {"name": name}}),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }

        if let Some(effort) = request
            .extra
            .get("reasoning_effort")
            .and_then(|v| v.as_str())
        {
            body.insert("reasoning_effort".to_string(), json!(effort));
        }

        Value::Object(body)
    }

    fn post(&self, body: &Value) -> reqwest::RequestBuilder {
        let mut rb = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .json(body);
        if let Some(key) = &self.api_key {
            if !key.is_empty() {
                rb = rb.bearer_auth(key);
            }
        }
        if let Ok(tp) = crate::otel::CURRENT_TRACEPARENT.try_with(|s| s.clone()) {
            if !tp.is_empty() {
                rb = rb.header("traceparent", tp);
            }
        }
        rb
    }

    fn get(&self, url: &str) -> reqwest::RequestBuilder {
        let mut rb = self.client.get(url);
        if let Some(key) = &self.api_key {
            if !key.is_empty() {
                rb = rb.bearer_auth(key);
            }
        }
        rb
    }

    /// Probe upstream model server reachability with a short timeout and tiny cache.
    pub async fn health_check(&self) -> bool {
        {
            let cache = self.health_cache.lock().await;
            if let Some((checked_at, ok)) = cache.as_ref() {
                if checked_at.elapsed() < HEALTH_CACHE_TTL {
                    return *ok;
                }
            }
        }

        let models_url = format!("{}/models", self.base_url);
        let mut ok = probe_url(&self.get(&models_url)).await;
        if !ok {
            if let Some(prefix) = self.base_url.strip_suffix("/v1") {
                let health_url = format!("{prefix}/health");
                ok = probe_url(&self.get(&health_url)).await;
            }
        }

        let mut cache = self.health_cache.lock().await;
        *cache = Some((Instant::now(), ok));
        ok
    }

    fn map_response(resp: &Value) -> GrpcChatCompletionResponse {
        let choice = resp.get("choices").and_then(|c| c.get(0));
        let msg = choice.and_then(|c| c.get("message"));
        let content = msg
            .and_then(|m| m.get("content"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let finish_reason = choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(|v| v.as_str());
        let usage = map_usage_value(resp.get("usage"));
        let choices = if resp
            .get("choices")
            .and_then(|c| c.as_array())
            .is_some_and(|a| a.is_empty())
        {
            Vec::new()
        } else {
            vec![ChatCompletionChoice {
                index: choice
                    .and_then(|c| c.get("index"))
                    .and_then(|v| v.as_i64())
                    .and_then(|v| i32::try_from(v).ok())
                    .unwrap_or(0),
                chat_item: Some(ChatItem {
                    role: ChatRole::Assistant as i32,
                    content,
                }),
                finish_reason: proto_finish_reason(finish_reason),
            }]
        };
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
            choices,
            usage: Some(usage.unwrap_or(Usage {
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
            })),
        }
    }

    fn map_chunk(chunk: &Value) -> GrpcChatCompletionResponse {
        let choices_arr = chunk.get("choices").and_then(|c| c.as_array());
        let choice = choices_arr.and_then(|c| c.first());
        let delta = choice.and_then(|c| c.get("delta"));
        let content = delta
            .and_then(|d| d.get("content"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let finish_reason = choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(|v| v.as_str());
        let choices = if choices_arr.is_some_and(|a| a.is_empty()) {
            Vec::new()
        } else {
            vec![ChatCompletionChoice {
                index: choice
                    .and_then(|c| c.get("index"))
                    .and_then(|v| v.as_i64())
                    .and_then(|v| i32::try_from(v).ok())
                    .unwrap_or(0),
                chat_item: Some(ChatItem {
                    role: ChatRole::Assistant as i32,
                    content,
                }),
                finish_reason: proto_finish_reason(finish_reason),
            }]
        };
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
            choices,
            usage: map_usage_value(chunk.get("usage")),
        }
    }

    async fn execute_openai_unary(
        &self,
        request: ChatCompletionRequest,
    ) -> Result<Value, ApiError> {
        request.validate()?;
        let body = self.build_body(&request, false);
        let resp = self
            .post(&body)
            .timeout(UNARY_TIMEOUT)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "upstream unary request failed");
                if e.is_timeout() {
                    ApiError::UpstreamTimeout("Upstream request timed out".to_string())
                } else {
                    ApiError::upstream_transport()
                }
            })?;
        let status = resp.status();
        if !status.is_success() {
            let text = read_bounded_body(resp, MAX_ERROR_BODY_BYTES, ERROR_BODY_READ_TIMEOUT).await;
            return Err(upstream_http_error(status, &text));
        }
        let text = read_bounded_body(resp, MAX_SUCCESS_BODY_BYTES, UNARY_TIMEOUT).await;
        let mut val: Value = serde_json::from_str(&text).map_err(|e| {
            tracing::warn!(error = %e, "upstream unary response was not valid JSON");
            invalid_upstream_response_error()
        })?;
        if !is_valid_chat_completion(&val) {
            tracing::warn!("upstream unary JSON did not match ChatCompletion schema");
            return Err(invalid_upstream_response_error());
        }
        if let Some(obj) = val.as_object_mut() {
            obj.insert("model".to_string(), Value::String(request.model.clone()));
        }
        Ok(val)
    }

    async fn execute_openai_stream(
        &self,
        request: ChatCompletionRequest,
    ) -> Result<OpenAiChunkStream, ApiError> {
        request.validate()?;
        let body = self.build_body(&request, true);
        let send_fut = self.post(&body).send();
        let resp = match tokio::time::timeout(self.stream_header_timeout, send_fut).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "upstream stream header request failed");
                return Err(ApiError::upstream_transport());
            }
            Err(_) => {
                return Err(ApiError::UpstreamTimeout(
                    "Upstream timed out waiting for response headers".to_string(),
                ));
            }
        };
        let status = resp.status();
        if !status.is_success() {
            let text = read_bounded_body(resp, MAX_ERROR_BODY_BYTES, ERROR_BODY_READ_TIMEOUT).await;
            return Err(upstream_http_error(status, &text));
        }

        let client_model = request.model.clone();
        let idle_timeout = self.stream_idle_timeout;
        let (tx, rx) = mpsc::channel::<Result<Option<Value>, ApiError>>(32);

        tokio::spawn(async move {
            let mut bytes_stream = resp.bytes_stream();
            let mut decoder = SseDecoder::new();
            let mut saw_terminal_finish = false;

            enum NextEvent<T> {
                Closed,
                IdleTimeout,
                Eof,
                Chunk(Result<T, reqwest::Error>),
            }

            loop {
                let event = tokio::select! {
                    biased;
                    _ = tx.closed() => NextEvent::Closed,
                    timed = tokio::time::timeout(idle_timeout, bytes_stream.next()) => {
                        match timed {
                            Ok(Some(Ok(b))) => NextEvent::Chunk(Ok(b)),
                            Ok(Some(Err(e))) => NextEvent::Chunk(Err(e)),
                            Ok(None) => NextEvent::Eof,
                            Err(_) => NextEvent::IdleTimeout,
                        }
                    }
                };

                match event {
                    NextEvent::Closed => {
                        return;
                    }
                    NextEvent::IdleTimeout => {
                        send_item(
                            &tx,
                            Err(ApiError::stream_interrupted("Upstream stream idle timeout")),
                        )
                        .await;
                        return;
                    }
                    NextEvent::Eof => {
                        match decoder.finish_eof() {
                            Ok(events) => {
                                if !emit_decoded_events(
                                    &tx,
                                    events,
                                    &client_model,
                                    &mut saw_terminal_finish,
                                )
                                .await
                                {
                                    return;
                                }
                            }
                            Err(msg) => {
                                send_item(&tx, Err(ApiError::stream_interrupted(msg))).await;
                                return;
                            }
                        }
                        if saw_terminal_finish {
                            send_item(&tx, Ok(None)).await;
                        } else {
                            send_item(
                                &tx,
                                Err(ApiError::stream_interrupted(
                                    "Upstream stream closed before completion",
                                )),
                            )
                            .await;
                        }
                        return;
                    }
                    NextEvent::Chunk(Err(err)) => {
                        tracing::warn!(error = %err, "upstream stream body error");
                        send_item(
                            &tx,
                            Err(ApiError::stream_interrupted(
                                "Upstream stream transport error",
                            )),
                        )
                        .await;
                        return;
                    }
                    NextEvent::Chunk(Ok(bytes)) => match decoder.push(&bytes) {
                        Ok(events) => {
                            if !emit_decoded_events(
                                &tx,
                                events,
                                &client_model,
                                &mut saw_terminal_finish,
                            )
                            .await
                            {
                                return;
                            }
                        }
                        Err(msg) => {
                            tracing::warn!(reason = %msg, "upstream SSE decode error");
                            send_item(&tx, Err(ApiError::stream_interrupted(msg))).await;
                            return;
                        }
                    },
                }
            }
        });

        Ok(tokio_stream::wrappers::ReceiverStream::new(rx).boxed())
    }
}

fn invalid_upstream_response_error() -> ApiError {
    ApiError::Upstream {
        status: axum::http::StatusCode::BAD_GATEWAY,
        message: "Upstream model backend returned an invalid response".to_string(),
        code: Some(json!("invalid_upstream_response")),
        error_type: "server_error",
    }
}

fn is_valid_chat_completion(val: &Value) -> bool {
    if !val.is_object() {
        return false;
    }
    let Some(choices) = val.get("choices").and_then(|c| c.as_array()) else {
        return false;
    };
    if choices.is_empty() {
        return false;
    }
    choices.iter().all(|choice| {
        choice.is_object()
            && choice.get("message").is_some_and(|m| m.is_object())
            && choice
                .get("finish_reason")
                .is_some_and(|r| r.is_null() || r.is_string())
            && choice
                .get("index")
                .map(|i| i.is_i64() || i.is_u64())
                .unwrap_or(true)
    })
}

async fn probe_url(rb: &reqwest::RequestBuilder) -> bool {
    let fut = async {
        match rb.try_clone() {
            Some(b) => b.timeout(HEALTH_CHECK_TIMEOUT).send().await.ok(),
            None => None,
        }
    };
    match tokio::time::timeout(HEALTH_CHECK_TIMEOUT + Duration::from_millis(500), fut).await {
        Ok(Some(resp)) => resp.status().is_success(),
        _ => false,
    }
}

async fn read_bounded_body(
    resp: reqwest::Response,
    max_bytes: usize,
    read_timeout: Duration,
) -> String {
    let fut = async move {
        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        while buf.len() < max_bytes {
            match stream.next().await {
                Some(Ok(bytes)) => {
                    let remaining = max_bytes - buf.len();
                    let take = remaining.min(bytes.len());
                    buf.extend_from_slice(&bytes[..take]);
                    if bytes.len() > remaining {
                        break;
                    }
                }
                _ => break,
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    };
    tokio::time::timeout(read_timeout, fut)
        .await
        .unwrap_or_default()
}

async fn send_item(
    tx: &mpsc::Sender<Result<Option<Value>, ApiError>>,
    item: Result<Option<Value>, ApiError>,
) -> bool {
    tokio::select! {
        biased;
        _ = tx.closed() => false,
        res = tx.send(item) => res.is_ok(),
    }
}

fn extract_error_message_from_value(val: &Value) -> String {
    val.get("error")
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str())
        .or_else(|| val.get("error").and_then(|e| e.as_str()))
        .map(|s| s.chars().take(300).collect())
        .unwrap_or_else(|| "Upstream stream returned an error".to_string())
}

async fn emit_decoded_events(
    tx: &mpsc::Sender<Result<Option<Value>, ApiError>>,
    events: Vec<DecodedEvent>,
    client_model: &str,
    saw_terminal_finish: &mut bool,
) -> bool {
    for event in events {
        match event {
            DecodedEvent::Done => {
                send_item(tx, Ok(None)).await;
                return false;
            }
            DecodedEvent::Data(mut val) => {
                if val.get("error").is_some_and(|e| !e.is_null()) {
                    let msg = extract_error_message_from_value(&val);
                    send_item(tx, Err(ApiError::stream_interrupted(msg))).await;
                    return false;
                }
                if !val.is_object() {
                    send_item(
                        tx,
                        Err(ApiError::stream_interrupted(
                            "Upstream SSE data payload was not a JSON object",
                        )),
                    )
                    .await;
                    return false;
                }

                // Validate stream shape before mutating or forwarding anything.
                let Some(choices_arr) = val.get("choices").and_then(|c| c.as_array()) else {
                    send_item(
                        tx,
                        Err(ApiError::stream_interrupted(
                            "Upstream SSE chunk is missing a choices array",
                        )),
                    )
                    .await;
                    return false;
                };
                if choices_arr.is_empty() && !val.get("usage").is_some_and(|u| u.is_object()) {
                    send_item(
                        tx,
                        Err(ApiError::stream_interrupted(
                            "Upstream SSE chunk has empty choices without a usage object",
                        )),
                    )
                    .await;
                    return false;
                }
                if !choices_arr.iter().all(|c| c.is_object()) {
                    send_item(
                        tx,
                        Err(ApiError::stream_interrupted(
                            "Upstream SSE chunk contains a non-object choice",
                        )),
                    )
                    .await;
                    return false;
                }

                let terminal_here = choices_arr
                    .iter()
                    .any(|choice| choice.get("finish_reason").is_some_and(|r| !r.is_null()));
                *saw_terminal_finish |= terminal_here;

                if let Some(obj) = val.as_object_mut() {
                    obj.insert("model".to_string(), Value::String(client_model.to_string()));
                    obj.entry("object".to_string())
                        .or_insert_with(|| Value::String("chat.completion.chunk".to_string()));
                    obj.entry("created".to_string())
                        .or_insert_with(|| json!(chrono::Utc::now().timestamp()));
                    obj.entry("id".to_string())
                        .or_insert_with(|| Value::String("chatcmpl-stream".to_string()));
                }

                if !send_item(tx, Ok(Some(val))).await {
                    return false;
                }
            }
        }
    }
    true
}

#[async_trait]
impl Backend for OpenAiCompatBackend {
    async fn complete(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<GrpcChatCompletionResponse, ApiError> {
        let val = self.execute_openai_unary(request).await?;
        Ok(Self::map_response(&val))
    }

    async fn complete_stream(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<BoxStream<'static, Result<GrpcChatCompletionResponse, ApiError>>, ApiError> {
        let native = self.execute_openai_stream(request).await?;
        let mapped =
            futures::stream::unfold((native, false), |(mut stream, finished)| async move {
                if finished {
                    return None;
                }
                match stream.next().await {
                    Some(Ok(Some(val))) => {
                        let item = OpenAiCompatBackend::map_chunk(&val);
                        Some((Ok(item), (stream, false)))
                    }
                    Some(Ok(None)) | None => None,
                    Some(Err(err)) => Some((Err(err), (stream, true))),
                }
            });
        Ok(mapped.boxed())
    }

    async fn complete_openai(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<Value, ApiError> {
        self.execute_openai_unary(request).await
    }

    async fn complete_stream_openai(
        &self,
        _auth: &AuthUser,
        request: ChatCompletionRequest,
    ) -> Result<OpenAiChunkStream, ApiError> {
        self.execute_openai_stream(request).await
    }

    async fn health_check(&self) -> bool {
        OpenAiCompatBackend::health_check(self).await
    }
}

#[derive(Debug, PartialEq)]
enum DecodedEvent {
    Data(Value),
    Done,
}

struct SseDecoder {
    buf: Vec<u8>,
    data_lines: Vec<String>,
    data_bytes: usize,
}

impl SseDecoder {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            data_lines: Vec::new(),
            data_bytes: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Result<Vec<DecodedEvent>, String> {
        self.buf.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut consumed = 0usize;
        while let Some(pos) = self.buf[consumed..].iter().position(|&b| b == b'\n') {
            let line_end = consumed + pos;
            let raw_line = &self.buf[consumed..line_end];
            let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            let line = std::str::from_utf8(raw_line)
                .map_err(|_| "non-UTF-8 SSE line from upstream".to_string())?;
            Self::feed_line(
                line,
                &mut self.data_lines,
                &mut self.data_bytes,
                &mut events,
            )?;
            consumed = line_end + 1;
            if events.iter().any(|e| *e == DecodedEvent::Done) {
                self.buf.drain(..consumed);
                return Ok(events);
            }
        }
        self.buf.drain(..consumed);
        if self.buf.len().saturating_add(self.data_bytes) > MAX_SSE_BUFFER_BYTES {
            return Err("SSE buffer limit exceeded".to_string());
        }
        Ok(events)
    }

    fn finish_eof(&mut self) -> Result<Vec<DecodedEvent>, String> {
        let mut events = Vec::new();
        if !self.buf.is_empty() {
            let raw_line: Vec<u8> = std::mem::take(&mut self.buf);
            let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(&raw_line);
            let line = std::str::from_utf8(raw_line)
                .map_err(|_| "non-UTF-8 SSE tail from upstream".to_string())?;
            Self::feed_line(
                line,
                &mut self.data_lines,
                &mut self.data_bytes,
                &mut events,
            )?;
        }
        if !self.data_lines.is_empty() {
            Self::dispatch(&mut self.data_lines, &mut self.data_bytes, &mut events)?;
        }
        Ok(events)
    }

    fn feed_line(
        line: &str,
        data_lines: &mut Vec<String>,
        data_bytes: &mut usize,
        events: &mut Vec<DecodedEvent>,
    ) -> Result<(), String> {
        if line.is_empty() {
            return Self::dispatch(data_lines, data_bytes, events);
        }
        if line.starts_with(':') {
            return Ok(());
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            *data_bytes = data_bytes.saturating_add(payload.len());
            data_lines.push(payload.to_string());
        }
        Ok(())
    }

    fn dispatch(
        data_lines: &mut Vec<String>,
        data_bytes: &mut usize,
        events: &mut Vec<DecodedEvent>,
    ) -> Result<(), String> {
        if data_lines.is_empty() {
            return Ok(());
        }
        let joined = data_lines.join("\n");
        data_lines.clear();
        *data_bytes = 0;
        let trimmed = joined.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if trimmed == "[DONE]" {
            events.push(DecodedEvent::Done);
            return Ok(());
        }
        let val: Value = serde_json::from_str(&joined)
            .map_err(|e| format!("malformed JSON in upstream SSE data: {e}"))?;
        events.push(DecodedEvent::Data(val));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::chat::StreamOptions;
    use serde_json::json;

    fn sample_request(extra_json: Value) -> ChatCompletionRequest {
        let mut base = json!({
            "model": "client-model",
            "messages": [{"role": "user", "content": "hi"}],
        });
        if let (Some(dst), Some(src)) = (base.as_object_mut(), extra_json.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        serde_json::from_value(base).expect("valid sample request")
    }

    #[test]
    fn usage_mapping_saturates_without_panic() {
        let a = OpenAiCompatBackend::map_response(&json!({
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "x"}, "finish_reason": "length"}],
            "usage": {"prompt_tokens": 3_000_000_000i64}
        }));
        let u = a.usage.expect("usage present");
        assert_eq!(u.prompt_tokens, i32::MAX);
        assert_eq!(u.total_tokens, i32::MAX);
        assert_eq!(u.completion_tokens, 0);
        assert_eq!(
            a.choices[0].finish_reason,
            ChatCompletionFinishReason::Length as i32
        );

        let b = OpenAiCompatBackend::map_response(&json!({
            "choices": [{"index": 0, "message": {"content": "x"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 2_000_000_000i64, "completion_tokens": 1_000_000_000i64}
        }));
        let u = b.usage.expect("usage present");
        assert_eq!(u.prompt_tokens, 2_000_000_000);
        assert_eq!(u.completion_tokens, 1_000_000_000);
        assert_eq!(u.total_tokens, i32::MAX);

        let c = OpenAiCompatBackend::map_response(&json!({
            "usage": {"prompt_tokens": -50, "completion_tokens": -10, "total_tokens": -60}
        }));
        let u = c.usage.expect("usage present");
        assert_eq!(u.prompt_tokens, 0);
        assert_eq!(u.completion_tokens, 0);
        assert_eq!(u.total_tokens, 0);

        let chunk = OpenAiCompatBackend::map_chunk(&json!({
            "choices": [],
            "usage": {"prompt_tokens": 5_000_000_000i64, "completion_tokens": 1, "total_tokens": 5_000_000_001i64}
        }));
        assert!(chunk.choices.is_empty());
        let cu = chunk.usage.expect("chunk usage");
        assert_eq!(cu.prompt_tokens, i32::MAX);
        assert_eq!(cu.total_tokens, i32::MAX);
    }

    #[test]
    fn build_body_forwards_options_and_omits_defaults() {
        let backend = OpenAiCompatBackend::new(
            "http://127.0.0.1:1/v1".to_string(),
            "upstream-model".to_string(),
            None,
        );
        let req = sample_request(json!({
            "max_completion_tokens": 5,
            "max_tokens": 100,
            "temperature": null,
            "top_p": null,
            "stop": ["a", "b"],
            "stream_options": {"include_usage": true},
            "tools": [{"type": "function", "function": {"name": "f"}}],
            "tool_choice": "auto",
            "response_format": {"type": "json_object"},
            "seed": 42,
            "top_k": 20,
            "frequency_penalty": 0.5,
            "presence_penalty": 0.25,
            "logprobs": true,
            "reasoning_effort": "off",
            "n": 1,
            "user": "end-user-42",
            "parallel_tool_calls": true,
            "messages": [
                {"role": "user", "content": "weather?"},
                {"role": "assistant", "content": "", "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "w", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "call_1", "content": "sunny"}
            ]
        }));
        req.validate().expect("valid");
        let body = backend.build_body(&req, true);
        assert_eq!(body["model"], "upstream-model");
        assert_eq!(body["max_tokens"], 5);
        assert!(body.get("temperature").is_none());
        assert!(body.get("top_p").is_none());
        assert_eq!(body["stop"], json!(["a", "b"]));
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["tools"][0]["function"]["name"], "f");
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["response_format"]["type"], "json_object");
        assert_eq!(body["seed"], 42);
        assert_eq!(body["top_k"], 20);
        assert_eq!(body["frequency_penalty"], 0.5);
        assert_eq!(body["presence_penalty"], 0.25);
        assert_eq!(body["logprobs"], true);
        assert_eq!(body["reasoning_effort"], "off");
        assert!(body.get("n").is_none());
        assert_eq!(body["user"], "end-user-42");
        assert_eq!(body["parallel_tool_calls"], true);
        assert_eq!(body["messages"][1]["tool_calls"][0]["id"], "call_1");
        assert_eq!(body["messages"][2]["tool_call_id"], "call_1");

        let omitted = sample_request(json!({}));
        let b2 = backend.build_body(&omitted, false);
        assert!(b2.get("max_tokens").is_none());
        assert!(b2.get("temperature").is_none());
        assert!(b2.get("top_p").is_none());
        assert!(
            b2.get("tools").is_none(),
            "tools omitted when no functions/tools given"
        );

        // Legacy functions map into canonical tools; existing tools win name conflicts.
        let legacy = sample_request(json!({
            "functions": [
                {"name": "get_weather", "description": "legacy weather", "parameters": {"type": "object"}},
                {"name": "get_time", "parameters": {"type": "object"}}
            ],
            "tools": [{"type": "function", "function": {"name": "get_weather", "description": "modern weather"}}],
            "function_call": {"name": "get_weather"}
        }));
        legacy.validate().expect("valid legacy functions request");
        for stream in [false, true] {
            let mapped = backend.build_body(&legacy, stream);
            let tools_arr = mapped["tools"].as_array().expect("tools array");
            assert_eq!(tools_arr.len(), 2);
            assert_eq!(tools_arr[0]["function"]["description"], "modern weather");
            assert_eq!(tools_arr[1]["type"], "function");
            assert_eq!(tools_arr[1]["function"]["name"], "get_time");
            assert_eq!(
                mapped["tool_choice"],
                json!({"type": "function", "function": {"name": "get_weather"}})
            );
            assert!(mapped.get("functions").is_none());
            assert!(mapped.get("function_call").is_none());
        }

        let fc_none = sample_request(json!({"function_call": "none"}));
        fc_none.validate().expect("valid function_call none");
        assert_eq!(backend.build_body(&fc_none, false)["tool_choice"], "none");
        let fc_auto = sample_request(json!({"function_call": "auto"}));
        assert_eq!(backend.build_body(&fc_auto, false)["tool_choice"], "auto");

        let mut opts_req = omitted.clone();
        opts_req.stream_options = Some(StreamOptions {
            include_usage: true,
            extra: Default::default(),
        });
        assert_eq!(
            backend.build_body(&opts_req, true)["stream_options"]["include_usage"],
            true
        );
    }

    #[test]
    fn build_body_preserves_tool_calls_tool_call_id_and_image_url_parts() {
        let backend = OpenAiCompatBackend::new(
            "http://127.0.0.1:1/v1".to_string(),
            "upstream-model".to_string(),
            None,
        );
        let req = sample_request(json!({
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "what is in this image?"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo=", "detail": "high"}}
                ]},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_abc", "type": "function", "function": {"name": "inspect", "arguments": "{\"zoom\":2}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_abc", "content": "pixels"}
            ]
        }));
        req.validate().expect("multimodal tool request is valid");
        let body = backend.build_body(&req, false);
        assert_eq!(body["messages"][0]["content"][0]["type"], "text");
        assert_eq!(
            body["messages"][0]["content"][0]["text"],
            "what is in this image?"
        );
        assert_eq!(
            body["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgo="
        );
        assert_eq!(
            body["messages"][0]["content"][1]["image_url"]["detail"],
            "high"
        );
        assert_eq!(body["messages"][1]["tool_calls"][0]["id"], "call_abc");
        assert_eq!(
            body["messages"][1]["tool_calls"][0]["function"]["name"],
            "inspect"
        );
        assert_eq!(
            body["messages"][1]["tool_calls"][0]["function"]["arguments"],
            "{\"zoom\":2}"
        );
        assert_eq!(body["messages"][2]["tool_call_id"], "call_abc");
        assert_eq!(body["messages"][2]["content"], "pixels");
    }

    #[test]
    fn sse_decoder_handles_utf8_split_multiline_and_tail() {
        let mut dec = SseDecoder::new();
        let line1 = "{\"id\":\"c1\",";
        let line2 = "\"choices\":[{\"index\":0,\"delta\":{\"content\":\"é🚀\"}}]}";
        let wire = format!("data: {line1}\ndata: {line2}\n\ndata: [DONE]\n\n");
        let bytes = wire.as_bytes();
        let mut events = Vec::new();
        for b in bytes.chunks(3) {
            events.extend(dec.push(b).expect("decode ok"));
        }
        assert_eq!(events.len(), 2);
        assert_eq!(events[1], DecodedEvent::Done);
        match &events[0] {
            DecodedEvent::Data(v) => {
                assert_eq!(v["choices"][0]["delta"]["content"], "é🚀");
            }
            _ => panic!("expected data event"),
        }

        let mut tail_dec = SseDecoder::new();
        assert!(tail_dec.push(b"data: {\"a\":1}").unwrap().is_empty());
        let tail = tail_dec.finish_eof().expect("tail ok");
        assert_eq!(tail, vec![DecodedEvent::Data(json!({"a": 1}))]);

        let mut bad = SseDecoder::new();
        assert!(bad.push(b"data: {broken\n\n").is_err());

        let mut cap_dec = SseDecoder::new();
        let huge = vec![b'a'; MAX_SSE_BUFFER_BYTES + 16];
        assert!(cap_dec.push(&huge).is_err());
    }

    #[test]
    fn developer_role_maps_to_system_on_proto_and_passes_validation() {
        assert_eq!(role_to_proto("developer"), ChatRole::System);
        assert_eq!(role_to_proto("user"), ChatRole::User);
        assert_eq!(role_to_proto("assistant"), ChatRole::Assistant);

        let req = sample_request(json!({
            "messages": [{"role": "developer", "content": "Be concise"}]
        }));
        req.validate().expect("developer role allowed");
        let grpc_req = build_grpc_request(&req);
        assert_eq!(grpc_req.chat_items[0].role, ChatRole::System as i32);

        let func_req = sample_request(json!({
            "messages": [{"role": "function", "content": "out"}]
        }));
        let err = func_req
            .validate()
            .expect_err("function role must be rejected");
        assert!(err.to_string().contains("function"));
    }

    #[test]
    fn validate_n_user_parallel_and_function_call_rules() {
        for ok in [json!({}), json!({"n": null}), json!({"n": 1})] {
            sample_request(ok).validate().expect("n no-op should pass");
        }
        for bad in [
            json!(2),
            json!(0),
            json!(-1),
            json!("2"),
            json!(1.5),
            json!(true),
        ] {
            let req = sample_request(json!({"n": bad}));
            let err = req.validate().expect_err("n must fail");
            assert!(err.to_string().contains('n'), "message must name n: {err}");
        }

        for bad in [json!(""), json!(123), json!(true), json!("a".repeat(300))] {
            let req = sample_request(json!({"user": bad}));
            assert!(req.validate().is_err(), "bad user must fail: {req:?}");
        }
        assert!(sample_request(json!({"user": null})).validate().is_ok());
        assert!(sample_request(json!({"user": "u1"})).validate().is_ok());

        assert!(
            sample_request(json!({"parallel_tool_calls": false}))
                .validate()
                .is_ok()
        );
        assert!(
            sample_request(json!({"parallel_tool_calls": true}))
                .validate()
                .is_ok()
        );
        for bad in [json!("true"), json!(1), json!([])] {
            let req = sample_request(json!({"parallel_tool_calls": bad}));
            assert!(req.validate().is_err());
        }

        for bad in [
            json!("bogus"),
            json!(1),
            json!({"foo": "x"}),
            json!({"name": ""}),
        ] {
            let req = sample_request(json!({"function_call": bad}));
            assert!(
                req.validate().is_err(),
                "bad function_call must fail: {bad}"
            );
        }

        let bad_functions = sample_request(json!({"functions": [{"description": "no name"}]}));
        assert!(bad_functions.validate().is_err());
        let empty_name = sample_request(json!({"functions": [{"name": ""}]}));
        assert!(empty_name.validate().is_err());
    }
}
