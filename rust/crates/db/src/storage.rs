//! Storage seam for CowabungaAI persistence.

use async_trait::async_trait;

use crate::error::StorageError;

/// A validated API key record.
#[derive(Debug, Clone)]
pub struct ApiKeyRecord {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub scopes: Vec<String>,
    pub allowed_models: Vec<String>,
    pub allowed_cidrs: Vec<String>,
    pub workspace_id: Option<String>,
}

/// Maximum number of simultaneously active API keys per user account.
pub const MAX_ACTIVE_KEYS_PER_USER: usize = 50;

/// Metadata for an API key (never includes the key hash or plaintext secret).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiKeySummary {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub is_active: bool,
    pub scopes: Vec<String>,
    pub allowed_models: Vec<String>,
    pub allowed_cidrs: Vec<String>,
    pub workspace_id: Option<String>,
}

pub const MAX_WEBUI_CHATS_RETURNED: usize = 500;
pub const MAX_WEBUI_DOCUMENTS_PER_USER: usize = 100;

/// A WebUI chat payload to merge with last-write-wins semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebuiChatWrite {
    pub id: String,
    pub updated_at: i64,
    pub payload_json: String,
}

/// A stored WebUI chat row scoped to one owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebuiChatRow {
    pub id: String,
    pub updated_at: i64,
    pub payload_json: String,
}

/// A WebUI share row. Never contains the plaintext share token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRow {
    pub id: String,
    pub user_id: String,
    pub title: String,
    pub payload_json: String,
    pub created_at: i64,
    pub is_active: bool,
    pub live: bool,
    pub thread_id: Option<String>,
}

/// A WebUI key-value row scoped to `(user_id, kind)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebuiKvRow {
    pub user_id: String,
    pub kind: String,
    pub id: String,
    pub updated_at: i64,
    pub payload_json: String,
}

/// A public comment on a shared thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebuiCommentRow {
    pub id: String,
    pub share_id: String,
    pub author: String,
    pub body: String,
    pub created_at: i64,
}

/// Daily token/request usage totals for one API key on one UTC day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiUsageRow {
    pub key_id: String,
    pub day: String,
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

/// Daily quota limits for an API key (0 means unlimited).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyQuotaRow {
    pub key_id: String,
    pub daily_requests: i64,
    pub daily_tokens: i64,
}

/// A WebUI RAG document row with its serialized chunk array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebuiDocRow {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub chunks_json: String,
    pub chunk_count: i64,
    pub size_bytes: i64,
    pub created_at: i64,
}

/// Maximum number of persisted WebUI sessions kept per user account.
pub const MAX_WEBUI_SESSIONS_PER_USER: usize = 500;

/// A persisted WebUI session row keyed by the session token hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebuiSessionRow {
    pub token_hash: String,
    pub user_id: String,
    pub api_key: String,
    pub api_key_id: String,
    pub revoke_on_logout: bool,
    pub expires_at: i64,
    pub created_at: i64,
}

/// Optional access restrictions attached to an API key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyPolicy {
    pub scopes: Vec<String>,
    pub allowed_models: Vec<String>,
    pub allowed_cidrs: Vec<String>,
    pub workspace_id: Option<String>,
}

/// A registered WebAuthn/passkey credential owned by a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebauthnCredentialRow {
    pub cred_id: String,
    pub user_id: String,
    pub label: String,
    pub passkey_json: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

/// A workspace row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRow {
    pub id: String,
    pub name: String,
    pub owner_user_id: String,
    pub created_at: i64,
}

/// A workspace membership row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceMemberRow {
    pub user_id: String,
    pub role: String,
    pub created_at: i64,
}

/// A persisted API run row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiRunRow {
    pub run_id: String,
    pub user_id: String,
    pub thread_id: Option<String>,
    pub model: String,
    pub status: String,
    pub response_json: Option<String>,
    pub error: Option<String>,
    pub last_seq: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub completed_at: Option<i64>,
}

