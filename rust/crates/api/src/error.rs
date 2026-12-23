//! API error types and OpenAI-compatible error responses.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::{Value, json};

/// Errors surfaced by API route handlers.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// The requested model is not configured or available.
    #[error("model not available: {0}")]
    ModelNotAvailable(String),

    /// The request body is not valid JSON or violates the OpenAI schema.
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    /// Upstream HTTP model server returned a non-success response or failed.
    #[error("upstream error ({status}): {message}")]
    Upstream {
        status: StatusCode,
        message: String,
        code: Option<Value>,
        error_type: &'static str,
    },

    /// Upstream model server timed out waiting for response headers.
    #[error("upstream timeout: {0}")]
    UpstreamTimeout(String),

    /// Upstream stream failed or ended prematurely.
    #[error("stream interrupted: {0}")]
    StreamInterrupted(String),

    /// A backend gRPC call failed.
    #[error("backend error: {0}")]
    Backend(#[from] tonic::Status),

    /// An unexpected internal failure.
    #[error("internal error: {0}")]
    Internal(#[from] anyhow::Error),
}

impl ApiError {
    pub fn invalid_request(msg: impl Into<String>) -> Self {
        Self::InvalidRequest(msg.into())
    }

    pub fn upstream_transport() -> Self {
        Self::Upstream {
            status: StatusCode::BAD_GATEWAY,
            message: "Failed to connect to upstream model backend".to_string(),
            code: Some(json!("upstream_unavailable")),
            error_type: "server_error",
        }
    }

    pub fn stream_interrupted(msg: impl Into<String>) -> Self {
        Self::StreamInterrupted(msg.into())
    }

    pub fn json_rejection(rejection: &axum::extract::rejection::JsonRejection) -> Self {
        let raw = rejection.body_text();
        let clean: String = raw.chars().take(500).collect();
        Self::InvalidRequest(clean)
    }

    pub fn status_and_body(&self) -> (StatusCode, ErrorResponse) {
        match self {
            ApiError::ModelNotAvailable(name) => (
                StatusCode::NOT_FOUND,
                error_body(
                    format!("Model '{name}' is not available"),
                    "invalid_request_error",
                    Some(json!("model_not_found")),
                ),
            ),
            ApiError::InvalidRequest(msg) => (
                StatusCode::BAD_REQUEST,
                error_body(msg.clone(), "invalid_request_error", None),
            ),
            ApiError::Upstream {
                status,
                message,
                code,
                error_type,
            } => (
                *status,
                error_body(message.clone(), error_type, code.clone()),
            ),
            ApiError::UpstreamTimeout(msg) => (
                StatusCode::GATEWAY_TIMEOUT,
                error_body(msg.clone(), "server_error", Some(json!("upstream_timeout"))),
            ),
            ApiError::StreamInterrupted(msg) => (
                StatusCode::BAD_GATEWAY,
                error_body(
                    msg.clone(),
                    "server_error",
                    Some(json!("stream_interrupted")),
                ),
            ),
            ApiError::Backend(status) => match status.code() {
                tonic::Code::InvalidArgument => (
                    StatusCode::BAD_REQUEST,
                    error_body(
                        clean_tonic_message(status.message()),
                        "invalid_request_error",
                        None,
                    ),
                ),
                tonic::Code::NotFound => (
                    StatusCode::NOT_FOUND,
                    error_body(
                        clean_tonic_message(status.message()),
                        "invalid_request_error",
                        None,
                    ),
                ),
                tonic::Code::Unauthenticated | tonic::Code::PermissionDenied => (
                    StatusCode::UNAUTHORIZED,
                    error_body(
                        "Authentication failed".to_string(),
                        "authentication_error",
                        None,
                    ),
                ),
                _ => (
                    StatusCode::BAD_GATEWAY,
                    error_body(clean_tonic_message(status.message()), "server_error", None),
                ),
            },
            ApiError::Internal(err) => {
                tracing::error!(error = %err, "internal API error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    error_body("Internal server error".to_string(), "server_error", None),
                )
            }
        }
    }
}

fn clean_tonic_message(msg: &str) -> String {
    let clean: String = msg
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(500)
        .collect();
    if clean.trim().is_empty() {
        "Backend error".to_string()
    } else {
        clean
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, mut body) = self.status_and_body();
        if status == StatusCode::TOO_MANY_REQUESTS {
            body.error.r#type = "rate_limit_error";
        }
        (status, Json(body)).into_response()
    }
}

fn clean_error_type(error_type: &str) -> &'static str {
    match error_type {
        "invalid_request_error" => "invalid_request_error",
        "authentication_error" => "authentication_error",
        "not_found_error" => "not_found_error",
        "rate_limit_error" => "rate_limit_error",
        _ => "server_error",
    }
}

