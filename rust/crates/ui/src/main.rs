//! CowabungaAI UI server entry point (Leptos SSR on Axum).

use std::time::Duration;

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use leptos::prelude::*;
use leptos_axum::render_app_to_stream;
use serde_json::Value;

use cowabunga_ui::App;

#[derive(Clone)]
struct AppState {
    api_base: String,
    api_key: String,
    default_model: String,
    api_docs_url: String,
    leptos_options: leptos::config::LeptosOptions,
}

#[tokio::main]
async fn main() {
    let _ = any_spawner::Executor::init_tokio();
    let conf = get_configuration(None).unwrap();
    let leptos_options = conf.leptos_options;
    let addr = leptos_options.site_addr;

    let state = AppState {
        api_base: std::env::var("COWABUNGA_API_BASE_URL")
            .unwrap_or_else(|_| "http://api:8080".to_string())
            .trim_end_matches('/')
            .to_string(),
        api_key: std::env::var("COWABUNGA_API_KEY").unwrap_or_default(),
        default_model: std::env::var("DEFAULT_MODEL").unwrap_or_else(|_| "lfm3".to_string()),
        api_docs_url: std::env::var("PUBLIC_API_DOCS_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:18080/docs".to_string()),
        leptos_options,
    };

    tracing_subscriber::fmt::init();

    let app = Router::new()
        .route("/", get(index_handler))
        .route("/ui/chat", post(proxy_chat))
        .route("/ui/embeddings", post(proxy_embeddings))
        .route("/ui/models", get(proxy_models))
        .route("/healthz", get(healthz))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    tracing::info!("CowabungaAI Rust Leptos UI listening on {}", addr);
    axum::serve(listener, app).await.unwrap();
}

async fn healthz() -> impl IntoResponse {
    axum::Json(serde_json::json!({"status": "ok", "ui": "cowabunga-ui-rust"}))
}

async fn index_handler(State(st): State<AppState>, req: Request<Body>) -> Response {
    let gpu_info = gpu_summary().await;
    let (api_status, mut models) = match fetch_models(&st).await {
        Ok(m) => (format!("Connected ({} models available)", m.len()), m),
        Err(e) => (format!("API unreachable: {}", e), Vec::new()),
    };
    if models.is_empty() {
        models.push(st.default_model.clone());
    }
    let default_model = if models.contains(&st.default_model) {
        st.default_model.clone()
    } else {
        models[0].clone()
    };
    let api_docs_url = st.api_docs_url.clone();
    let opts = st.leptos_options.clone();

    let handler = render_app_to_stream(move || {
        provide_context(opts.clone());
        shell(
            gpu_info.clone(),
            api_status.clone(),
            models.clone(),
            default_model.clone(),
            api_docs_url.clone(),
        )
    });
    handler(req).await
}

fn shell(
    gpu_info: String,
    api_status: String,
    models: Vec<String>,
    default_model: String,
    api_docs_url: String,
) -> impl IntoView {
    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8"/>
                <meta name="viewport" content="width=device-width, initial-scale=1"/>
                <title>"CowabungaAI"</title>
            </head>
            <body>
                <App gpu_info=gpu_info api_status=api_status models=models default_model=default_model api_docs_url=api_docs_url/>
            </body>
        </html>
    }
}

async fn gpu_summary() -> String {
    let run = tokio::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,memory.used,memory.free",
            "--format=csv,noheader",
        ])
        .output();
    match tokio::time::timeout(Duration::from_secs(5), run).await {
        Ok(Ok(out)) if out.status.success() => {
            format!("GPU: {}", String::from_utf8_lossy(&out.stdout).trim())
        }
        _ => "nvidia-smi unavailable on UI node".to_string(),
    }
}

async fn fetch_models(st: &AppState) -> Result<Vec<String>, String> {
    let url = format!("{}/openai/v1/models", st.api_base);
    let (code, body) = http_request("GET", &url, Some(&st.api_key), None).await?;
    if code != 200 {
        return Err(format!("HTTP {}", code));
    }
    let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok(v["data"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m["id"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default())
}

async fn proxy_chat(State(st): State<AppState>, body: String) -> Response {
    proxy_to_api(&st, "/openai/v1/chat/completions", body.into_bytes()).await
}

async fn proxy_embeddings(State(st): State<AppState>, body: String) -> Response {
    proxy_to_api(&st, "/openai/v1/embeddings", body.into_bytes()).await
}

async fn proxy_models(State(st): State<AppState>) -> Response {
    let url = format!("{}/openai/v1/models", st.api_base);
    match http_request("GET", &url, Some(&st.api_key), None).await {
        Ok((code, bytes)) => json_response(code, bytes),
        Err(e) => json_response(
            502,
            serde_json::json!({"error": e}).to_string().into_bytes(),
        ),
    }
}

async fn proxy_to_api(st: &AppState, path: &str, body: Vec<u8>) -> Response {
    let url = format!("{}{}", st.api_base, path);
    match http_request("POST", &url, Some(&st.api_key), Some(body)).await {
        Ok((code, bytes)) => json_response(code, bytes),
        Err(e) => json_response(
            502,
            serde_json::json!({"error": e}).to_string().into_bytes(),
        ),
    }
}

fn json_response(code: u16, bytes: Vec<u8>) -> Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(bytes))
        .unwrap()
}

fn split_http_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("Only http:// upstream URLs supported, got {}", url))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|e| e.to_string())?),
        None => (authority.to_string(), 80u16),
    };
    Ok((host, port, path.to_string()))
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_line = String::from_utf8_lossy(&data[..pos]).to_string();
        let hex_part = size_line.split(';').next().unwrap_or("0").trim();
        let size = usize::from_str_radix(hex_part, 16).unwrap_or(0);
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size + 2 {
            out.extend_from_slice(data);
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
    out
}

async fn http_request(
    method: &str,
    url: &str,
    bearer: Option<&str>,
    body: Option<Vec<u8>>,
) -> Result<(u16, Vec<u8>), String> {
    let (host, port, path) = split_http_url(url)?;
    let body_bytes = body.unwrap_or_default();

    let fut = async {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|e| e.to_string())?;
        stream.set_nodelay(true).map_err(|e| e.to_string())?;

        let mut req = format!(
            "{} {} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n",
            method,
            path,
            host,
            port,
            body_bytes.len()
        );
        if let Some(tok) = bearer {
            if !tok.is_empty() {
                req.push_str(&format!("Authorization: Bearer {}\r\n", tok));
            }
        }
        req.push_str("\r\n");

        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        if !body_bytes.is_empty() {
            stream
                .write_all(&body_bytes)
                .await
                .map_err(|e| e.to_string())?;
        }
        stream.flush().await.map_err(|e| e.to_string())?;

        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<Vec<u8>, String>(raw)
    };

    let raw = tokio::time::timeout(Duration::from_secs(180), fut)
        .await
        .map_err(|_| "upstream request timed out".to_string())??;

    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response".to_string())?;
    let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let mut lines = headers.lines();
    let status_line = lines.next().unwrap_or("HTTP/1.1 502 Bad Gateway");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(502);

    let lower_headers = headers.to_lowercase();
    let body_part = raw[header_end + 4..].to_vec();
    let body = if lower_headers.contains("transfer-encoding:") && lower_headers.contains("chunked")
    {
        decode_chunked(&body_part)
    } else {
        body_part
    };
    Ok((code, body))
}