/// One request metric sample. Timestamps are epoch milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiRequestMetricRow {
    pub trace_id: String,
    pub span_id: String,
    pub user_id: String,
    pub key_id: String,
    pub model: String,
    pub backend: String,
    pub stream: bool,
    pub status_code: i64,
    pub ttft_ms: Option<f64>,
    pub total_ms: f64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub tokens_per_sec: Option<f64>,
    pub cost_usd: f64,
    pub queue_ms: Option<f64>,
    pub route_reason: String,
    pub created_at: i64,
}

fn unsupported(name: &str) -> StorageError {
    StorageError::Database(format!("{name} not supported by storage backend"))
}

pub(crate) fn valid_webui_token_hash(s: &str) -> bool {
    (32..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn valid_webui_user_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 120
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
}

pub(crate) fn clean_email_or_synthetic(user_id: &str, email: Option<&str>) -> String {
    if let Some(trimmed) = email.map(str::trim) {
        if !trimmed.is_empty()
            && trimmed.len() <= 254
            && trimmed.contains('@')
            && !trimmed.chars().any(char::is_control)
        {
            return trimmed.to_string();
        }
    }
    format!("{user_id}@users.cowabunga.local")
}

pub(crate) fn non_control_len(s: &str, min: usize, max: usize) -> bool {
    let n = s.chars().count();
    (min..=max).contains(&n) && !s.chars().any(char::is_control)
}

pub(crate) fn ascii_id_chars(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub(crate) fn validate_key_policy(policy: &KeyPolicy) -> Result<(), StorageError> {
    let items_ok =
        |items: &[String]| items.len() <= 64 && items.iter().all(|s| non_control_len(s, 1, 128));
    let workspace_ok = policy
        .workspace_id
        .as_deref()
        .is_none_or(|id| ascii_id_chars(id, 1, 64));
    if items_ok(&policy.scopes)
        && items_ok(&policy.allowed_models)
        && items_ok(&policy.allowed_cidrs)
        && workspace_ok
    {
        Ok(())
    } else {
        Err(StorageError::Conflict("invalid key policy".to_string()))
    }
}

pub(crate) fn encode_policy_list(items: &[String]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('"');
        for ch in item.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                _ if (ch as u32) < 0x20 => {
                    let code = ch as u8;
                    out.push_str("\\u00");
                    out.push(HEX[((code >> 4) & 0x0f) as usize] as char);
                    out.push(HEX[(code & 0x0f) as usize] as char);
                }
                _ => out.push(ch),
            }
        }
        out.push('"');
    }
    out.push(']');
    Some(out)
}

pub(crate) fn decode_policy_list(raw: Option<String>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    if raw.is_empty() {
        return Vec::new();
    }
    let items = match parse_json_string_array(&raw) {
        Some(items) => items,
        None => raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    };
    items
        .into_iter()
        .filter(|s| s.chars().count() <= 128 && !s.chars().any(char::is_control))
        .collect()
}

pub(crate) fn validate_workspace_new(
    id: &str,
    name: &str,
    owner_user_id: &str,
) -> Result<String, StorageError> {
    let trimmed_name = name.trim();
    if ascii_id_chars(id, 3, 64)
        && non_control_len(trimmed_name, 1, 80)
        && !name.chars().any(char::is_control)
        && valid_webui_user_id(owner_user_id)
    {
        Ok(trimmed_name.to_string())
    } else {
        Err(StorageError::Conflict("invalid workspace".to_string()))
    }
}

pub(crate) fn validate_workspace_member_args(
    role: &str,
    user_id: &str,
) -> Result<(), StorageError> {
    if matches!(role, "member" | "admin") && valid_webui_user_id(user_id) {
        Ok(())
    } else {
        Err(StorageError::Conflict(
            "invalid workspace member".to_string(),
        ))
    }
}

