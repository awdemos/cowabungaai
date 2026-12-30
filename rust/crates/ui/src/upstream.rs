use base64::Engine;
use serde_json::{Value, json};

#[derive(Clone)]
pub struct UpstreamClient {
    pub http: reqwest::Client,
    pub api_base: String,
    pub api_key: String,
    pub turso_url: String,
    pub user_id: String,
}

fn trim_trailing_slash(s: &str) -> String {
    s.trim_end_matches('/').to_string()
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn read_secret_file(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_secret(
    env_val: Option<String>,
    file_env_val: Option<String>,
    default_file: &str,
    default: &str,
) -> String {
    if let Some(v) = env_val
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        return v;
    }
    if let Some(path) = file_env_val {
        if let Some(v) = read_secret_file(&path) {
            return v;
        }
    }
    if let Some(v) = read_secret_file(default_file) {
        return v;
    }
    default.to_string()
}

fn secret_from_env_or_file(key: &str, default_file: &str, default: &str) -> String {
    resolve_secret(
        std::env::var(key).ok(),
        std::env::var(format!("{key}_FILE")).ok(),
        default_file,
        default,
    )
}

impl UpstreamClient {
    pub fn from_env() -> Self {
        let api_base = trim_trailing_slash(&env_or("COWABUNGA_API_BASE_URL", "http://api:8080"));
        let api_key = secret_from_env_or_file("COWABUNGA_API_KEY", "/run/secrets/api_key", "");
        let turso_url = trim_trailing_slash(&env_or("TURSO_URL", "http://turso:8080"));
        let user_id = env_or("COWABUNGA_UI_USER_ID", "andrew");

        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(180))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            http,
            api_base,
            api_key,
            turso_url,
            user_id,
        }
    }

    fn session_jwt_header(&self) -> reqwest::header::HeaderValue {
        reqwest::header::HeaderValue::from_str(&format!("Bearer {}", self.session_jwt()))
            .unwrap_or(reqwest::header::HeaderValue::from_static("Bearer "))
    }

    pub async fn list_models(&self) -> Result<Vec<String>, String> {
        let url = format!("{}/openai/v1/models", self.api_base);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(&self.api_key)
            .send()
            .await
            .map_err(|e| format!("list_models request failed: {e}"))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("list_models read failed: {e}"))?;
        if status != 200 {
            let snippet: String = text.chars().take(300).collect();
            return Err(format!("list_models HTTP {status}: {snippet}"));
        }
        let val: Value = serde_json::from_str(&text)
            .map_err(|e| format!("list_models JSON parse failed: {e}"))?;
        let models = val
            .get("data")
            .and_then(|d| d.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.get("id").and_then(|v| v.as_str()))
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect::<Vec<String>>()
            })
            .unwrap_or_default();
        Ok(models)
    }

    pub async fn chat_nonstream(&self, body: Value) -> Result<(u16, String), String> {
        let url = format!("{}/openai/v1/chat/completions", self.api_base);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("chat request failed: {e}"))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("chat read failed: {e}"))?;
        Ok((status, text))
    }

    pub async fn chat_stream(&self, body: Value) -> Result<reqwest::Response, String> {
        let url = format!("{}/openai/v1/chat/completions", self.api_base);
        self.http
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("chat stream request failed: {e}"))
    }

    pub async fn embeddings(&self, body: Value) -> Result<(u16, String), String> {
        let url = format!("{}/openai/v1/embeddings", self.api_base);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("embeddings request failed: {e}"))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("embeddings read failed: {e}"))?;
        Ok((status, text))
    }

    pub fn session_jwt(&self) -> String {
        let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let header = engine.encode(r#"{"alg":"none","typ":"JWT"}"#);
        let exp = chrono::Utc::now().timestamp() + 3600;
        let payload = engine.encode(
            json!({
                "sub": self.user_id,
                "exp": exp,
            })
            .to_string(),
        );
        let sig = engine.encode("local");
        format!("{header}.{payload}.{sig}")
    }

    pub async fn create_api_key(&self, name: String, expires_days: i64) -> Result<Value, String> {
        let url = format!("{}/cowabunga/v1/auth/api-keys", self.api_base);
        let expires_at = chrono::Utc::now().timestamp() + expires_days * 86400;
        let resp = self
            .http
            .post(&url)
            .header(reqwest::header::AUTHORIZATION, self.session_jwt_header())
            .json(&json!({
                "name": name,
                "expires_at": expires_at,
            }))
            .send()
            .await
            .map_err(|e| format!("create_api_key request failed: {e}"))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("create_api_key read failed: {e}"))?;
        if status != 200 {
            let snippet: String = text.chars().take(300).collect();
            return Err(format!("create_api_key HTTP {status}: {snippet}"));
        }
        serde_json::from_str(&text).map_err(|e| format!("create_api_key JSON parse failed: {e}"))
    }

    pub async fn list_api_keys(&self) -> Result<Value, String> {
        let url = format!("{}/cowabunga/v1/auth/api-keys", self.api_base);
        let resp = self
            .http
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, self.session_jwt_header())
            .send()
            .await
            .map_err(|e| format!("list_api_keys request failed: {e}"))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("list_api_keys read failed: {e}"))?;
        if status != 200 {
            let snippet: String = text.chars().take(300).collect();
            return Err(format!("list_api_keys HTTP {status}: {snippet}"));
        }
        serde_json::from_str(&text).map_err(|e| format!("list_api_keys JSON parse failed: {e}"))
    }

    pub async fn revoke_api_key(&self, id: &str) -> Result<u16, String> {
        let url = format!("{}/cowabunga/v1/auth/api-keys/{id}", self.api_base);
        let resp = self
            .http
            .delete(&url)
            .header(reqwest::header::AUTHORIZATION, self.session_jwt_header())
            .send()
            .await
            .map_err(|e| format!("revoke_api_key request failed: {e}"))?;
        Ok(resp.status().as_u16())
    }

    pub async fn gpu_info(&self) -> String {
        let fut = tokio::process::Command::new("nvidia-smi")
            .args([
                "--query-gpu=name,memory.used,memory.free,utilization.gpu",
                "--format=csv,noheader",
            ])
            .output();
        let out = match tokio::time::timeout(std::time::Duration::from_secs(5), fut).await {
            Ok(Ok(out)) => out,
            _ => return "GPU status unavailable".to_string(),
        };
        if !out.status.success() {
            return "GPU status unavailable".to_string();
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let first_line = text.lines().next().unwrap_or("").trim();
        if first_line.is_empty() {
            return "GPU status unavailable".to_string();
        }
        let parts: Vec<&str> = first_line.splitn(4, ',').map(|p| p.trim()).collect();
        if parts.len() != 4 {
            let s: String = first_line.chars().take(120).collect();
            return s;
        }
        let mut line = format!(
            "{} | {}/{} MiB | {}",
            parts[0], parts[1], parts[2], parts[3]
        );
        if !line.ends_with('%') && parts[3].chars().all(|c| c.is_ascii_digit()) {
            line.push('%');
        }
        if line.chars().count() > 120 {
            line = line.chars().take(117).collect::<String>() + "...";
        }
        line
    }

    /// Execute SQL against Turso sqld `/v2/pipeline` and return the inner `result`
    /// object (`{"cols": [...], "rows": [[{"type":..,"value":..}, ...], ...]}`).
    pub async fn sqld_exec(&self, sql: &str, params: &[String]) -> Result<Value, String> {
        let mut stmt = json!({ "sql": sql });
        if !params.is_empty() {
            let args: Vec<Value> = params
                .iter()
                .map(|p| json!({ "type": "text", "value": p }))
                .collect();
            stmt["args"] = Value::Array(args);
        }
        let body = json!({ "requests": [{ "type": "execute", "stmt": stmt }] });
        let url = format!("{}/v2/pipeline", self.turso_url);
        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("sqld request failed: {e}"))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("sqld read failed: {e}"))?;
        if status != 200 {
            let snippet: String = text.chars().take(300).collect();
            return Err(format!("sqld HTTP {status}: {snippet}"));
        }
        let val: Value =
            serde_json::from_str(&text).map_err(|e| format!("sqld JSON parse failed: {e}"))?;
        let result = val
            .get("results")
            .and_then(|r| r.get(0))
            .ok_or_else(|| "sqld response missing results[0]".to_string())?;
        if result.get("type").and_then(|t| t.as_str()) == Some("error") {
            let msg = result
                .get("error")
                .map(|e| {
                    e.get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("unknown sqld error")
                        .to_string()
                })
                .unwrap_or_else(|| "unknown sqld error".to_string());
            return Err(format!("sqld error: {msg}"));
        }
        result
            .get("response")
            .and_then(|r| r.get("result"))
            .cloned()
            .ok_or_else(|| "sqld response missing results[0].response.result".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("cowabunga-ui-secret-{}-{tag}", std::process::id()))
    }

    #[test]
    fn resolve_secret_prefers_env_value() {
        let val = resolve_secret(
            Some("  from-env  ".to_string()),
            Some(temp_path("unused").to_string_lossy().to_string()),
            "/nonexistent",
            "fallback",
        );
        assert_eq!(val, "from-env");
    }

    #[test]
    fn resolve_secret_reads_env_file_then_default_file() {
        let env_file = temp_path("env-file");
        std::fs::write(&env_file, "from-env-file\n").unwrap();
        let default_file = temp_path("default-file");
        std::fs::write(&default_file, "from-default-file\n").unwrap();

        let a = resolve_secret(
            Some("".to_string()),
            Some(env_file.to_string_lossy().to_string()),
            &default_file.to_string_lossy(),
            "fallback",
        );
        assert_eq!(a, "from-env-file");

        std::fs::remove_file(&env_file).unwrap();
        let b = resolve_secret(
            None,
            Some(env_file.to_string_lossy().to_string()),
            &default_file.to_string_lossy(),
            "fallback",
        );
        assert_eq!(b, "from-default-file");
        std::fs::remove_file(&default_file).unwrap();
    }

    #[test]
    fn resolve_secret_falls_back_to_default_string() {
        let missing = temp_path("missing");
        let val = resolve_secret(
            None,
            Some(missing.to_string_lossy().to_string()),
            "/nonexistent/secret",
            "fallback-value",
        );
        assert_eq!(val, "fallback-value");
        assert_eq!(read_secret_file(&missing.to_string_lossy()), None);
    }
}
