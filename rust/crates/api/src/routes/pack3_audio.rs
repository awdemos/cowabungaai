//! Pack 3 speech-to-text and text-to-speech proxy endpoints.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    body::Body,
    extract::{Extension, State, rejection::JsonRejection},
    http::{
        StatusCode,
        header::{self, HeaderValue},
    },
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error};
use crate::state::AppState;

const MAX_AUDIO_BASE64_CHARS: usize = 22_000_000;
const MAX_AUDIO_DECODED_BYTES: usize = 15_000_000;
const MAX_STT_RESP_BYTES: usize = 2 * 1024 * 1024;
const MAX_TTS_BYTES: usize = 32 * 1024 * 1024;

fn decode_audio_base64(raw: &str) -> Result<Vec<u8>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_AUDIO_BASE64_CHARS {
        return Err("Field 'audioBase64' must be non-empty and at most 22000000 characters");
    }
    let payload = if trimmed.starts_with("data:") {
        match trimmed.split_once(";base64,") {
            Some((_, b64)) => b64,
            None => return Err("Data URI must use base64 encoding"),
        }
    } else {
        trimmed
    };
    let cleaned: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    let decoded = STANDARD
        .decode(cleaned.as_bytes())
        .or_else(|_| STANDARD_NO_PAD.decode(cleaned.as_bytes()))
        .or_else(|_| URL_SAFE.decode(cleaned.as_bytes()))
        .or_else(|_| URL_SAFE_NO_PAD.decode(cleaned.as_bytes()))
        .map_err(|_| "Field 'audioBase64' is not valid base64")?;
    if decoded.len() < 44 || decoded.len() > MAX_AUDIO_DECODED_BYTES {
        return Err("Decoded audio must be 44 bytes to 15MB");
    }
    Ok(decoded)
}

fn mime_filename(mime: &str) -> Option<&'static str> {
    match mime {
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some("audio.wav"),
        "audio/webm" => Some("audio.webm"),
        "audio/mp4" => Some("audio.m4a"),
        "audio/ogg" => Some("audio.ogg"),
        _ => None,
    }
}

/// Build a multipart/form-data body for OpenAI-compatible audio transcription.
pub fn build_transcription_multipart(
    boundary: &str,
    mime_type: &str,
    language: Option<&str>,
    audio: &[u8],
) -> Vec<u8> {
    fn push(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(s.as_bytes());
    }

    let filename = mime_filename(mime_type).unwrap_or("audio.wav");
    let mut out: Vec<u8> = Vec::with_capacity(audio.len() + 512);

    push(&mut out, &format!("--{boundary}\r\n"));
    push(
        &mut out,
        "Content-Disposition: form-data; name=\"model\"\r\n\r\n",
    );
    push(&mut out, "whisper-1\r\n");

    if let Some(lang) = language {
        push(&mut out, &format!("--{boundary}\r\n"));
        push(
            &mut out,
            "Content-Disposition: form-data; name=\"language\"\r\n\r\n",
        );
        push(&mut out, lang);
        push(&mut out, "\r\n");
    }

    push(&mut out, &format!("--{boundary}\r\n"));
    push(
        &mut out,
        &format!("Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n"),
    );
    push(&mut out, &format!("Content-Type: {mime_type}\r\n\r\n"));
    out.extend_from_slice(audio);
    push(&mut out, "\r\n");
    push(&mut out, &format!("--{boundary}--\r\n"));
    out
}

