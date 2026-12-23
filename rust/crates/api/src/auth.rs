//! API-key authentication extractor.

use std::net::IpAddr;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{FromRequestParts, Request},
    http::{Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::error::error_response;
use crate::state::AppState;

/// Authenticated request principal.
#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user_id: String,
    pub api_key_id: String,
    pub api_key_name: String,
    pub is_admin: bool,
    pub scopes: Vec<String>,
    pub allowed_models: Vec<String>,
    pub allowed_cidrs: Vec<String>,
    pub workspace_id: Option<String>,
    pub client_ip: String,
}

/// Extract an Authorization header of the form `Bearer <api-key>` and validate
/// it against the configured storage backend.
impl FromRequestParts<Arc<AppState>> for AuthUser {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .ok_or(AuthError::Missing)?;

        let token = header
            .strip_prefix("Bearer ")
            .or_else(|| header.strip_prefix("bearer "))
            .ok_or(AuthError::Malformed)?;

        match state.storage.get_api_key(token).await {
            Ok(record) => {
                let _ = state.storage.record_api_key_usage(&record.id).await;
                let is_admin = state
                    .storage
                    .is_admin_user(&record.user_id)
                    .await
                    .unwrap_or(false);
                let client_ip = resolve_client_ip(parts);
                Ok(AuthUser {
                    user_id: record.user_id,
                    api_key_id: record.id,
                    api_key_name: record.name,
                    is_admin,
                    scopes: record.scopes,
                    allowed_models: record.allowed_models,
                    allowed_cidrs: record.allowed_cidrs,
                    workspace_id: record.workspace_id,
                    client_ip,
                })
            }
            Err(cowabunga_db::StorageError::NotFound) => Err(AuthError::Invalid),
            Err(_) => Err(AuthError::Storage),
        }
    }
}

/// Authentication failure variants.
#[derive(Debug, Clone, Copy)]
pub enum AuthError {
    Missing,
    Malformed,
    Invalid,
    Storage,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, message, kind) = match self {
            AuthError::Missing => (
                StatusCode::UNAUTHORIZED,
                "Missing Authorization header",
                "authentication_error",
            ),
            AuthError::Malformed => (
                StatusCode::UNAUTHORIZED,
                "Malformed Authorization header",
                "authentication_error",
            ),
            AuthError::Invalid => (
                StatusCode::UNAUTHORIZED,
                "Invalid API key",
                "authentication_error",
            ),
            AuthError::Storage => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Auth storage error",
                "server_error",
            ),
        };
        error_response(status, kind, message, None)
    }
}

fn resolve_client_ip(parts: &Parts) -> String {
    let peer_ip = parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0.ip());
    if let Some(ip) = peer_ip.filter(|ip| !ip.is_loopback()) {
        return ip.to_string();
    }
    let xff_ip = parts
        .headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .and_then(|first| first.trim().parse::<IpAddr>().ok());
    if let Some(ip) = xff_ip {
        return ip.to_string();
    }
    peer_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

/// Parse a CIDR block or bare IP address into an `IpNet` (bare IPs get /32 or /128).
pub fn parse_cidr_or_ip(s: &str) -> Option<ipnet::IpNet> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(net) = t.parse::<ipnet::IpNet>() {
        return Some(net);
    }
    t.parse::<IpAddr>().ok().map(ipnet::IpNet::from)
}

/// Return whether `ip` is covered by `cidrs`.
/// An empty `cidrs` slice means no IP restriction and returns `true`; invalid entries are ignored
/// and `false` is returned when nothing matches.
pub fn ip_allowed(ip: &str, cidrs: &[String]) -> bool {
    if cidrs.is_empty() {
        return true;
    }
    let Ok(addr) = ip.trim().parse::<IpAddr>() else {
        return false;
    };
    cidrs
        .iter()
        .filter_map(|c| parse_cidr_or_ip(c))
        .any(|net| net.contains(&addr))
}

/// Map a protected HTTP method and path to its required API key scope, if any.
pub fn required_scope(method: &Method, path: &str) -> Option<&'static str> {
    if path == "/api/v1/me" {
        return None;
    }
    if *method == Method::GET
        && (path == "/openai/v1/models" || path.starts_with("/openai/v1/models/"))
    {
        return Some("models:read");
    }
    if path == "/openai/v1/chat/completions"
        || path == "/openai/v1/completions"
        || path.starts_with("/openai/v1/completions/")
        || path == "/openai/v1/threads"
        || path.starts_with("/openai/v1/threads/")
        || path.starts_with("/openai/v1/audio/")
    {
        return Some("chat:write");
    }
    if path.starts_with("/api/v1/tools/") || path.starts_with("/api/v1/mcp/") {
        return Some("tools:execute");
    }
    if path == "/openai/v1/keys"
        || path.starts_with("/openai/v1/keys/")
        || path == "/api/v1/workspaces"
        || path.starts_with("/api/v1/workspaces/")
    {
        return Some("keys:manage");
    }
    if [
        "/api/v1/admin/overview",
        "/api/v1/admin/quotas",
        "/api/v1/admin/observability",
        "/api/v1/admin/traces",
    ]
    .iter()
    .any(|p| path == *p || path.starts_with(&format!("{p}/")))
    {
        return Some("admin:read");
    }
    Some("chat:write")
}

