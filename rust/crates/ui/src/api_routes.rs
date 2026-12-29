use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
use futures::StreamExt;
use leptos::prelude::*;
use leptos_axum::render_app_to_stream;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::store::Store;
use crate::types::{ChatRequest, PromptPreset, SaveThreadBody, UserPrefs};
use crate::upstream::UpstreamClient;
use crate::views::IndexPage;

#[derive(Clone)]
pub struct AppState {
    pub up: UpstreamClient,
    pub store: Store,
    pub default_model: String,
    pub api_base_public: String,
    pub leptos_options: leptos::config::LeptosOptions,
}

pub async fn index_handler(State(st): State<AppState>, req: Request<Body>) -> Response {
    let models = match st.up.list_models().await {
        Ok(m) if !m.is_empty() => m,
        _ => vec![st.default_model.clone()],
    };
    let default_model = if models.contains(&st.default_model) {
        st.default_model.clone()
    } else {
        models[0].clone()
    };
    let gpu_info = st.up.gpu_info().await;
    let api_base_public = st.api_base_public.clone();
    let opts = st.leptos_options.clone();

    let handler = render_app_to_stream(move || {
        provide_context(opts.clone());
        let models_c = models.clone();
        let dm_c = default_model.clone();
        let gpu_c = gpu_info.clone();
        let api_c = api_base_public.clone();
        view! {
            <!DOCTYPE html>
            <html lang="en" data-theme="dark">
                <head>
                    <meta charset="utf-8"/>
                    <meta name="viewport" content="width=device-width, initial-scale=1"/>
                    <title>"CowabungaAI Studio"</title>
                    <link rel="stylesheet" href="/static/app.css"/>
                </head>
                <body>
                    <IndexPage models=models_c default_model=dm_c gpu_info=gpu_c api_base_public=api_c/>
                    <script src="/static/app.js"></script>
                </body>
            </html>
        }
    });
    handler(req).await
}

pub async fn css_handler() -> impl IntoResponse {
    (
        [("content-type", "text/css; charset=utf-8")],
        include_str!("assets/app.css"),
    )
}

pub async fn js_handler() -> impl IntoResponse {
    (
        [("content-type", "application/javascript; charset=utf-8")],
        include_str!("assets/app.js"),
    )
}

pub async fn healthz() -> impl IntoResponse {
    Json(json!({"status": "ok", "ui": "cowabunga-ui-rust"}))
}

pub async fn models_route(State(st): State<AppState>) -> impl IntoResponse {
    match st.up.list_models().await {
        Ok(models) => (
            StatusCode::OK,
            Json(json!({"models": models, "default_model": st.default_model})),
        )
            .into_response(),
        Err(e) => json_err(StatusCode::BAD_GATEWAY, &e),
    }
}

pub fn build_openai_body(req: &ChatRequest, stream: bool) -> Value {
    let mut msgs: Vec<Value> = Vec::new();
    if let Some(sp) = &req.system_prompt {
        if !sp.trim().is_empty() {
            msgs.push(json!({"role": "system", "content": sp}));
        }
    }
    for m in &req.messages {
        msgs.push(json!({"role": m.role, "content": m.content}));
    }
    let mut body = json!({
        "model": req.model,
        "messages": msgs,
        "stream": stream,
    });
    if let Some(t) = req.temperature {
        body["temperature"] = json!(t);
    }
    if let Some(tp) = req.top_p {
        body["top_p"] = json!(tp);
    }
    if let Some(mt) = req.max_tokens {
        body["max_tokens"] = json!(mt);
    }
    body
}

pub async fn chat_nonstream_route(
    State(st): State<AppState>,
    Json(req): Json<ChatRequest>,
) -> Response {
    let body = build_openai_body(&req, false);
    match st.up.chat_nonstream(body).await {
        Ok((code, text)) => text_response(code, text),
        Err(e) => json_err(StatusCode::BAD_GATEWAY, &e),
    }
}

