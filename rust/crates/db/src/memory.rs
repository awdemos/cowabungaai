//! In-memory storage adapter for unit tests.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use sha2::Digest;
use tokio::sync::RwLock;

use crate::error::StorageError;
use crate::storage::{
    ApiKeyRecord, ApiKeySummary, ApiRequestMetricRow, ApiRunRow, ApiUsageRow, KeyPolicy,
    KeyQuotaRow, MAX_ACTIVE_KEYS_PER_USER, MAX_WEBUI_CHATS_RETURNED, MAX_WEBUI_DOCUMENTS_PER_USER,
    MAX_WEBUI_SESSIONS_PER_USER, ShareRow, Storage, WebauthnCredentialRow, WebuiChatRow,
    WebuiChatWrite, WebuiCommentRow, WebuiDocRow, WebuiKvRow, WebuiSessionRow, WorkspaceMemberRow,
    WorkspaceRow, clean_email_or_synthetic, normalize_api_metric_row, valid_webui_token_hash,
    valid_webui_user_id, validate_api_run_row, validate_key_policy, validate_webauthn_row,
    validate_workspace_member_args, validate_workspace_new,
};

const MAX_KV_PAYLOAD_BYTES: usize = 4_000_000;
const MAX_KV_ROWS_PER_KIND: usize = 2000;
const MAX_EMBEDDINGS_BYTES: usize = 12_000_000;
const MAX_COMMENTS_PER_SHARE: usize = 500;

#[derive(Debug)]
struct StoredKeyMeta {
    user_id: String,
    summary: ApiKeySummary,
    key_hash: String,
}

#[derive(Debug)]
struct StoredUsage {
    owner_user_id: String,
    requests: i64,
    prompt_tokens: i64,
    completion_tokens: i64,
}

#[derive(Debug)]
struct StoredQuota {
    owner_user_id: String,
    daily_requests: i64,
    daily_tokens: i64,
}

#[derive(Debug, Default)]
struct WebuiMemoryData {
    chats: HashMap<(String, String), WebuiChatRow>,
    shares: HashMap<String, ShareRow>,
    share_token_hashes: HashMap<String, String>,
    docs: HashMap<String, WebuiDocRow>,
    kv: HashMap<(String, String, String), WebuiKvRow>,
    doc_embeddings: HashMap<(String, String), String>,
    comments: Vec<WebuiCommentRow>,
    usage_daily: HashMap<(String, String), StoredUsage>,
    quotas: HashMap<String, StoredQuota>,
    webui_sessions: HashMap<String, WebuiSessionRow>,
    users: HashMap<String, (String, bool)>,
    workspaces: HashMap<String, WorkspaceRow>,
    workspace_members: HashMap<(String, String), WorkspaceMemberRow>,
    webauthn_credentials: HashMap<String, WebauthnCredentialRow>,
    api_runs: HashMap<String, ApiRunRow>,
    api_metrics: Vec<ApiRequestMetricRow>,
}

fn apply_policy_to_record(rec: &mut ApiKeyRecord, policy: &KeyPolicy) {
    rec.scopes = policy.scopes.clone();
    rec.allowed_models = policy.allowed_models.clone();
    rec.allowed_cidrs = policy.allowed_cidrs.clone();
    rec.workspace_id = policy.workspace_id.clone();
}