pub(crate) fn validate_webauthn_row(row: &WebauthnCredentialRow) -> Result<(), StorageError> {
    let cred_ok = (8..=256).contains(&row.cred_id.len())
        && row
            .cred_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'=' | b'+' | b'-' | b'/'));
    let passkey_ok =
        (20..=65_536).contains(&row.passkey_json.len()) && is_json_object(&row.passkey_json);
    if cred_ok
        && valid_webui_user_id(&row.user_id)
        && row.label.chars().count() <= 80
        && !row.label.chars().any(char::is_control)
        && passkey_ok
    {
        Ok(())
    } else {
        Err(StorageError::Conflict(
            "invalid passkey credential".to_string(),
        ))
    }
}

pub(crate) fn validate_api_run_row(row: &ApiRunRow) -> Result<(), StorageError> {
    let response_ok = row
        .response_json
        .as_deref()
        .is_none_or(|json| json.len() <= 16 * 1024 * 1024 && is_valid_json(json));
    let error_ok = row
        .error
        .as_deref()
        .is_none_or(|err| err.chars().count() <= 4096);
    if ascii_id_chars(&row.run_id, 6, 80)
        && valid_webui_user_id(&row.user_id)
        && non_control_len(&row.model, 1, 200)
        && matches!(
            row.status.as_str(),
            "running" | "completed" | "error" | "cancelled"
        )
        && response_ok
        && error_ok
        && row.last_seq >= 0
    {
        Ok(())
    } else {
        Err(StorageError::Conflict("invalid api run".to_string()))
    }
}

pub(crate) fn normalize_api_metric_row(
    mut row: ApiRequestMetricRow,
) -> Result<ApiRequestMetricRow, StorageError> {
    let opt_nonneg = |v: Option<f64>| v.is_none_or(|x| x.is_finite() && x >= 0.0);
    if row.trace_id.len() == 32
        && row.trace_id.bytes().all(|b| b.is_ascii_hexdigit())
        && row.span_id.len() == 16
        && row.span_id.bytes().all(|b| b.is_ascii_hexdigit())
        && non_control_len(&row.user_id, 1, 120)
        && non_control_len(&row.key_id, 1, 80)
        && non_control_len(&row.model, 1, 200)
        && row.total_ms.is_finite()
        && row.total_ms >= 0.0
        && row.cost_usd.is_finite()
        && row.cost_usd >= 0.0
        && opt_nonneg(row.ttft_ms)
        && opt_nonneg(row.tokens_per_sec)
        && opt_nonneg(row.queue_ms)
    {
        row.trace_id = row.trace_id.to_ascii_lowercase();
        row.span_id = row.span_id.to_ascii_lowercase();
        Ok(row)
    } else {
        Err(StorageError::Conflict(
            "invalid api request metric".to_string(),
        ))
    }
}