pub async fn chat_stream_route(
    State(st): State<AppState>,
    Json(req): Json<ChatRequest>,
) -> Response {
    let body = build_openai_body(&req, true);
    match st.up.chat_stream(body).await {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if code != 200 {
                let text = resp.text().await.unwrap_or_default();
                return text_response(code, text);
            }
            let stream = resp
                .bytes_stream()
                .map(|item| item.map_err(|e| std::io::Error::other(e.to_string())));
            let body_stream = Body::from_stream(stream);
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream; charset=utf-8")
                .header("cache-control", "no-cache")
                .header("x-accel-buffering", "no")
                .body(body_stream)
                .unwrap()
        }
        Err(e) => json_err(StatusCode::BAD_GATEWAY, &e),
    }
}

#[derive(Deserialize)]
pub struct MarkdownBody {
    pub text: String,
}

pub async fn markdown_route(Json(body): Json<MarkdownBody>) -> impl IntoResponse {
    Json(json!({"html": crate::markdown::render_markdown(&body.text)}))
}

pub async fn embeddings_route(State(st): State<AppState>, Json(body): Json<Value>) -> Response {
    match st.up.embeddings(body).await {
        Ok((code, text)) => text_response(code, text),
        Err(e) => json_err(StatusCode::BAD_GATEWAY, &e),
    }
}

pub async fn gpu_route(State(st): State<AppState>) -> impl IntoResponse {
    Json(json!({"gpu": st.up.gpu_info().await}))
}

pub async fn get_prefs_route(State(st): State<AppState>) -> impl IntoResponse {
    Json(st.store.get_prefs().await)
}

pub async fn save_prefs_route(
    State(st): State<AppState>,
    Json(prefs): Json<UserPrefs>,
) -> Response {
    match st.store.save_prefs(&prefs).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn list_prompts_route(State(st): State<AppState>) -> impl IntoResponse {
    Json(st.store.list_prompts().await)
}

pub async fn save_prompt_route(
    State(st): State<AppState>,
    Json(preset): Json<PromptPreset>,
) -> Response {
    match st.store.save_prompt(&preset).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn delete_prompt_route(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    match st.store.delete_prompt(&id).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn list_threads_route(State(st): State<AppState>) -> impl IntoResponse {
    Json(st.store.list_threads().await)
}

pub async fn get_thread_route(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    match st.store.get_thread(&id).await {
        Ok((meta, messages)) => Json(json!({"meta": meta, "messages": messages})).into_response(),
        Err(e) => json_err(StatusCode::NOT_FOUND, &e),
    }
}

pub async fn save_thread_route(
    State(st): State<AppState>,
    Json(body): Json<SaveThreadBody>,
) -> Response {
    match st.store.save_thread(&body.meta, &body.messages).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn delete_thread_route(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    match st.store.delete_thread(&id).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn list_keys_route(State(st): State<AppState>) -> Response {
    match st.up.list_api_keys().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => json_err(StatusCode::BAD_GATEWAY, &e),
    }
}

#[derive(Deserialize)]
pub struct CreateKeyBody {
    pub name: String,
    pub expires_days: i64,
}

pub async fn create_key_route(
    State(st): State<AppState>,
    Json(body): Json<CreateKeyBody>,
) -> Response {
    let name = if body.name.trim().is_empty() {
        "ui-key".to_string()
    } else {
        body.name.trim().to_string()
    };
    let days = body.expires_days.clamp(1, 365);
    match st.up.create_api_key(name, days).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => json_err(StatusCode::BAD_GATEWAY, &e),
    }
}

pub async fn revoke_key_route(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    match st.up.revoke_api_key(&id).await {
        Ok(code) => StatusCode::from_u16(code)
            .unwrap_or(StatusCode::NO_CONTENT)
            .into_response(),
        Err(e) => json_err(StatusCode::BAD_GATEWAY, &e),
    }
}

#[derive(Deserialize)]
pub struct TestKeyBody {
    pub key: String,
}

pub async fn test_key_route(
    State(st): State<AppState>,
    Json(body): Json<TestKeyBody>,
) -> impl IntoResponse {
    let url = format!("{}/openai/v1/models", st.up.api_base);
    match st
        .up
        .http
        .get(&url)
        .bearer_auth(body.key.trim())
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            Json(json!({"ok": true, "message": "Key authenticated against /openai/v1/models"}))
        }
        Ok(resp) => {
            let code = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            Json(json!({"ok": false, "status": code, "detail": text}))
        }
        Err(e) => Json(json!({"ok": false, "detail": e.to_string()})),
    }
}

fn text_response(code: u16, text: String) -> Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(text))
        .unwrap()
}

