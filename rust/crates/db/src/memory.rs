//! In-memory storage adapter for unit tests.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use sha2::Digest;
use tokio::sync::RwLock;

use crate::error::StorageError;
use crate::storage::{
    ApiKeyRecord, ApiKeySummary, MAX_ACTIVE_KEYS_PER_USER, MAX_WEBUI_CHATS_RETURNED,
    MAX_WEBUI_DOCUMENTS_PER_USER, ShareRow, Storage, WebuiChatRow, WebuiChatWrite, WebuiDocRow,
};

#[derive(Debug)]
struct StoredKeyMeta {
    user_id: String,
    summary: ApiKeySummary,
    key_hash: String,
}

#[derive(Debug, Default)]
struct WebuiMemoryData {
    chats: HashMap<(String, String), WebuiChatRow>,
    shares: HashMap<String, ShareRow>,
    share_token_hashes: HashMap<String, String>,
    docs: HashMap<String, WebuiDocRow>,
}

/// In-memory implementation of the storage seam.
#[derive(Debug, Clone, Default)]
pub struct MemoryStorage {
    healthy: Arc<RwLock<bool>>,
    api_keys: Arc<RwLock<HashMap<String, ApiKeyRecord>>>,
    by_hash: Arc<RwLock<HashMap<String, ApiKeyRecord>>>,
    key_meta: Arc<RwLock<HashMap<String, StoredKeyMeta>>>,
    webui: Arc<RwLock<WebuiMemoryData>>,
}

impl MemoryStorage {
    /// Create a new, initially healthy in-memory store.
    pub fn new() -> Self {
        Self {
            healthy: Arc::new(RwLock::new(true)),
            api_keys: Arc::new(RwLock::new(HashMap::new())),
            by_hash: Arc::new(RwLock::new(HashMap::new())),
            key_meta: Arc::new(RwLock::new(HashMap::new())),
            webui: Arc::new(RwLock::new(WebuiMemoryData::default())),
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

    async fn sync_webui_chats(
        &self,
        user_id: &str,
        deleted_ids: &[String],
        items: Vec<WebuiChatWrite>,
    ) -> Result<Vec<WebuiChatRow>, StorageError> {
        let mut data = self.webui.write().await;
        for id in deleted_ids {
            data.chats.remove(&(user_id.to_string(), id.clone()));
        }
        for item in items {
            let key = (user_id.to_string(), item.id.clone());
            let replace = match data.chats.get(&key) {
                Some(existing) => item.updated_at > existing.updated_at,
                None => true,
            };
            if replace {
                data.chats.insert(
                    key,
                    WebuiChatRow {
                        id: item.id,
                        updated_at: item.updated_at,
                        payload_json: item.payload_json,
                    },
                );
            }
        }
        let mut rows: Vec<WebuiChatRow> = data
            .chats
            .iter()
            .filter(|((uid, _), _)| uid == user_id)
            .map(|(_, row)| row.clone())
            .collect();
        rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        rows.truncate(MAX_WEBUI_CHATS_RETURNED);
        Ok(rows)
    }

    async fn delete_webui_chat(&self, user_id: &str, id: &str) -> Result<bool, StorageError> {
        let mut data = self.webui.write().await;
        Ok(data
            .chats
            .remove(&(user_id.to_string(), id.to_string()))
            .is_some())
    }

    async fn insert_share(
        &self,
        user_id: &str,
        id: &str,
        token_hash: &str,
        title: &str,
        payload_json: &str,
        created_at_ms: i64,
    ) -> Result<(), StorageError> {
        let mut data = self.webui.write().await;
        if data.shares.contains_key(id) || data.share_token_hashes.contains_key(token_hash) {
            return Err(StorageError::Conflict(
                "duplicate share id or token hash".to_string(),
            ));
        }
        data.share_token_hashes
            .insert(token_hash.to_string(), id.to_string());
        data.shares.insert(
            id.to_string(),
            ShareRow {
                id: id.to_string(),
                user_id: user_id.to_string(),
                title: title.to_string(),
                payload_json: payload_json.to_string(),
                created_at: created_at_ms,
                is_active: true,
            },
        );
        Ok(())
    }

    async fn get_active_share_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<ShareRow>, StorageError> {
        let data = self.webui.read().await;
        Ok(data
            .share_token_hashes
            .get(token_hash)
            .and_then(|id| data.shares.get(id))
            .filter(|s| s.is_active)
            .cloned())
    }

    async fn list_shares(&self, user_id: &str) -> Result<Vec<ShareRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<ShareRow> = data
            .shares
            .values()
            .filter(|s| s.user_id == user_id)
            .cloned()
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        out.truncate(100);
        Ok(out)
    }

    async fn revoke_share(&self, user_id: &str, id: &str) -> Result<bool, StorageError> {
        let mut data = self.webui.write().await;
        match data.shares.get_mut(id).filter(|s| s.user_id == user_id) {
            Some(row) => {
                row.is_active = false;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn insert_webui_document(&self, doc: WebuiDocRow) -> Result<(), StorageError> {
        let mut data = self.webui.write().await;
        if data.docs.contains_key(&doc.id) {
            return Err(StorageError::Conflict("duplicate document id".to_string()));
        }
        let count = data
            .docs
            .values()
            .filter(|d| d.user_id == doc.user_id)
            .count();
        if count >= MAX_WEBUI_DOCUMENTS_PER_USER {
            return Err(StorageError::Conflict(
                "Document limit reached (100). Delete unused documents first.".to_string(),
            ));
        }
        data.docs.insert(doc.id.clone(), doc);
        Ok(())
    }

    async fn list_webui_documents(&self, user_id: &str) -> Result<Vec<WebuiDocRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<WebuiDocRow> = data
            .docs
            .values()
            .filter(|d| d.user_id == user_id)
            .cloned()
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        out.truncate(MAX_WEBUI_DOCUMENTS_PER_USER);
        Ok(out)
    }

    async fn get_webui_documents(
        &self,
        user_id: &str,
        ids: &[String],
    ) -> Result<Vec<WebuiDocRow>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let data = self.webui.read().await;
        let mut out: Vec<WebuiDocRow> = data
            .docs
            .values()
            .filter(|d| d.user_id == user_id && ids.iter().any(|id| id == &d.id))
            .cloned()
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        Ok(out)
    }

    async fn delete_webui_document(&self, user_id: &str, id: &str) -> Result<bool, StorageError> {
        let mut data = self.webui.write().await;
        let owned = data.docs.get(id).is_some_and(|d| d.user_id == user_id);
        if !owned {
            return Ok(false);
        }
        data.docs.remove(id);
        Ok(true)
    }
}