struct JsonReader<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl JsonReader<'_> {
    fn skip_ws(&mut self) {
        while let Some(b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_bytes(&mut self, lit: &[u8]) -> Result<(), ()> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(())
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, ()> {
        let slice = self.bytes.get(self.pos..self.pos + 4).ok_or(())?;
        let mut val: u16 = 0;
        for b in slice {
            let digit = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return Err(()),
            };
            val = val * 16 + digit as u16;
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_string(&mut self) -> Result<String, ()> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(());
        }
        self.pos += 1;
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return String::from_utf8(out).map_err(|_| ()),
                b if b < 0x20 => return Err(()),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos).ok_or(())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let first = self.parse_hex4()?;
                            let code_point = if (0xD800..=0xDBFF).contains(&first) {
                                self.expect_bytes(b"\\u")?;
                                let second = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&second) {
                                    return Err(());
                                }
                                0x10000
                                    + (((first as u32 - 0xD800) << 10) | (second as u32 - 0xDC00))
                            } else if (0xDC00..=0xDFFF).contains(&first) {
                                return Err(());
                            } else {
                                first as u32
                            };
                            let ch = char::from_u32(code_point).ok_or(())?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err(()),
                    }
                }
                _ => out.push(b),
            }
        }
        Err(())
    }

    fn parse_number(&mut self) -> Result<(), ()> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        match self.bytes.get(self.pos) {
            Some(b'0') => {
                self.pos += 1;
                if self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                    return Err(());
                }
            }
            Some(b'1'..=b'9') => {
                while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                    self.pos += 1;
                }
            }
            _ => return Err(()),
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(());
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(());
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())?;
        let value: f64 = text.parse().map_err(|_| ())?;
        if !value.is_finite() {
            return Err(());
        }
        Ok(())
    }

    fn parse_value(&mut self) -> Result<(), ()> {
        self.skip_ws();
        match self.bytes.get(self.pos).copied() {
            Some(b'{') => {
                self.pos += 1;
                self.depth += 1;
                if self.depth > 128 {
                    return Err(());
                }
                self.skip_ws();
                if self.bytes.get(self.pos) == Some(&b'}') {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    self.parse_string()?;
                    self.skip_ws();
                    self.expect_bytes(b":")?;
                    self.parse_value()?;
                    self.skip_ws();
                    match self.bytes.get(self.pos) {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            self.depth -= 1;
                            return Ok(());
                        }
                        _ => return Err(()),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.depth += 1;
                if self.depth > 128 {
                    return Err(());
                }
                self.skip_ws();
                if self.bytes.get(self.pos) == Some(&b']') {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(());
                }
                loop {
                    self.parse_value()?;
                    self.skip_ws();
                    match self.bytes.get(self.pos) {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            self.depth -= 1;
                            return Ok(());
                        }
                        _ => return Err(()),
                    }
                }
            }
            Some(b'"') => self.parse_string().map(|_| ()),
            Some(b't') => self.expect_bytes(b"true"),
            Some(b'f') => self.expect_bytes(b"false"),
            Some(b'n') => self.expect_bytes(b"null"),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => Err(()),
        }
    }

    fn finish(mut self) -> Result<(), ()> {
        self.skip_ws();
        if self.pos == self.bytes.len() {
            Ok(())
        } else {
            Err(())
        }
    }
}

pub(crate) fn is_valid_json(s: &str) -> bool {
    let mut reader = JsonReader {
        bytes: s.as_bytes(),
        pos: 0,
        depth: 0,
    };
    reader.parse_value().is_ok() && reader.finish().is_ok()
}

fn is_json_object(s: &str) -> bool {
    let trimmed = s.trim_start_matches([' ', '\t', '\n', '\r']);
    if !trimmed.starts_with('{') {
        return false;
    }
    is_valid_json(s)
}

fn parse_json_string_array(s: &str) -> Option<Vec<String>> {
    let mut reader = JsonReader {
        bytes: s.as_bytes(),
        pos: 0,
        depth: 0,
    };
    reader.skip_ws();
    reader.expect_bytes(b"[").ok()?;
    reader.skip_ws();
    let mut out = Vec::new();
    if reader.bytes.get(reader.pos) == Some(&b']') {
        reader.pos += 1;
        reader.finish().ok()?;
        return Some(out);
    }
    loop {
        reader.skip_ws();
        out.push(reader.parse_string().ok()?);
        reader.skip_ws();
        match reader.bytes.get(reader.pos) {
            Some(b',') => reader.pos += 1,
            Some(b']') => {
                reader.pos += 1;
                reader.finish().ok()?;
                return Some(out);
            }
            _ => return None,
        }
    }
}

/// Abstract storage seam for all CowabungaAI persistence operations.
#[async_trait]
pub trait Storage: Send + Sync {
    /// Verify connectivity and migration state.
    async fn health_check(&self) -> Result<(), StorageError>;

    /// Look up an active API key by its raw key string.
    async fn get_api_key(&self, key: &str) -> Result<ApiKeyRecord, StorageError>;

    /// Touch the `last_used_at` timestamp for an API key.
    async fn record_api_key_usage(&self, key_id: &str) -> Result<(), StorageError>;