/// Proxy audio transcription to the STT sidecar, parameterized by base URL.
pub async fn transcriptions_inner(base_stt: &str, body: &Value) -> Response {
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let Some(raw_b64) = body.get("audioBase64").and_then(Value::as_str) else {
        return invalid_request_error("Field 'audioBase64' is required");
    };
    let audio = match decode_audio_base64(raw_b64) {
        Ok(bytes) => bytes,
        Err(msg) => return invalid_request_error(msg),
    };
    let mime_type = match body.get("mimeType").filter(|v| !v.is_null()) {
        None => "audio/wav".to_string(),
        Some(Value::String(s)) if mime_filename(s).is_some() => s.clone(),
        Some(_) => {
            return invalid_request_error("Field 'mimeType' is not a supported audio format");
        }
    };
    let language: Option<String> = match body.get("language").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::String(s))
            if (1..=10).contains(&s.len())
                && s.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-') =>
        {
            Some(s.clone())
        }
        Some(_) => {
            return invalid_request_error("Field 'language' must be 1..10 letters or hyphens");
        }
    };

    let boundary = format!("cbboundary{}", &Uuid::new_v4().simple().to_string()[..24]);
    let body_bytes =
        build_transcription_multipart(&boundary, &mime_type, language.as_deref(), &audio);
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let url = format!("{}/v1/audio/transcriptions", base_stt.trim_end_matches('/'));
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return error_response(
                StatusCode::BAD_GATEWAY,
                "server_error",
                "Speech transcription upstream failed",
                None,
            );
        }
    };

    let send_fut = async {
        let mut resp = client
            .post(&url)
            .header(header::CONTENT_TYPE, content_type)
            .body(body_bytes)
            .send()
            .await
            .ok()?;
        let status = resp.status();
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await.ok()? {
            if buf.len().saturating_add(chunk.len()) > MAX_STT_RESP_BYTES {
                break;
            }
            buf.extend_from_slice(&chunk);
        }
        Some((status, buf))
    };

    let outcome = tokio::time::timeout(Duration::from_secs(90), send_fut)
        .await
        .ok()
        .flatten();
    let Some((status, buf)) = outcome else {
        tracing::warn!("speech transcription request timed out or failed");
        return error_response(
            StatusCode::BAD_GATEWAY,
            "server_error",
            "Speech transcription upstream failed",
            None,
        );
    };

    if status.is_success() {
        if let Ok(val) = serde_json::from_slice::<Value>(&buf) {
            if let Some(t) = val.get("text").and_then(Value::as_str) {
                return (StatusCode::OK, Json(json!({ "text": t }))).into_response();
            }
            if let Some(t) = val.as_str() {
                return (StatusCode::OK, Json(json!({ "text": t }))).into_response();
            }
        }
        let plain = String::from_utf8_lossy(&buf).trim().to_string();
        if !plain.is_empty() && !plain.starts_with('{') {
            return (StatusCode::OK, Json(json!({ "text": plain }))).into_response();
        }
        return error_response(
            StatusCode::BAD_GATEWAY,
            "server_error",
            "Speech transcription upstream failed",
            None,
        );
    }

    tracing::warn!(
        status = status.as_u16(),
        "STT upstream returned non-success status"
    );
    let err_status = if status.is_client_error() {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::BAD_GATEWAY
    };
    error_response(
        err_status,
        "server_error",
        "Speech transcription upstream failed",
        None,
    )
}

/// Proxy text-to-speech to the TTS sidecar, parameterized by base URL.
pub async fn speech_inner(base_tts: &str, body: &Value) -> Response {
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let Some(input) = body
        .get("input")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 8000)
    else {
        return invalid_request_error("Field 'input' must be 1..8000 characters");
    };
    let voice = match body.get("voice").filter(|v| !v.is_null()) {
        None => "af_heart",
        Some(Value::String(s))
            if !s.is_empty()
                && s.len() <= 60
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')) =>
        {
            s.as_str()
        }
        Some(_) => return invalid_request_error("Field 'voice' is invalid"),
    };
    let speed = match body.get("speed").filter(|v| !v.is_null()) {
        None => 1.0f64,
        Some(v) => match v.as_f64() {
            Some(n) if n.is_finite() && (0.5..=2.0).contains(&n) => n,
            _ => return invalid_request_error("Field 'speed' must be between 0.5 and 2.0"),
        },
    };

    let url = format!("{}/v1/audio/speech", base_tts.trim_end_matches('/'));
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return error_response(
                StatusCode::BAD_GATEWAY,
                "server_error",
                "Text-to-speech service unavailable",
                None,
            );
        }
    };

    let fetch = async {
        let resp = client
            .post(&url)
            .json(&json!({
                "model": "kokoro",
                "input": input,
                "voice": voice,
                "speed": speed,
                "response_format": "wav",
            }))
            .send()
            .await
            .ok()?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("audio/wav")
            .to_string();
        let mut resp = resp;
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await.ok()? {
            if buf.len().saturating_add(chunk.len()) > MAX_TTS_BYTES {
                return Some((status, Vec::new(), String::new(), true));
            }
            buf.extend_from_slice(&chunk);
        }
        Some((status, buf, ct, false))
    };

    let result = tokio::time::timeout(Duration::from_secs(90), fetch)
        .await
        .ok()
        .flatten();
    let Some((status, buf, ct, overflow)) = result else {
        return error_response(
            StatusCode::BAD_GATEWAY,
            "server_error",
            "Text-to-speech service unavailable",
            None,
        );
    };
    if !status.is_success() || overflow || buf.is_empty() {
        return error_response(
            StatusCode::BAD_GATEWAY,
            "server_error",
            "Text-to-speech service unavailable",
            None,
        );
    }

    let header_val =
        HeaderValue::from_str(&ct).unwrap_or_else(|_| HeaderValue::from_static("audio/wav"));
    let mut resp = Response::new(Body::from(buf));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(header::CONTENT_TYPE, header_val);
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn transcriptions(
    State(state): State<Arc<AppState>>,
    Extension(_auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object with 'audioBase64'");
    };
    transcriptions_inner(&state.pack3.sidecars.stt_base, &body).await
}

pub async fn speech(
    State(state): State<Arc<AppState>>,
    Extension(_auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object with 'input'");
    };
    speech_inner(&state.pack3.sidecars.tts_base, &body).await
}
