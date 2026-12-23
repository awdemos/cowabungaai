//! Storage seam for CowabungaAI persistence.

use async_trait::async_trait;

use crate::error::StorageError;

/// A validated API key record.
#[derive(Debug, Clone)]
pub struct ApiKeyRecord {
    pub id: String,
    pub user_id: String,
    pub name: String,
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
}