/// Middleware that validates auth and injects `AuthUser` into extensions.
pub async fn auth_middleware(
    state: axum::extract::State<Arc<AppState>>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    match AuthUser::from_request_parts(&mut parts, &state.0).await {
        Ok(user) => {
            if !user.allowed_cidrs.is_empty() && !ip_allowed(&user.client_ip, &user.allowed_cidrs) {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    "Client IP is not allowed for this API key",
                    Some(json!("ip_not_allowed")),
                );
            }
            if !user.scopes.is_empty() {
                if let Some(sc) = required_scope(&parts.method, parts.uri.path()) {
                    if !user.scopes.iter().any(|s| s == sc) {
                        return error_response(
                            StatusCode::FORBIDDEN,
                            "permission_error",
                            "Insufficient API key scope",
                            Some(json!(format!("scope_required:{sc}"))),
                        );
                    }
                }
            }
            parts.extensions.insert(user);
        }
        Err(err) => return err.into_response(),
    };
    let request = Request::from_parts(parts, body);
    next.run(request).await
}

pub async fn me(Extension(auth): Extension<AuthUser>) -> Json<Value> {
    Json(json!({
        "userId": auth.user_id,
        "keyId": auth.api_key_id,
        "keyName": auth.api_key_name,
        "isAdmin": auth.is_admin,
        "scopes": auth.scopes,
        "allowedModels": auth.allowed_models,
        "allowedCidrs": auth.allowed_cidrs,
        "workspaceId": auth.workspace_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_and_ip_matching_handles_ipv4_ipv6_and_invalid_entries() {
        assert_eq!(
            parse_cidr_or_ip("10.0.0.1").unwrap().to_string(),
            "10.0.0.1/32"
        );
        assert_eq!(parse_cidr_or_ip("::1").unwrap().to_string(), "::1/128");
        assert_eq!(
            parse_cidr_or_ip("2001:db8::/32").unwrap().to_string(),
            "2001:db8::/32"
        );
        assert!(parse_cidr_or_ip("not-an-ip").is_none());
        assert!(parse_cidr_or_ip("").is_none());

        assert!(ip_allowed("127.0.0.1", &[]));
        let cidrs = vec!["10.0.0.0/8".to_string(), "invalid".to_string()];
        assert!(ip_allowed("10.1.2.3", &cidrs));
        assert!(!ip_allowed("192.168.1.1", &cidrs));
        assert!(!ip_allowed("garbage", &cidrs));
        assert!(ip_allowed("2001:db8::5", &["2001:db8::/32".to_string()]));
        assert!(ip_allowed("::1", &["::1/128".to_string()]));
        assert!(!ip_allowed("::2", &["::1/128".to_string()]));
    }

    #[test]
    fn required_scope_maps_canonical_paths() {
        assert_eq!(required_scope(&Method::GET, "/api/v1/me"), None);
        assert_eq!(
            required_scope(&Method::GET, "/openai/v1/models"),
            Some("models:read")
        );
        assert_eq!(
            required_scope(&Method::GET, "/openai/v1/models/foo"),
            Some("models:read")
        );
        assert_eq!(
            required_scope(&Method::POST, "/openai/v1/chat/completions"),
            Some("chat:write")
        );
        assert_eq!(
            required_scope(&Method::POST, "/openai/v1/audio/speech"),
            Some("chat:write")
        );
        assert_eq!(
            required_scope(&Method::POST, "/api/v1/tools/web_search"),
            Some("tools:execute")
        );
        assert_eq!(
            required_scope(&Method::GET, "/api/v1/mcp/servers"),
            Some("tools:execute")
        );
        assert_eq!(
            required_scope(&Method::PUT, "/openai/v1/keys/k1/policy"),
            Some("keys:manage")
        );
        assert_eq!(
            required_scope(&Method::GET, "/api/v1/workspaces/ws1"),
            Some("keys:manage")
        );
        assert_eq!(
            required_scope(&Method::GET, "/api/v1/admin/traces/t1"),
            Some("admin:read")
        );
        assert_eq!(
            required_scope(&Method::GET, "/api/v1/chats"),
            Some("chat:write")
        );
        assert_eq!(
            required_scope(&Method::GET, "/openai/v1/assistants"),
            Some("chat:write")
        );
    }
}
