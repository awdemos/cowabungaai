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

fn unsupported(name: &str) -> StorageError {
    StorageError::Database(format!("{name} not supported by storage backend"))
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
}