fn today_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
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
                    scopes: record.scopes,
                    allowed_models: record.allowed_models,
                    allowed_cidrs: record.allowed_cidrs,
                    workspace_id: record.workspace_id,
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
        self.insert_api_key_with_policy(user_id, key_id, key_hash, name, &KeyPolicy::default())
            .await
    }

    async fn insert_api_key_with_policy(
        &self,
        user_id: &str,
        key_id: &str,
        key_hash: &str,
        name: &str,
        policy: &KeyPolicy,
    ) -> Result<(), StorageError> {
        validate_key_policy(policy)?;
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
            scopes: policy.scopes.clone(),
            allowed_models: policy.allowed_models.clone(),
            allowed_cidrs: policy.allowed_cidrs.clone(),
            workspace_id: policy.workspace_id.clone(),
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
                    scopes: policy.scopes.clone(),
                    allowed_models: policy.allowed_models.clone(),
                    allowed_cidrs: policy.allowed_cidrs.clone(),
                    workspace_id: policy.workspace_id.clone(),
                },
                key_hash: key_hash.to_string(),
            },
        );
        self.webui
            .write()
            .await
            .users
            .entry(user_id.to_string())
            .or_insert_with(|| (format!("{user_id}@api-keys.cowabungaai.local"), false));
        Ok(())
    }

    async fn update_api_key_policy(
        &self,
        user_id: &str,
        key_id: &str,
        policy: &KeyPolicy,
    ) -> Result<bool, StorageError> {
        validate_key_policy(policy)?;
        {
            let mut meta = self.key_meta.write().await;
            let Some(entry) = meta.get_mut(key_id).filter(|m| m.user_id == user_id) else {
                return Ok(false);
            };
            entry.summary.scopes = policy.scopes.clone();
            entry.summary.allowed_models = policy.allowed_models.clone();
            entry.summary.allowed_cidrs = policy.allowed_cidrs.clone();
            entry.summary.workspace_id = policy.workspace_id.clone();
        }
        for rec in self.by_hash.write().await.values_mut() {
            if rec.id == key_id && rec.user_id == user_id {
                apply_policy_to_record(rec, policy);
            }
        }
        for rec in self.api_keys.write().await.values_mut() {
            if rec.id == key_id && rec.user_id == user_id {
                apply_policy_to_record(rec, policy);
            }
        }
        Ok(true)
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

    #[allow(clippy::too_many_arguments)]
    async fn insert_share(
        &self,
        user_id: &str,
        id: &str,
        token_hash: &str,
        title: &str,
        payload_json: &str,
        created_at_ms: i64,
    ) -> Result<(), StorageError> {
        self.insert_share_full(
            user_id,
            id,
            token_hash,
            title,
            payload_json,
            created_at_ms,
            false,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_share_full(
        &self,
        user_id: &str,
        id: &str,
        token_hash: &str,
        title: &str,
        payload_json: &str,
        created_at_ms: i64,
        live: bool,
        thread_id: Option<String>,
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
                live,
                thread_id,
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
        data.doc_embeddings
            .remove(&(user_id.to_string(), id.to_string()));
        Ok(true)
    }

    async fn upsert_webui_kv(
        &self,
        user_id: &str,
        kind: &str,
        id: &str,
        payload_json: &str,
        updated_at_ms: i64,
    ) -> Result<(), StorageError> {
        if payload_json.len() > MAX_KV_PAYLOAD_BYTES {
            return Err(StorageError::Conflict("limit exceeded".to_string()));
        }
        let mut data = self.webui.write().await;
        let key = (user_id.to_string(), kind.to_string(), id.to_string());
        if !data.kv.contains_key(&key) {
            let count = data
                .kv
                .keys()
                .filter(|(uid, k, _)| uid == user_id && k == kind)
                .count();
            if count >= MAX_KV_ROWS_PER_KIND {
                return Err(StorageError::Conflict("item limit exceeded".to_string()));
            }
        }
        data.kv.insert(
            key,
            WebuiKvRow {
                user_id: user_id.to_string(),
                kind: kind.to_string(),
                id: id.to_string(),
                updated_at: updated_at_ms,
                payload_json: payload_json.to_string(),
            },
        );
        Ok(())
    }

    async fn get_webui_kv(
        &self,
        user_id: &str,
        kind: &str,
        id: &str,
    ) -> Result<Option<WebuiKvRow>, StorageError> {
        let data = self.webui.read().await;
        Ok(data
            .kv
            .get(&(user_id.to_string(), kind.to_string(), id.to_string()))
            .cloned())
    }

    async fn list_webui_kv(
        &self,
        user_id: &str,
        kind: &str,
    ) -> Result<Vec<WebuiKvRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<WebuiKvRow> = data
            .kv
            .values()
            .filter(|r| r.user_id == user_id && r.kind == kind)
            .cloned()
            .collect();
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        out.truncate(MAX_KV_ROWS_PER_KIND);
        Ok(out)
    }

    async fn delete_webui_kv(
        &self,
        user_id: &str,
        kind: &str,
        id: &str,
    ) -> Result<bool, StorageError> {
        let mut data = self.webui.write().await;
        Ok(data
            .kv
            .remove(&(user_id.to_string(), kind.to_string(), id.to_string()))
            .is_some())
    }

    async fn list_kv_by_kind_all_users(
        &self,
        kind: &str,
        limit: i64,
    ) -> Result<Vec<WebuiKvRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<WebuiKvRow> = data
            .kv
            .values()
            .filter(|r| r.kind == kind)
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            a.updated_at
                .cmp(&b.updated_at)
                .then(a.user_id.cmp(&b.user_id))
                .then(a.id.cmp(&b.id))
        });
        let limit = usize::try_from(limit.max(0)).unwrap_or(usize::MAX);
        out.truncate(limit);
        Ok(out)
    }

    async fn save_doc_embeddings(
        &self,
        user_id: &str,
        doc_id: &str,
        embeddings_json: &str,
    ) -> Result<(), StorageError> {
        if embeddings_json.len() > MAX_EMBEDDINGS_BYTES {
            return Err(StorageError::Conflict("limit exceeded".to_string()));
        }
        let mut data = self.webui.write().await;
        let owned = data.docs.get(doc_id).is_some_and(|d| d.user_id == user_id);
        if !owned {
            return Err(StorageError::NotFound);
        }
        data.doc_embeddings.insert(
            (user_id.to_string(), doc_id.to_string()),
            embeddings_json.to_string(),
        );
        Ok(())
    }

    async fn get_doc_embeddings(
        &self,
        user_id: &str,
        doc_ids: &[String],
    ) -> Result<Vec<(String, String)>, StorageError> {
        if doc_ids.is_empty() {
            return Ok(Vec::new());
        }
        let data = self.webui.read().await;
        let mut out = Vec::new();
        for id in doc_ids {
            if let Some(json) = data.doc_embeddings.get(&(user_id.to_string(), id.clone())) {
                out.push((id.clone(), json.clone()));
            }
        }
        Ok(out)
    }

    async fn update_share_payload(
        &self,
        user_id: &str,
        id: &str,
        title: &str,
        payload_json: &str,
    ) -> Result<bool, StorageError> {
        let mut data = self.webui.write().await;
        match data
            .shares
            .get_mut(id)
            .filter(|s| s.user_id == user_id && s.is_active)
        {
            Some(row) => {
                row.title = title.to_string();
                row.payload_json = payload_json.to_string();
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn insert_webui_comment(&self, row: WebuiCommentRow) -> Result<(), StorageError> {
        let mut data = self.webui.write().await;
        if data.comments.iter().any(|c| c.id == row.id) {
            return Err(StorageError::Conflict("duplicate comment id".to_string()));
        }
        let count = data
            .comments
            .iter()
            .filter(|c| c.share_id == row.share_id)
            .count();
        if count >= MAX_COMMENTS_PER_SHARE {
            return Err(StorageError::Conflict("limit exceeded".to_string()));
        }
        data.comments.push(row);
        Ok(())
    }

    async fn list_webui_comments(
        &self,
        share_id: &str,
    ) -> Result<Vec<WebuiCommentRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<WebuiCommentRow> = data
            .comments
            .iter()
            .filter(|c| c.share_id == share_id)
            .cloned()
            .collect();
        out.sort_by_key(|c| c.created_at);
        out.truncate(MAX_COMMENTS_PER_SHARE);
        Ok(out)
    }

    async fn record_api_usage_tokens(
        &self,
        key_id: &str,
        owner_user_id: &str,
        prompt_tokens: i64,
        completion_tokens: i64,
    ) -> Result<(), StorageError> {
        let day = today_utc();
        let mut data = self.webui.write().await;
        let entry = data
            .usage_daily
            .entry((key_id.to_string(), day))
            .or_insert_with(|| StoredUsage {
                owner_user_id: owner_user_id.to_string(),
                requests: 0,
                prompt_tokens: 0,
                completion_tokens: 0,
            });
        entry.requests += 1;
        entry.prompt_tokens += prompt_tokens.max(0);
        entry.completion_tokens += completion_tokens.max(0);
        Ok(())
    }

    async fn get_api_usage_today(
        &self,
        owner_user_id: &str,
    ) -> Result<Vec<ApiUsageRow>, StorageError> {
        let day = today_utc();
        let data = self.webui.read().await;
        let mut out: Vec<ApiUsageRow> = data
            .usage_daily
            .iter()
            .filter(|((_, d), u)| d == &day && u.owner_user_id == owner_user_id)
            .map(|((key_id, day), u)| ApiUsageRow {
                key_id: key_id.clone(),
                day: day.clone(),
                requests: u.requests,
                prompt_tokens: u.prompt_tokens,
                completion_tokens: u.completion_tokens,
            })
            .collect();
        out.sort_by(|a, b| a.key_id.cmp(&b.key_id));
        Ok(out)
    }

    async fn set_api_key_quota(
        &self,
        owner_user_id: &str,
        key_id: &str,
        daily_requests: i64,
        daily_tokens: i64,
    ) -> Result<bool, StorageError> {
        let owned = self
            .key_meta
            .read()
            .await
            .get(key_id)
            .is_some_and(|m| m.user_id == owner_user_id);
        if !owned {
            return Ok(false);
        }
        self.webui.write().await.quotas.insert(
            key_id.to_string(),
            StoredQuota {
                owner_user_id: owner_user_id.to_string(),
                daily_requests: daily_requests.max(0),
                daily_tokens: daily_tokens.max(0),
            },
        );
        Ok(true)
    }

    async fn get_api_key_quota(&self, key_id: &str) -> Result<Option<KeyQuotaRow>, StorageError> {
        let data = self.webui.read().await;
        Ok(data.quotas.get(key_id).map(|q| KeyQuotaRow {
            key_id: key_id.to_string(),
            daily_requests: q.daily_requests,
            daily_tokens: q.daily_tokens,
        }))
    }

    async fn list_api_key_quotas(
        &self,
        owner_user_id: &str,
    ) -> Result<Vec<KeyQuotaRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<KeyQuotaRow> = data
            .quotas
            .iter()
            .filter(|(_, q)| q.owner_user_id == owner_user_id)
            .map(|(k, q)| KeyQuotaRow {
                key_id: k.clone(),
                daily_requests: q.daily_requests,
                daily_tokens: q.daily_tokens,
            })
            .collect();
        out.sort_by(|a, b| a.key_id.cmp(&b.key_id));
        Ok(out)
    }

    async fn put_webui_session(
        &self,
        row: WebuiSessionRow,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        if !valid_webui_token_hash(&row.token_hash) {
            return Err(StorageError::Conflict("invalid token_hash".to_string()));
        }
        if row.expires_at <= now_ms {
            return Err(StorageError::Conflict(
                "session already expired".to_string(),
            ));
        }

        let mut data = self.webui.write().await;
        data.webui_sessions.retain(|_, r| r.expires_at > now_ms);
        data.webui_sessions
            .insert(row.token_hash.clone(), row.clone());

        let mut user_sessions: Vec<(String, i64)> = data
            .webui_sessions
            .iter()
            .filter(|(_, r)| r.user_id == row.user_id)
            .map(|(k, r)| (k.clone(), r.created_at))
            .collect();
        if user_sessions.len() > MAX_WEBUI_SESSIONS_PER_USER {
            user_sessions.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
            for (key, _) in user_sessions.into_iter().skip(MAX_WEBUI_SESSIONS_PER_USER) {
                data.webui_sessions.remove(&key);
            }
        }
        Ok(())
    }

    async fn get_webui_session(
        &self,
        token_hash: &str,
        now_ms: i64,
    ) -> Result<Option<WebuiSessionRow>, StorageError> {
        let mut data = self.webui.write().await;
        let expired = data
            .webui_sessions
            .get(token_hash)
            .is_some_and(|r| r.expires_at <= now_ms);
        if expired {
            data.webui_sessions.remove(token_hash);
            return Ok(None);
        }
        Ok(data.webui_sessions.get(token_hash).cloned())
    }

    async fn delete_webui_session(
        &self,
        token_hash: &str,
    ) -> Result<Option<WebuiSessionRow>, StorageError> {
        let mut data = self.webui.write().await;
        Ok(data.webui_sessions.remove(token_hash))
    }

    async fn ensure_user(
        &self,
        user_id: &str,
        email: Option<&str>,
        is_admin: bool,
    ) -> Result<(), StorageError> {
        if !valid_webui_user_id(user_id) {
            return Err(StorageError::Conflict("invalid user_id".to_string()));
        }
        let mut chosen_email = clean_email_or_synthetic(user_id, email);
        let mut data = self.webui.write().await;
        let email_taken = data
            .users
            .iter()
            .any(|(id, (existing_email, _))| id != user_id && existing_email == &chosen_email);
        if email_taken {
            chosen_email = format!("{user_id}@users.cowabunga.local");
        }
        data.users
            .entry(user_id.to_string())
            .and_modify(|existing| existing.1 = existing.1 || is_admin)
            .or_insert((chosen_email, is_admin));
        Ok(())
    }

    async fn is_admin_user(&self, user_id: &str) -> Result<bool, StorageError> {
        let data = self.webui.read().await;
        Ok(data.users.get(user_id).map(|u| u.1).unwrap_or(false))
    }

    async fn create_workspace(
        &self,
        id: &str,
        name: &str,
        owner_user_id: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let clean_name = validate_workspace_new(id, name, owner_user_id)?;
        let mut data = self.webui.write().await;
        if data.workspaces.contains_key(id) {
            return Err(StorageError::Conflict("workspace exists".to_string()));
        }
        data.workspaces.insert(
            id.to_string(),
            WorkspaceRow {
                id: id.to_string(),
                name: clean_name,
                owner_user_id: owner_user_id.to_string(),
                created_at: now_ms,
            },
        );
        data.workspace_members.insert(
            (id.to_string(), owner_user_id.to_string()),
            WorkspaceMemberRow {
                user_id: owner_user_id.to_string(),
                role: "owner".to_string(),
                created_at: now_ms,
            },
        );
        Ok(())
    }

    async fn get_workspace(&self, id: &str) -> Result<Option<WorkspaceRow>, StorageError> {
        Ok(self.webui.read().await.workspaces.get(id).cloned())
    }

    async fn list_user_workspaces(&self, user_id: &str) -> Result<Vec<WorkspaceRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<WorkspaceRow> = data
            .workspace_members
            .keys()
            .filter(|(_, uid)| uid == user_id)
            .filter_map(|(wid, _)| data.workspaces.get(wid).cloned())
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        Ok(out)
    }

    async fn add_workspace_member(
        &self,
        workspace_id: &str,
        user_id: &str,
        role: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        validate_workspace_member_args(role, user_id)?;
        let mut data = self.webui.write().await;
        if !data.workspaces.contains_key(workspace_id) {
            return Err(StorageError::NotFound);
        }
        data.workspace_members
            .entry((workspace_id.to_string(), user_id.to_string()))
            .and_modify(|m| {
                if m.role != "owner" {
                    m.role = role.to_string();
                }
            })
            .or_insert_with(|| WorkspaceMemberRow {
                user_id: user_id.to_string(),
                role: role.to_string(),
                created_at: now_ms,
            });
        Ok(())
    }

    async fn remove_workspace_member(
        &self,
        workspace_id: &str,
        user_id: &str,
    ) -> Result<bool, StorageError> {
        let mut data = self.webui.write().await;
        let key = (workspace_id.to_string(), user_id.to_string());
        let removable = data
            .workspace_members
            .get(&key)
            .is_some_and(|m| m.role != "owner");
        if removable {
            data.workspace_members.remove(&key);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn list_workspace_members(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<WorkspaceMemberRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<WorkspaceMemberRow> = data
            .workspace_members
            .iter()
            .filter(|((wid, _), _)| wid == workspace_id)
            .map(|(_, m)| m.clone())
            .collect();
        out.sort_by(|a, b| {
            let a_owner = (a.role == "owner") as u8;
            let b_owner = (b.role == "owner") as u8;
            b_owner.cmp(&a_owner).then(a.user_id.cmp(&b.user_id))
        });
        Ok(out)
    }

    async fn is_workspace_member(
        &self,
        workspace_id: &str,
        user_id: &str,
    ) -> Result<bool, StorageError> {
        let data = self.webui.read().await;
        Ok(data
            .workspace_members
            .contains_key(&(workspace_id.to_string(), user_id.to_string())))
    }

    async fn delete_workspace(
        &self,
        workspace_id: &str,
        owner_user_id: &str,
    ) -> Result<bool, StorageError> {
        {
            let mut data = self.webui.write().await;
            match data.workspaces.get(workspace_id) {
                Some(ws) if ws.owner_user_id == owner_user_id => {}
                _ => return Ok(false),
            }
            data.workspaces.remove(workspace_id);
            data.workspace_members
                .retain(|(wid, _), _| wid != workspace_id);
        }

        let mut meta = self.key_meta.write().await;
        for entry in meta.values_mut() {
            if entry.summary.workspace_id.as_deref() == Some(workspace_id) {
                entry.summary.workspace_id = None;
            }
        }
        drop(meta);
        for rec in self.by_hash.write().await.values_mut() {
            if rec.workspace_id.as_deref() == Some(workspace_id) {
                rec.workspace_id = None;
            }
        }
        for rec in self.api_keys.write().await.values_mut() {
            if rec.workspace_id.as_deref() == Some(workspace_id) {
                rec.workspace_id = None;
            }
        }
        Ok(true)
    }

    async fn upsert_webauthn_credential(
        &self,
        row: WebauthnCredentialRow,
    ) -> Result<(), StorageError> {
        validate_webauthn_row(&row)?;
        let mut data = self.webui.write().await;
        if let Some(existing) = data.webauthn_credentials.get(&row.cred_id).cloned() {
            if existing.user_id != row.user_id {
                return Err(StorageError::Conflict(
                    "credential already registered".to_string(),
                ));
            }
            let updated = WebauthnCredentialRow {
                cred_id: row.cred_id,
                user_id: row.user_id,
                label: row.label,
                passkey_json: row.passkey_json,
                created_at: existing.created_at,
                last_used_at: row.last_used_at.or(existing.last_used_at),
            };
            data.webauthn_credentials
                .insert(updated.cred_id.clone(), updated);
            return Ok(());
        }

        let count = data
            .webauthn_credentials
            .values()
            .filter(|r| r.user_id == row.user_id)
            .count();
        if count >= 20 {
            return Err(StorageError::Conflict(
                "Maximum 20 passkeys per user".to_string(),
            ));
        }
        data.webauthn_credentials.insert(row.cred_id.clone(), row);
        Ok(())
    }

    async fn get_webauthn_credential(
        &self,
        cred_id: &str,
    ) -> Result<Option<WebauthnCredentialRow>, StorageError> {
        Ok(self
            .webui
            .read()
            .await
            .webauthn_credentials
            .get(cred_id)
            .cloned())
    }

    async fn list_webauthn_credentials(
        &self,
        user_id: &str,
    ) -> Result<Vec<WebauthnCredentialRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<WebauthnCredentialRow> = data
            .webauthn_credentials
            .values()
            .filter(|r| r.user_id == user_id)
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then(a.cred_id.cmp(&b.cred_id))
        });
        Ok(out)
    }

    async fn touch_webauthn_credential(
        &self,
        cred_id: &str,
        passkey_json: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let mut data = self.webui.write().await;
        let Some(row) = data.webauthn_credentials.get_mut(cred_id) else {
            return Err(StorageError::NotFound);
        };
        row.passkey_json = passkey_json.to_string();
        row.last_used_at = Some(now_ms);
        Ok(())
    }

    async fn delete_webauthn_credential(
        &self,
        user_id: &str,
        cred_id: &str,
    ) -> Result<bool, StorageError> {
        let mut data = self.webui.write().await;
        let owned = data
            .webauthn_credentials
            .get(cred_id)
            .is_some_and(|r| r.user_id == user_id);
        if owned {
            data.webauthn_credentials.remove(cred_id);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn upsert_api_run(&self, row: ApiRunRow) -> Result<(), StorageError> {
        validate_api_run_row(&row)?;
        let mut data = self.webui.write().await;
        let stored = match data.api_runs.get(&row.run_id) {
            Some(existing) => ApiRunRow {
                user_id: existing.user_id.clone(),
                created_at: existing.created_at,
                ..row.clone()
            },
            None => row.clone(),
        };
        data.api_runs.insert(row.run_id.clone(), stored);

        let mut finished: Vec<(String, i64)> = data
            .api_runs
            .values()
            .filter(|r| r.user_id == row.user_id && r.status != "running")
            .map(|r| (r.run_id.clone(), r.updated_at))
            .collect();
        finished.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
        let keep: HashSet<String> = finished.into_iter().take(480).map(|(id, _)| id).collect();
        data.api_runs
            .retain(|id, r| r.user_id != row.user_id || r.status == "running" || keep.contains(id));
        Ok(())
    }

    async fn get_api_run(
        &self,
        run_id: &str,
        user_id: &str,
    ) -> Result<Option<ApiRunRow>, StorageError> {
        let data = self.webui.read().await;
        Ok(data
            .api_runs
            .get(run_id)
            .filter(|r| r.user_id == user_id)
            .cloned())
    }

    async fn list_api_runs(
        &self,
        user_id: &str,
        limit: usize,
    ) -> Result<Vec<ApiRunRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<ApiRunRow> = data
            .api_runs
            .values()
            .filter(|r| r.user_id == user_id)
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then(a.run_id.cmp(&b.run_id))
        });
        Ok(out.into_iter().take(limit.clamp(1, 100)).collect())
    }

    async fn insert_api_request_metric(
        &self,
        row: ApiRequestMetricRow,
    ) -> Result<(), StorageError> {
        let row = normalize_api_metric_row(row)?;
        let cutoff = row.created_at.saturating_sub(30 * 86_400_000);
        let mut data = self.webui.write().await;
        data.api_metrics.push(row);
        data.api_metrics.retain(|m| m.created_at >= cutoff);
        if data.api_metrics.len() > 50_000 {
            data.api_metrics
                .sort_by(|a, b| b.created_at.cmp(&a.created_at));
            data.api_metrics.truncate(50_000);
        }
        Ok(())
    }

    async fn list_api_request_metrics(
        &self,
        since_ms: i64,
        limit: usize,
    ) -> Result<Vec<ApiRequestMetricRow>, StorageError> {
        let data = self.webui.read().await;
        let mut out: Vec<ApiRequestMetricRow> = data
            .api_metrics
            .iter()
            .filter(|m| m.created_at >= since_ms)
            .cloned()
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(out.into_iter().take(limit.clamp(1, 20_000)).collect())
    }
}