fn json_err(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({"detail": msg}))).into_response()
}

#[derive(Deserialize)]
pub struct TestChatBody {
    pub key: String,
    pub model: String,
    pub prompt: String,
}

pub async fn test_chat_route(
    State(st): State<AppState>,
    Json(body): Json<TestChatBody>,
) -> impl IntoResponse {
    let url = format!("{}/openai/v1/chat/completions", st.up.api_base);
    let payload = json!({
        "model": body.model,
        "messages": [{"role": "user", "content": body.prompt}],
        "max_tokens": 32,
        "temperature": 0.2,
    });
    match st
        .up
        .http
        .post(&url)
        .bearer_auth(body.key.trim())
        .json(&payload)
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
    {
        Ok(resp) => {
            let code = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            Json(json!({"ok": code == 200, "status": code, "response": text}))
        }
        Err(e) => Json(json!({"ok": false, "detail": e.to_string()})),
    }
}

fn clean_generated_title(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(idx) = s.rfind("</think>") {
        s = s[idx + "</think>".len()..].trim();
    }
    for line in s.lines() {
        let candidate = line.trim();
        if !candidate.is_empty() {
            s = candidate;
            break;
        }
    }
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("title:") {
        let _ = rest;
        s = s[6..].trim();
    }
    s = s.trim_matches(|c| c == '"' || c == '\'' || c == '`' || c == '*');
    s = s.trim_end_matches(|c| c == '.' || c == '!' || c == '。' || c == '!');
    let words: Vec<&str> = s.split_whitespace().take(8).collect();
    let joined = words.join(" ");
    let capped: String = joined.chars().take(64).collect();
    capped.trim().to_string()
}

pub async fn autotitle_thread_route(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let (mut meta, messages) = match st.store.get_thread(&id).await {
        Ok(v) => v,
        Err(e) => return json_err(StatusCode::NOT_FOUND, &e),
    };
    let first_user = messages
        .iter()
        .find(|m| m.role == "user" && !m.content.trim().is_empty())
        .map(|m| m.content.clone());
    let Some(first_user) = first_user else {
        return Json(json!({"title": meta.title, "auto": false})).into_response();
    };

    let derived: String = first_user.trim().chars().take(56).collect();
    let is_default = meta.title.trim().is_empty()
        || meta.title == "New Chat"
        || meta.title == "Untitled chat"
        || meta.title == derived
        || (meta.title.chars().count() >= 50 && derived.starts_with(&meta.title));
    if !is_default {
        return Json(json!({"title": meta.title, "auto": false, "reason": "custom title preserved"}))
            .into_response();
    }

    let snippet: String = first_user.chars().take(400).collect();
    let body = json!({
        "model": st.default_model,
        "messages": [
            {"role": "system", "content": "Write a 3 to 6 word title summarizing this user request. Output ONLY the title words on one line. No quotes, no markdown, no trailing punctuation, no explanations."},
            {"role": "user", "content": snippet}
        ],
        "max_tokens": 40,
        "temperature": 0.1,
        "top_p": 1.0,
        "stream": false
    });

    match st.up.chat_nonstream(body).await {
        Ok((200, text)) => {
            let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let raw_title = parsed["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("");
            let mut cleaned = clean_generated_title(raw_title);
            if parsed["choices"][0]["finish_reason"].as_str() == Some("length") {
                let parts: Vec<&str> = cleaned.split_whitespace().collect();
                if parts.len() > 2 {
                    cleaned = parts[..parts.len() - 1].join(" ");
                }
            }
            if !cleaned.is_empty() {
                meta.title = cleaned.clone();
                if let Err(e) = st.store.save_thread(&meta, &messages).await {
                    return Json(json!({"title": meta.title, "auto": false, "detail": e})).into_response();
                }
                return Json(json!({"title": cleaned, "auto": true})).into_response();
            }
            Json(json!({"title": meta.title, "auto": false})).into_response()
        }
        _ => Json(json!({"title": meta.title, "auto": false})).into_response(),
    }
}
