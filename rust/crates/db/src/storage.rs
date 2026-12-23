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
}
