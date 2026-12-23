//! CowabungaAI Rust WebUI server (Leptos SSR + same-origin API proxy).

use std::env;
use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::{Json, State},
    http::{StatusCode, header},
    response::{Html, Response},
    routing::{get, post},
};
use leptos::prelude::*;
use serde_json::{Value, json};

use cowabunga_ui::App;

struct AppCfg {
    api_base: String,
    api_key: String,
    default_model: String,
    client: reqwest::Client,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_env_filter("info,cowabunga_ui=debug").init();
    let cfg = Arc::new(AppCfg {
        api_base: env::var("COWABUNGA_API_BASE_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8080".to_string())
            .trim_end_matches('/')
            .to_string(),
        api_key: env::var("OPENAI_API_KEY").unwrap_or_else(|_| "test-key".to_string()),
        default_model: env::var("DEFAULT_MODEL")
            .unwrap_or_else(|_| "ThinkingCap-Qwen4-35B-A3B-Q4_K_M".to_string()),
        client: reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("failed to build HTTP client"),
    });
    let bind_addr = env::var("COWABUNGA_UI_BIND").unwrap_or_else(|_| "0.0.0.0:3000".to_string());

    let app = Router::new()
        .route("/", get(index_handler))
        .route("/style.css", get(css_handler))
        .route("/app.js", get(js_handler))
        .route("/ui-api/models", get(models_proxy))
        .route("/ui-api/chat", post(chat_proxy))
        .with_state(cfg);

    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .expect("failed to bind UI listener");
    tracing::info!("CowabungaAI Rust WebUI listening on {}", listener.local_addr().unwrap());
    axum::serve(listener, app).await.expect("UI server error");
}

async fn index_handler(State(cfg): State<Arc<AppCfg>>) -> Html<String> {
    let default_model = cfg.default_model.clone();
    let default_base_url = cfg.api_base.clone();
    Html(
        view! {
            <!DOCTYPE html>
            <html lang="en">
                <head>
                    <meta charset="utf-8"/>
                    <meta name="viewport" content="width=device-width, initial-scale=1"/>
                    <title>"CowabungaAI"</title>
                    <link rel="stylesheet" href="/style.css"/>
                </head>
                <body>
                    <App default_model=default_model default_base_url=default_base_url/>
                </body>
            </html>
        }
        .to_html(),
    )
}

async fn css_handler() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/css; charset=utf-8")
        .body(Body::from(CSS))
        .unwrap()
}

async fn js_handler() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/javascript; charset=utf-8")
        .body(Body::from(JS))
        .unwrap()
}

async fn models_proxy(State(cfg): State<Arc<AppCfg>>) -> Response {
    match cfg
        .client
        .get(format!("{}/openai/v1/models", cfg.api_base))
        .bearer_auth(&cfg.api_key)
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status();
            let body = resp.bytes().await.unwrap_or_default();
            Response::builder()
                .status(status.as_u16())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap()
        }
        Err(err) => Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "error": err.to_string() }).to_string()))
            .unwrap(),
    }
}

async fn chat_proxy(State(cfg): State<Arc<AppCfg>>, Json(body): Json<Value>) -> Response {
    let mut payload = body.as_object().cloned().unwrap_or_default();
    payload.insert("stream".to_string(), Value::Bool(true));
    if !payload.get("model").and_then(|m| m.as_str()).map(|s| !s.is_empty()).unwrap_or(false) {
        payload.insert("model".to_string(), Value::String(cfg.default_model.clone()));
    }
    match cfg
        .client
        .post(format!("{}/openai/v1/chat/completions", cfg.api_base))
        .bearer_auth(&cfg.api_key)
        .json(&Value::Object(payload))
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status();
            if status.is_success() {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
                    .header(header::CACHE_CONTROL, "no-cache")
                    .body(Body::from_stream(resp.bytes_stream()))
                    .unwrap()
            } else {
                let text = resp.text().await.unwrap_or_default();
                Response::builder()
                    .status(status.as_u16())
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(text))
                    .unwrap()
            }
        }
        Err(err) => Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "error": err.to_string() }).to_string()))
            .unwrap(),
    }
}

const CSS: &str = include_str!("style.css");
const JS: &str = include_str!("app.js");
