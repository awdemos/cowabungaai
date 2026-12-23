//! In-memory storage adapter for unit tests.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use sha2::Digest;
use tokio::sync::RwLock;

use crate::error::StorageError;
use crate::storage::{ApiKeyRecord, ApiKeySummary, MAX_ACTIVE_KEYS_PER_USER, Storage};

#[derive(Debug)]
struct StoredKeyMeta {
    user_id: String,
    summary: ApiKeySummary,
    key_hash: String,
}

/// In-memory implementation of the storage seam.
#[derive(Debug, Clone, Default)]
pub struct MemoryStorage {
    healthy: Arc<RwLock<bool>>,
    api_keys: Arc<RwLock<HashMap<String, ApiKeyRecord>>>,
    by_hash: Arc<RwLock<HashMap<String, ApiKeyRecord>>>,
    key_meta: Arc<RwLock<HashMap<String, StoredKeyMeta>>>,
}

impl MemoryStorage {
    /// Create a new, initially healthy in-memory store.
    pub fn new() -> Self {
        Self {
            healthy: Arc::new(RwLock::new(true)),
            api_keys: Arc::new(RwLock::new(HashMap::new())),
            by_hash: Arc::new(RwLock::new(HashMap::new())),
            key_meta: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Mark the store as unhealthy.
    pub async fn fail(&self) {
        *self.healthy.write().await = false;
    }

    /// Mark the store as healthy.
    pub async fn recover(&self) {
        *self.healthy.write().await = true;
    }

    /// Register an API key for testing authentication.
    pub async fn add_api_key(&self, key: String, record: ApiKeyRecord) {
        let key_hash = hex::encode(sha2::Sha256::digest(key.as_bytes()));
        self.api_keys.write().await.insert(key, record.clone());
        self.by_hash
            .write()
            .await
            .insert(key_hash.clone(), record.clone());
        self.key_meta.write().await.insert(
            record.id.clone(),
            StoredKeyMeta {
                user_id: record.user_id.clone(),
                summary: ApiKeySummary {
                    id: record.id,
                    name: record.name,
                    created_at: "2026-01-01 00:00:00".to_string(),
                    last_used_at: None,
                    is_active: true,
                },
                key_hash,
            },
        );
    }
}

#[async_trait]
impl Storage for MemoryStorage {
    async fn health_check(&self) -> Result<(), StorageError> {
        if *self.healthy.read().await {
            Ok(())
        } else {
            Err(StorageError::Database(
                "in-memory store is unhealthy".to_string(),
            ))
        }
    }

    async fn get_api_key(&self, key: &str) -> Result<ApiKeyRecord, StorageError> {
        let raw_match = self.api_keys.read().await.get(key).cloned();
        let candidate = match raw_match {
            Some(rec) => Some(rec),
            None => {
                let hash = hex::encode(sha2::Sha256::digest(key.as_bytes()));
                self.by_hash.read().await.get(&hash).cloned()
            }
        };
        let Some(rec) = candidate else {
            return Err(StorageError::NotFound);
        };
        if self
            .key_meta
            .read()
            .await
            .get(&rec.id)
            .is_some_and(|m| !m.summary.is_active)
        {
            return Err(StorageError::NotFound);
        }
        Ok(rec)
    }

    async fn record_api_key_usage(&self, key_id: &str) -> Result<(), StorageError> {
        if let Some(entry) = self.key_meta.write().await.get_mut(key_id) {
            entry.summary.last_used_at = Some("2026-01-01 00:00:01".to_string());
        }
        Ok(())
    }

    async fn list_api_keys(&self, user_id: &str) -> Result<Vec<ApiKeySummary>, StorageError> {
        let mut out: Vec<ApiKeySummary> = self
            .key_meta
            .read()
            .await
            .values()
            .filter(|m| m.user_id == user_id)
            .map(|m| m.summary.clone())
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        Ok(out)
    }

    async fn insert_api_key(
        &self,
        user_id: &str,
        key_id: &str,
        key_hash: &str,
        name: &str,
    ) -> Result<(), StorageError> {
        let mut meta = self.key_meta.write().await;
        let active = meta
            .values()
            .filter(|m| m.user_id == user_id && m.summary.is_active)
            .count();
        if active >= MAX_ACTIVE_KEYS_PER_USER {
            return Err(StorageError::Conflict(
                "Active API key limit reached (50). Revoke unused keys first.".to_string(),
            ));
        }
        if meta.contains_key(key_id) || meta.values().any(|m| m.key_hash == key_hash) {
            return Err(StorageError::Conflict(
                "duplicate key id or hash".to_string(),
            ));
        }
        let rec = ApiKeyRecord {
            id: key_id.to_string(),
            user_id: user_id.to_string(),
            name: name.to_string(),
        };
        self.by_hash.write().await.insert(key_hash.to_string(), rec);
        meta.insert(
            key_id.to_string(),
            StoredKeyMeta {
                user_id: user_id.to_string(),
                summary: ApiKeySummary {
                    id: key_id.to_string(),
                    name: name.to_string(),
                    created_at: "2026-01-02 00:00:00".to_string(),
                    last_used_at: None,
                    is_active: true,
                },
                key_hash: key_hash.to_string(),
            },
        );
        Ok(())
    }

    async fn revoke_api_key(&self, user_id: &str, key_id: &str) -> Result<(), StorageError> {
        let mut meta = self.key_meta.write().await;
        let Some(entry) = meta.get_mut(key_id).filter(|m| m.user_id == user_id) else {
            return Err(StorageError::NotFound);
        };
        entry.summary.is_active = false;
        Ok(())
    }
}