    /// List API key metadata owned by `user_id` (newest first).
    async fn list_api_keys(&self, _user_id: &str) -> Result<Vec<ApiKeySummary>, StorageError> {
        Err(StorageError::Database(
            "list_api_keys not supported by storage backend".to_string(),
        ))
    }

    /// Insert a new active API key row for `user_id`, storing only `key_hash`.
    async fn insert_api_key(
        &self,
        _user_id: &str,
        _key_id: &str,
        _key_hash: &str,
        _name: &str,
    ) -> Result<(), StorageError> {
        Err(StorageError::Database(
            "insert_api_key not supported by storage backend".to_string(),
        ))
    }

    /// Deactivate an API key owned by `user_id`. Returns `NotFound` if absent.
    async fn revoke_api_key(&self, _user_id: &str, _key_id: &str) -> Result<(), StorageError> {
        Err(StorageError::Database(
            "revoke_api_key not supported by storage backend".to_string(),
        ))
    }

    /// LWW upsert of chat items without tombstone deletions.
    async fn upsert_webui_chats(
        &self,
        user_id: &str,
        items: Vec<WebuiChatWrite>,
    ) -> Result<Vec<WebuiChatRow>, StorageError> {
        self.sync_webui_chats(user_id, &[], items).await
    }

    /// Delete `deleted_ids` for `user_id`, then LWW upsert `items` in one transaction.
    async fn sync_webui_chats(
        &self,
        _user_id: &str,
        _deleted_ids: &[String],
        _items: Vec<WebuiChatWrite>,
    ) -> Result<Vec<WebuiChatRow>, StorageError> {
        Err(unsupported("sync_webui_chats"))
    }

    /// Delete one chat owned by `user_id`. Returns whether a row was deleted.
    async fn delete_webui_chat(&self, _user_id: &str, _id: &str) -> Result<bool, StorageError> {
        Err(unsupported("delete_webui_chat"))
    }

    /// Insert a share row storing only `token_hash`.
    #[allow(clippy::too_many_arguments)]
    async fn insert_share(
        &self,
        _user_id: &str,
        _id: &str,
        _token_hash: &str,
        _title: &str,
        _payload_json: &str,
        _created_at_ms: i64,
    ) -> Result<(), StorageError> {
        Err(unsupported("insert_share"))
    }

    /// Look up an active share by token hash (`None` if missing or revoked).
    async fn get_active_share_by_token_hash(
        &self,
        _token_hash: &str,
    ) -> Result<Option<ShareRow>, StorageError> {
        Err(unsupported("get_active_share_by_token_hash"))
    }

    /// List shares for `user_id`, newest first, capped at 100.
    async fn list_shares(&self, _user_id: &str) -> Result<Vec<ShareRow>, StorageError> {
        Err(unsupported("list_shares"))
    }

    /// Deactivate an owned share. Returns true if the owned row exists and is now inactive.
    async fn revoke_share(&self, _user_id: &str, _id: &str) -> Result<bool, StorageError> {
        Err(unsupported("revoke_share"))
    }

    /// Insert a document for `doc.user_id`, enforcing max 100 docs per user.
    async fn insert_webui_document(&self, _doc: WebuiDocRow) -> Result<(), StorageError> {
        Err(unsupported("insert_webui_document"))
    }

    /// List documents owned by `user_id` (up to 100).
    async fn list_webui_documents(&self, _user_id: &str) -> Result<Vec<WebuiDocRow>, StorageError> {
        Err(unsupported("list_webui_documents"))
    }

    /// Fetch owned documents matching `ids` (empty `ids` returns empty vec).
    async fn get_webui_documents(
        &self,
        _user_id: &str,
        _ids: &[String],
    ) -> Result<Vec<WebuiDocRow>, StorageError> {
        Err(unsupported("get_webui_documents"))
    }

    /// Delete an owned document. Returns whether a row was deleted.
    async fn delete_webui_document(&self, _user_id: &str, _id: &str) -> Result<bool, StorageError> {
        Err(unsupported("delete_webui_document"))
    }