fn error_body(message: String, error_type: &str, code: Option<Value>) -> ErrorResponse {
    ErrorResponse {
        error: ErrorBody {
            message,
            r#type: clean_error_type(error_type),
            param: None,
            code,
        },
    }
}

/// Inner OpenAI error object.
#[derive(Debug, Clone, Serialize)]
pub struct ErrorBody {
    pub message: String,
    pub r#type: &'static str,
    pub param: Option<String>,
    pub code: Option<Value>,
}

/// JSON error payload returned by the API.
#[derive(Debug, Clone, Serialize)]
pub struct ErrorResponse {
    pub error: ErrorBody,
}

/// Build an OpenAI-shaped `{"error": {...}}` JSON value (also used for SSE error events).
pub fn error_envelope(message: impl Into<String>, error_type: &str, code: Option<Value>) -> Value {
    json!({
        "error": {
            "message": message.into(),
            "type": clean_error_type(error_type),
            "param": Value::Null,
            "code": code.unwrap_or(Value::Null),
        }
    })
}

/// Build a full HTTP `Response` with an OpenAI error envelope.
pub fn error_response(
    status: StatusCode,
    error_type: &str,
    message: impl Into<String>,
    code: Option<Value>,
) -> Response {
    let resolved_type = if status == StatusCode::TOO_MANY_REQUESTS {
        "rate_limit_error"
    } else {
        error_type
    };
    (status, Json(error_envelope(message, resolved_type, code))).into_response()
}

/// Public helper returning a 404 OpenAI error envelope response.
pub fn not_found_error(msg: impl Into<String>) -> Response {
    error_response(
        StatusCode::NOT_FOUND,
        "not_found_error",
        msg,
        Some(json!("not_found")),
    )
}

/// Public helper returning a 400 OpenAI error envelope response.
pub fn invalid_request_error(msg: impl Into<String>) -> Response {
    error_response(StatusCode::BAD_REQUEST, "invalid_request_error", msg, None)
}

/// Build `ApiError::Upstream` from an upstream HTTP status and bounded body text.
pub fn upstream_http_error(status: StatusCode, body_text: &str) -> ApiError {
    let snippet: String = body_text.chars().take(500).collect();
    if status.is_server_error() {
        tracing::warn!(upstream_status = status.as_u16(), upstream_body = %snippet, "upstream server error");
        let client_status = if status.as_u16() == 503 {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::BAD_GATEWAY
        };
        return ApiError::Upstream {
            status: client_status,
            message: format!("Upstream model backend returned HTTP {}", status.as_u16()),
            code: None,
            error_type: "server_error",
        };
    }

    let parsed: Option<Value> = serde_json::from_str(body_text).ok();
    let upstream_message = parsed.as_ref().and_then(|v| {
        v.get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .or_else(|| v.get("message").and_then(|m| m.as_str()))
    });
    let upstream_code = parsed.as_ref().and_then(|v| {
        v.get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| if c.is_null() { None } else { Some(c.clone()) })
    });
    let upstream_error_type = parsed
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(|e| e.get("type"))
        .and_then(|t| t.as_str())
        .filter(|t| {
            matches!(
                *t,
                "invalid_request_error"
                    | "authentication_error"
                    | "rate_limit_error"
                    | "not_found_error"
            )
        });

    let message = match upstream_message {
        Some(msg) => msg.chars().take(1000).collect::<String>(),
        None => {
            let trimmed = body_text.trim_start();
            if trimmed.starts_with('<') || trimmed.to_ascii_lowercase().contains("<html") {
                format!("Upstream model backend returned HTTP {}", status.as_u16())
            } else {
                let clean: String = snippet
                    .chars()
                    .filter(|c| !c.is_control() || *c == ' ')
                    .take(300)
                    .collect();
                if clean.trim().is_empty() {
                    format!("Upstream model backend returned HTTP {}", status.as_u16())
                } else {
                    clean
                }
            }
        }
    };

    let (client_status, fallback_type): (StatusCode, &'static str) = match status.as_u16() {
        400 => (StatusCode::BAD_REQUEST, "invalid_request_error"),
        401 => (StatusCode::UNAUTHORIZED, "authentication_error"),
        404 => (StatusCode::NOT_FOUND, "invalid_request_error"),
        413 => (StatusCode::PAYLOAD_TOO_LARGE, "invalid_request_error"),
        422 => (StatusCode::BAD_REQUEST, "invalid_request_error"),
        429 => (StatusCode::TOO_MANY_REQUESTS, "rate_limit_error"),
        s if (400..500).contains(&s) => (
            StatusCode::from_u16(s).unwrap_or(StatusCode::BAD_REQUEST),
            "invalid_request_error",
        ),
        _ => (StatusCode::BAD_GATEWAY, "server_error"),
    };
    let error_type = match upstream_error_type {
        Some(t) => clean_error_type(t),
        None => fallback_type,
    };

    ApiError::Upstream {
        status: client_status,
        message,
        code: upstream_code,
        error_type,
    }
}
