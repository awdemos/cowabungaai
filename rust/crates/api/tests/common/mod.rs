#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub type RawStreamFn = dyn FnOnce(TcpStream) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send;

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl RecordedRequest {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

pub enum MockReply {
    Json {
        status: u16,
        body: Value,
    },
    Bytes {
        status: u16,
        content_type: String,
        body: Vec<u8>,
    },
    RawTcp(Box<RawStreamFn>),
}

impl MockReply {
    pub fn ok_json(body: Value) -> Self {
        Self::Json { status: 200, body }
    }

    pub fn sse_text(body: &str) -> Self {
        Self::Bytes {
            status: 200,
            content_type: "text/event-stream".to_string(),
            body: body.as_bytes().to_vec(),
        }
    }

    pub fn raw<F, Fut>(f: F) -> Self
    where
        F: FnOnce(TcpStream) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self::RawTcp(Box::new(move |stream| Box::pin(f(stream))))
    }
}

pub struct MockServer {
    pub origin: String,
    pub v1_url: String,
    pub requests: Arc<Mutex<Vec<RecordedRequest>>>,
}

impl MockServer {
    pub fn base_url(&self) -> String {
        self.v1_url.clone()
    }

    pub async fn start<F>(handler: F) -> Self
    where
        F: Fn(RecordedRequest) -> MockReply + Send + Sync + 'static,
    {
        Self::start_shared(Arc::new(handler)).await
    }

    pub async fn start_shared<F>(handler: Arc<F>) -> Self
    where
        F: Fn(RecordedRequest) -> MockReply + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");
        let v1_url = format!("{origin}/v1");
        let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let requests_bg = requests.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = handler.clone();
                let requests = requests_bg.clone();
                tokio::spawn(async move {
                    let req = match read_request(&mut stream).await {
                        Some(r) => r,
                        None => return,
                    };
                    requests.lock().unwrap().push(req.clone());
                    match handler(req) {
                        MockReply::Json { status, body } => {
                            let bytes = serde_json::to_vec(&body).unwrap_or_default();
                            let _ = write_simple_response(
                                &mut stream,
                                status,
                                "application/json",
                                &bytes,
                            )
                            .await;
                        }
                        MockReply::Bytes {
                            status,
                            content_type,
                            body,
                        } => {
                            let _ =
                                write_simple_response(&mut stream, status, &content_type, &body)
                                    .await;
                        }
                        MockReply::RawTcp(f) => f(stream).await,
                    }
                });
            }
        });

        Self {
            origin,
            v1_url,
            requests,
        }
    }

    pub fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

pub async fn write_simple_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status,
        reason_phrase(status),
        content_type,
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    stream.shutdown().await
}

pub async fn write_sse_head(stream: &mut TcpStream) -> std::io::Result<()> {
    stream
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
        )
        .await?;
    stream.flush().await
}

async fn read_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut head_buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        if let Some(pos) = find_subslice(&head_buf, b"\r\n\r\n") {
            let rest = head_buf[pos + 4..].to_vec();
            let head_text = String::from_utf8(head_buf[..pos].to_vec()).ok()?;
            let mut lines = head_text.split("\r\n");
            let req_line = lines.next()?;
            let mut parts = req_line.split_whitespace();
            let method = parts.next()?.to_string();
            let path = parts.next()?.to_string();
            let mut headers = HashMap::new();
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                }
            }
            let content_length = headers
                .get("content-length")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            let mut body = rest;
            while body.len() < content_length {
                let n = stream.read(&mut tmp).await.ok()?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&tmp[..n]);
            }
            body.truncate(content_length);
            return Some(RecordedRequest {
                method,
                path,
                headers,
                body,
            });
        }
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 || head_buf.len() > 64 * 1024 {
            return None;
        }
        head_buf.extend_from_slice(&tmp[..n]);
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

pub fn closed_port_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}/v1")
}

pub fn sse_data_payloads(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|s| s.trim_start().to_string())
        .collect()
}