    /// Upsert a KV row scoped to `(user_id, kind, id)`.
    async fn upsert_webui_kv(
        &self,
        _user_id: &str,
        _kind: &str,
        _id: &str,
        _payload_json: &str,
        _updated_at_ms: i64,
    ) -> Result<(), StorageError> {
        Err(unsupported("upsert_webui_kv"))
    }

    /// Fetch one KV row scoped to `(user_id, kind, id)`.
    async fn get_webui_kv(
        &self,
        _user_id: &str,
        _kind: &str,
        _id: &str,
    ) -> Result<Option<WebuiKvRow>, StorageError> {
        Err(unsupported("get_webui_kv"))
    }

    /// List KV rows for `(user_id, kind)` ordered by `updated_at` descending, up to 2000.
    async fn list_webui_kv(
        &self,
        _user_id: &str,
        _kind: &str,
    ) -> Result<Vec<WebuiKvRow>, StorageError> {
        Err(unsupported("list_webui_kv"))
    }

    /// Delete one KV row scoped to `(user_id, kind, id)`. Returns whether a row was deleted.
    async fn delete_webui_kv(
        &self,
        _user_id: &str,
        _kind: &str,
        _id: &str,
    ) -> Result<bool, StorageError> {
        Err(unsupported("delete_webui_kv"))
    }

    /// List KV rows across all users for `kind` ordered by `updated_at` ascending (internal only).
    async fn list_kv_by_kind_all_users(
        &self,
        _kind: &str,
        _limit: i64,
    ) -> Result<Vec<WebuiKvRow>, StorageError> {
        Err(unsupported("list_kv_by_kind_all_users"))
    }

    /// Save embeddings JSON for an owned document.
    async fn save_doc_embeddings(
        &self,
        _user_id: &str,
        _doc_id: &str,
        _embeddings_json: &str,
    ) -> Result<(), StorageError> {
        Err(unsupported("save_doc_embeddings"))
    }

    /// Fetch `(doc_id, embeddings_json)` pairs for owned documents in `doc_ids`.
    async fn get_doc_embeddings(
        &self,
        _user_id: &str,
        _doc_ids: &[String],
    ) -> Result<Vec<(String, String)>, StorageError> {
        Err(unsupported("get_doc_embeddings"))
    }

    /// Insert a share row including `live` and `thread_id` fields.
    #[allow(clippy::too_many_arguments)]
    async fn insert_share_full(
        &self,
        user_id: &str,
        id: &str,
        token_hash: &str,
        title: &str,
        payload_json: &str,
        created_at_ms: i64,
        _live: bool,
        _thread_id: Option<String>,
    ) -> Result<(), StorageError> {
        self.insert_share(user_id, id, token_hash, title, payload_json, created_at_ms)
            .await
    }

    /// Update `title` and `payload` of an active share owned by `user_id`.
    async fn update_share_payload(
        &self,
        _user_id: &str,
        _id: &str,
        _title: &str,
        _payload_json: &str,
    ) -> Result<bool, StorageError> {
        Err(unsupported("update_share_payload"))
    }

    /// Insert a comment on a share (max 500 per share).
    async fn insert_webui_comment(&self, _row: WebuiCommentRow) -> Result<(), StorageError> {
        Err(unsupported("insert_webui_comment"))
    }

    /// List comments for `share_id` ordered by `created_at` ascending (up to 500).
    async fn list_webui_comments(
        &self,
        _share_id: &str,
    ) -> Result<Vec<WebuiCommentRow>, StorageError> {
        Err(unsupported("list_webui_comments"))
    }

    /// Record one API request and its token usage for today (UTC).
    async fn record_api_usage_tokens(
        &self,
        _key_id: &str,
        _owner_user_id: &str,
        _prompt_tokens: i64,
        _completion_tokens: i64,
    ) -> Result<(), StorageError> {
        Err(unsupported("record_api_usage_tokens"))
    }

    /// List today's (UTC) usage rows for all keys owned by `owner_user_id`.
    async fn get_api_usage_today(
        &self,
        _owner_user_id: &str,
    ) -> Result<Vec<ApiUsageRow>, StorageError> {
        Err(unsupported("get_api_usage_today"))
    }

    /// Set daily quota for an API key owned by `owner_user_id`. Returns false if not owned.
    async fn set_api_key_quota(
        &self,
        _owner_user_id: &str,
        _key_id: &str,
        _daily_requests: i64,
        _daily_tokens: i64,
    ) -> Result<bool, StorageError> {
        Err(unsupported("set_api_key_quota"))
    }

    /// Fetch quota for an API key by `key_id`.
    async fn get_api_key_quota(&self, _key_id: &str) -> Result<Option<KeyQuotaRow>, StorageError> {
        Err(unsupported("get_api_key_quota"))
    }

    /// List quotas for all keys owned by `owner_user_id`.
    async fn list_api_key_quotas(
        &self,
        _owner_user_id: &str,
    ) -> Result<Vec<KeyQuotaRow>, StorageError> {
        Err(unsupported("list_api_key_quotas"))
    }

    /// Upsert a WebUI session, prune expired rows, and cap sessions per user at 500.
    async fn put_webui_session(
        &self,
        _row: WebuiSessionRow,
        _now_ms: i64,
    ) -> Result<(), StorageError> {
        Err(unsupported("put_webui_session"))
    }

    /// Look up a WebUI session by token hash, lazily deleting it if expired at `now_ms`.
    async fn get_webui_session(
        &self,
        _token_hash: &str,
        _now_ms: i64,
    ) -> Result<Option<WebuiSessionRow>, StorageError> {
        Err(unsupported("get_webui_session"))
    }

    /// Delete a WebUI session by token hash and return the removed row if present.
    async fn delete_webui_session(
        &self,
        _token_hash: &str,
    ) -> Result<Option<WebuiSessionRow>, StorageError> {
        Err(unsupported("delete_webui_session"))
    }

    /// Ensure a user row exists and grant admin when requested without demoting admins.
    async fn ensure_user(
        &self,
        _user_id: &str,
        _email: Option<&str>,
        _is_admin: bool,
    ) -> Result<(), StorageError> {
        Err(unsupported("ensure_user"))
    }

    /// Return whether `user_id` has `is_admin` set (false when missing).
    async fn is_admin_user(&self, _user_id: &str) -> Result<bool, StorageError> {
        Ok(false)
    }

    /// Insert an active API key with an explicit access policy.
    async fn insert_api_key_with_policy(
        &self,
        user_id: &str,
        key_id: &str,
        key_hash: &str,
        name: &str,
        _policy: &KeyPolicy,
    ) -> Result<(), StorageError> {
        self.insert_api_key(user_id, key_id, key_hash, name).await
    }

    /// Replace the policy on an API key owned by `user_id`.
    async fn update_api_key_policy(
        &self,
        _user_id: &str,
        _key_id: &str,
        _policy: &KeyPolicy,
    ) -> Result<bool, StorageError> {
        Err(unsupported("update_api_key_policy"))
    }

    /// Create a workspace and add its owner membership.
    async fn create_workspace(
        &self,
        _id: &str,
        _name: &str,
        _owner_user_id: &str,
        _now_ms: i64,
    ) -> Result<(), StorageError> {
        Err(unsupported("create_workspace"))
    }

    /// Fetch one workspace by id.
    async fn get_workspace(&self, _id: &str) -> Result<Option<WorkspaceRow>, StorageError> {
        Err(unsupported("get_workspace"))
    }

    /// List workspaces a user belongs to, ordered by name then id ascending.
    async fn list_user_workspaces(
        &self,
        _user_id: &str,
    ) -> Result<Vec<WorkspaceRow>, StorageError> {
        Err(unsupported("list_user_workspaces"))
    }

    /// Add or update a non-owner workspace member (`member` or `admin`).
    async fn add_workspace_member(
        &self,
        _workspace_id: &str,
        _user_id: &str,
        _role: &str,
        _now_ms: i64,
    ) -> Result<(), StorageError> {
        Err(unsupported("add_workspace_member"))
    }

    /// Remove a non-owner workspace member. Returns true when a row was removed.
    async fn remove_workspace_member(
        &self,
        _workspace_id: &str,
        _user_id: &str,
    ) -> Result<bool, StorageError> {
        Err(unsupported("remove_workspace_member"))
    }

    /// List workspace members with owner first, then user_id ascending.
    async fn list_workspace_members(
        &self,
        _workspace_id: &str,
    ) -> Result<Vec<WorkspaceMemberRow>, StorageError> {
        Err(unsupported("list_workspace_members"))
    }

    /// Return whether `user_id` is a member of `workspace_id`.
    async fn is_workspace_member(
        &self,
        _workspace_id: &str,
        _user_id: &str,
    ) -> Result<bool, StorageError> {
        Ok(false)
    }

    /// Delete a workspace owned by `owner_user_id` and clear key workspace bindings.
    async fn delete_workspace(
        &self,
        _workspace_id: &str,
        _owner_user_id: &str,
    ) -> Result<bool, StorageError> {
        Err(unsupported("delete_workspace"))
    }

    /// Insert or update a WebAuthn credential (max 20 per user).
    async fn upsert_webauthn_credential(
        &self,
        _row: WebauthnCredentialRow,
    ) -> Result<(), StorageError> {
        Err(unsupported("upsert_webauthn_credential"))
    }

    /// Fetch a WebAuthn credential by credential id.
    async fn get_webauthn_credential(
        &self,
        _cred_id: &str,
    ) -> Result<Option<WebauthnCredentialRow>, StorageError> {
        Err(unsupported("get_webauthn_credential"))
    }

    /// List WebAuthn credentials for a user ordered by created_at descending.
    async fn list_webauthn_credentials(
        &self,
        _user_id: &str,
    ) -> Result<Vec<WebauthnCredentialRow>, StorageError> {
        Err(unsupported("list_webauthn_credentials"))
    }

    /// Update credential JSON and last_used_at on successful authentication.
    async fn touch_webauthn_credential(
        &self,
        _cred_id: &str,
        _passkey_json: &str,
        _now_ms: i64,
    ) -> Result<(), StorageError> {
        Err(unsupported("touch_webauthn_credential"))
    }

    /// Delete a credential owned by `user_id`.
    async fn delete_webauthn_credential(
        &self,
        _user_id: &str,
        _cred_id: &str,
    ) -> Result<bool, StorageError> {
        Err(unsupported("delete_webauthn_credential"))
    }

    /// Insert or update an API run (owner and created_at immutable) and prune old runs.
    async fn upsert_api_run(&self, _row: ApiRunRow) -> Result<(), StorageError> {
        Err(unsupported("upsert_api_run"))
    }

    /// Fetch an API run scoped to `user_id`.
    async fn get_api_run(
        &self,
        _run_id: &str,
        _user_id: &str,
    ) -> Result<Option<ApiRunRow>, StorageError> {
        Err(unsupported("get_api_run"))
    }

    /// List recent API runs for `user_id` (limit clamped to 1..=100).
    async fn list_api_runs(
        &self,
        _user_id: &str,
        _limit: usize,
    ) -> Result<Vec<ApiRunRow>, StorageError> {
        Err(unsupported("list_api_runs"))
    }

    /// Insert one request metric and prune rows older than 30 days.
    async fn insert_api_request_metric(
        &self,
        _row: ApiRequestMetricRow,
    ) -> Result<(), StorageError> {
        Err(unsupported("insert_api_request_metric"))
    }

    /// List metrics since `since_ms` newest first (limit clamped to 1..=20_000).
    async fn list_api_request_metrics(
        &self,
        _since_ms: i64,
        _limit: usize,
    ) -> Result<Vec<ApiRequestMetricRow>, StorageError> {
        Err(unsupported("list_api_request_metrics"))
    }
}
