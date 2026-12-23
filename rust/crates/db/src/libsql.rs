//! Turso/libSQL adapter for the storage seam.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use libsql::{Builder, TransactionBehavior};
use sha2::Digest;

use crate::error::StorageError;
use crate::migrations::run_migrations;
use crate::storage::{
    ApiKeyRecord, ApiKeySummary, ApiRequestMetricRow, ApiRunRow, ApiUsageRow, KeyPolicy,
    KeyQuotaRow, MAX_ACTIVE_KEYS_PER_USER, MAX_WEBUI_CHATS_RETURNED, MAX_WEBUI_DOCUMENTS_PER_USER,
    ShareRow, Storage, WebauthnCredentialRow, WebuiChatRow, WebuiChatWrite, WebuiCommentRow,
    WebuiDocRow, WebuiKvRow, WebuiSessionRow, WorkspaceMemberRow, WorkspaceRow,
    clean_email_or_synthetic, decode_policy_list, encode_policy_list, normalize_api_metric_row,
    valid_webui_token_hash, valid_webui_user_id, validate_api_run_row, validate_key_policy,
    validate_webauthn_row, validate_workspace_member_args, validate_workspace_new,
};

/// Busy timeout applied to every local libSQL connection so concurrent
/// writers/migrators wait for locks instead of failing with `database is locked`.
pub const LOCAL_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const MAX_KV_PAYLOAD_BYTES: usize = 4_000_000;
const MAX_KV_ROWS_PER_KIND: i64 = 2000;
const MAX_EMBEDDINGS_BYTES: usize = 12_000_000;
const MAX_COMMENTS_PER_SHARE: i64 = 500;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Open a local libSQL connection with `busy_timeout` configured (`>= 5s`).
pub fn connect_local(db: &libsql::Database) -> Result<libsql::Connection, StorageError> {
    let conn = db.connect()?;
    conn.busy_timeout(LOCAL_BUSY_TIMEOUT)?;
    Ok(conn)
}

/// Configuration for connecting to a libSQL database.
#[derive(Debug, Clone)]
pub struct LibsqlConfig {
    /// libSQL connection URL. May be a local file path, `:memory:`, or a
    /// `libsql://` / `https://` remote URL.
    pub url: String,
    /// Auth token for remote libSQL servers.
    pub auth_token: Option<String>,
}

/// Turso/libSQL implementation of the storage seam.
#[derive(Debug, Clone)]
pub struct LibsqlStorage {
    db: Arc<libsql::Database>,
    local_path: PathBuf,
    is_remote: bool,
}

impl LibsqlStorage {
    /// Open a libSQL database from configuration and run migrations.
    pub async fn new(config: LibsqlConfig) -> Result<Self, StorageError> {
        let is_remote = config.url.starts_with("libsql://") || config.url.starts_with("https://");
        let (db, local_path) = if is_remote {
            let token = config.auth_token.clone().unwrap_or_default();
            let db = Builder::new_remote(config.url.clone(), token)
                .build()
                .await?;
            (db, PathBuf::from(":memory:"))
        } else {
            let path = PathBuf::from(&config.url);
            let db = Builder::new_local(&config.url).build().await?;
            (db, path)
        };

        let storage = Self {
            db: Arc::new(db),
            local_path,
            is_remote,
        };

        if !is_remote {
            let mut conn = connect_local(&storage.db)?;
            run_migrations(&mut conn).await?;
        }

        Ok(storage)
    }

    /// Local database path used for migrations.
    pub fn local_path(&self) -> &PathBuf {
        &self.local_path
    }

    fn connect(&self) -> Result<libsql::Connection, StorageError> {
        if self.is_remote {
            self.db.connect().map_err(StorageError::from)
        } else {
            connect_local(&self.db)
        }
    }

    async fn ensure_user_tx(
        &self,
        user_id: &str,
        email: &str,
        is_admin: bool,
    ) -> Result<(), StorageError> {
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let step: Result<(), StorageError> = async {
            tx.execute(
                "INSERT INTO users (id, email, is_active, is_admin) VALUES (?1, ?2, TRUE, ?3) \
                 ON CONFLICT(id) DO UPDATE SET \
                 is_admin = MAX(users.is_admin, excluded.is_admin), is_active = TRUE",
                libsql::params![user_id.to_string(), email.to_string(), is_admin as i64],
            )
            .await?;
            Ok(())
        }
        .await;
        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }
}

#[async_trait]
impl Storage for LibsqlStorage {
    async fn health_check(&self) -> Result<(), StorageError> {
        let conn = self.connect()?;
        conn.query("SELECT 1", ()).await?;
        Ok(())
    }

    async fn get_api_key(&self, key: &str) -> Result<ApiKeyRecord, StorageError> {
        let mut hasher = sha2::Sha256::new();
        sha2::Digest::update(&mut hasher, key.as_bytes());
        let hash = hex::encode(sha2::Digest::finalize(hasher));

        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT id, user_id, name, scopes, allowed_models, allowed_cidrs, workspace_id \
                 FROM api_keys WHERE key_hash = ? AND is_active = TRUE AND (expires_at IS NULL OR expires_at > datetime('now'))",
                [hash],
            )
            .await?;

        let row = rows.next().await?.ok_or(StorageError::NotFound)?;
        Ok(ApiKeyRecord {
            id: row.get(0)?,
            user_id: row.get(1)?,
            name: row.get(2)?,
            scopes: decode_policy_list(row.get(3)?),
            allowed_models: decode_policy_list(row.get(4)?),
            allowed_cidrs: decode_policy_list(row.get(5)?),
            workspace_id: row.get(6)?,
        })
    }

    async fn record_api_key_usage(&self, key_id: &str) -> Result<(), StorageError> {
        let conn = self.connect()?;
        conn.execute(
            "UPDATE api_keys SET last_used_at = CURRENT_TIMESTAMP WHERE id = ?",
            [key_id],
        )
        .await?;
        Ok(())
    }

    async fn list_api_keys(&self, user_id: &str) -> Result<Vec<ApiKeySummary>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT id, name, CAST(created_at AS TEXT), CAST(last_used_at AS TEXT), is_active, \
                 scopes, allowed_models, allowed_cidrs, workspace_id \
                 FROM api_keys WHERE user_id = ? ORDER BY created_at DESC, id DESC LIMIT 200",
                [user_id],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let created_at = row.get::<Option<String>>(2)?.unwrap_or_default();
            out.push(ApiKeySummary {
                id: row.get(0)?,
                name: row.get(1)?,
                created_at,
                last_used_at: row.get(3)?,
                is_active: row.get::<i64>(4)? != 0,
                scopes: decode_policy_list(row.get(5)?),
                allowed_models: decode_policy_list(row.get(6)?),
                allowed_cidrs: decode_policy_list(row.get(7)?),
                workspace_id: row.get(8)?,
            });
        }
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
        let scopes_json = encode_policy_list(&policy.scopes);
        let models_json = encode_policy_list(&policy.allowed_models);
        let cidrs_json = encode_policy_list(&policy.allowed_cidrs);

        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let step: Result<(), StorageError> = async {
            let active_count: i64 = {
                let mut count_rows = tx
                    .query(
                        "SELECT COUNT(*) FROM api_keys WHERE user_id = ?1 AND is_active = TRUE",
                        libsql::params![user_id.to_string()],
                    )
                    .await?;
                match count_rows.next().await? {
                    Some(row) => row.get(0)?,
                    None => 0,
                }
            };
            if active_count >= MAX_ACTIVE_KEYS_PER_USER as i64 {
                return Err(StorageError::Conflict(
                    "Active API key limit reached (50). Revoke unused keys first.".to_string(),
                ));
            }

            let email = format!("{user_id}@api-keys.cowabungaai.local");
            tx.execute(
                "INSERT INTO users (id, email, is_active) VALUES (?1, ?2, TRUE) ON CONFLICT(id) DO NOTHING",
                libsql::params![user_id.to_string(), email],
            )
            .await?;
            tx.execute(
                "INSERT INTO api_keys (id, user_id, key_hash, name, is_active, scopes, allowed_models, allowed_cidrs, workspace_id) \
                 VALUES (?1, ?2, ?3, ?4, TRUE, ?5, ?6, ?7, ?8)",
                libsql::params![
                    key_id.to_string(),
                    user_id.to_string(),
                    key_hash.to_string(),
                    name.to_string(),
                    scopes_json,
                    models_json,
                    cidrs_json,
                    policy.workspace_id.clone(),
                ],
            )
            .await?;
            Ok(())
        }
        .await;

        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn revoke_api_key(&self, user_id: &str, key_id: &str) -> Result<(), StorageError> {
        let conn = self.connect()?;
        let changed = conn
            .execute(
                "UPDATE api_keys SET is_active = FALSE WHERE id = ?1 AND user_id = ?2",
                libsql::params![key_id.to_string(), user_id.to_string()],
            )
            .await?;
        if changed == 0 {
            let mut rows = conn
                .query(
                    "SELECT is_active FROM api_keys WHERE id = ?1 AND user_id = ?2",
                    libsql::params![key_id.to_string(), user_id.to_string()],
                )
                .await?;
            if rows.next().await?.is_some() {
                return Ok(());
            }
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    async fn sync_webui_chats(
        &self,
        user_id: &str,
        deleted_ids: &[String],
        items: Vec<WebuiChatWrite>,
    ) -> Result<Vec<WebuiChatRow>, StorageError> {
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let step: Result<Vec<WebuiChatRow>, libsql::Error> = async {
            for id in deleted_ids {
                tx.execute(
                    "DELETE FROM webui_chats WHERE user_id = ?1 AND id = ?2",
                    libsql::params![user_id.to_string(), id.clone()],
                )
                .await?;
            }
            for item in &items {
                tx.execute(
                    "INSERT INTO webui_chats (id, user_id, updated_at, payload) \
                     VALUES (?1, ?2, ?3, ?4) \
                     ON CONFLICT(id, user_id) DO UPDATE SET \
                     updated_at = excluded.updated_at, payload = excluded.payload \
                     WHERE webui_chats.updated_at < excluded.updated_at",
                    libsql::params![
                        item.id.clone(),
                        user_id.to_string(),
                        item.updated_at,
                        item.payload_json.clone(),
                    ],
                )
                .await?;
            }
            query_chat_rows(
                &tx,
                "SELECT id, updated_at, payload FROM webui_chats \
                 WHERE user_id = ?1 ORDER BY updated_at DESC, id ASC LIMIT 500",
                user_id,
            )
            .await
        }
        .await;

        match step {
            Ok(rows) => {
                tx.commit().await?;
                Ok(rows)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(StorageError::from(err))
            }
        }
    }

    async fn delete_webui_chat(&self, user_id: &str, id: &str) -> Result<bool, StorageError> {
        let conn = self.connect()?;
        let changed = conn
            .execute(
                "DELETE FROM webui_chats WHERE user_id = ?1 AND id = ?2",
                libsql::params![user_id.to_string(), id.to_string()],
            )
            .await?;
        Ok(changed > 0)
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
        let conn = self.connect()?;
        conn.execute(
            "INSERT INTO webui_shares \
             (id, token_hash, user_id, title, payload, created_at, is_active, live, thread_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8)",
            libsql::params![
                id.to_string(),
                token_hash.to_string(),
                user_id.to_string(),
                title.to_string(),
                payload_json.to_string(),
                created_at_ms,
                live as i64,
                thread_id,
            ],
        )
        .await?;
        Ok(())
    }

    async fn get_active_share_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<ShareRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT id, user_id, title, payload, created_at, is_active, live, thread_id \
                 FROM webui_shares WHERE token_hash = ?1 AND is_active = 1 LIMIT 1",
                [token_hash.to_string()],
            )
            .await?;
        match rows.next().await? {
            Some(row) => Ok(Some(share_from_row(&row)?)),
            None => Ok(None),
        }
    }

    async fn list_shares(&self, user_id: &str) -> Result<Vec<ShareRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT id, user_id, title, payload, created_at, is_active, live, thread_id \
                 FROM webui_shares WHERE user_id = ?1 \
                 ORDER BY created_at DESC, id DESC LIMIT 100",
                [user_id.to_string()],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(share_from_row(&row)?);
        }
        Ok(out)
    }

    async fn revoke_share(&self, user_id: &str, id: &str) -> Result<bool, StorageError> {
        let conn = self.connect()?;
        conn.execute(
            "UPDATE webui_shares SET is_active = 0 WHERE id = ?1 AND user_id = ?2",
            libsql::params![id.to_string(), user_id.to_string()],
        )
        .await?;
        let mut rows = conn
            .query(
                "SELECT is_active FROM webui_shares WHERE id = ?1 AND user_id = ?2",
                libsql::params![id.to_string(), user_id.to_string()],
            )
            .await?;
        Ok(rows
            .next()
            .await?
            .and_then(|row| row.get::<i64>(0).ok())
            .is_some_and(|v| v == 0))
    }

    async fn insert_webui_document(&self, doc: WebuiDocRow) -> Result<(), StorageError> {
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let step: Result<(), StorageError> = async {
            let mut rows = tx
                .query(
                    "SELECT COUNT(*) FROM webui_documents WHERE user_id = ?1",
                    [doc.user_id.clone()],
                )
                .await?;
            let count: i64 = match rows.next().await? {
                Some(row) => row.get(0)?,
                None => 0,
            };
            drop(rows);
            if count >= MAX_WEBUI_DOCUMENTS_PER_USER as i64 {
                return Err(StorageError::Conflict(
                    "Document limit reached (100). Delete unused documents first.".to_string(),
                ));
            }
            tx.execute(
                "INSERT INTO webui_documents \
                 (id, user_id, name, chunks_json, chunk_count, size_bytes, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                libsql::params![
                    doc.id,
                    doc.user_id,
                    doc.name,
                    doc.chunks_json,
                    doc.chunk_count,
                    doc.size_bytes,
                    doc.created_at,
                ],
            )
            .await?;
            Ok(())
        }
        .await;

        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn list_webui_documents(&self, user_id: &str) -> Result<Vec<WebuiDocRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT id, user_id, name, chunks_json, chunk_count, size_bytes, created_at \
                 FROM webui_documents WHERE user_id = ?1 \
                 ORDER BY created_at DESC, id DESC LIMIT 100",
                [user_id.to_string()],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(doc_from_row(&row)?);
        }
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
        let all = self.list_webui_documents(user_id).await?;
        Ok(all
            .into_iter()
            .filter(|d| ids.iter().any(|id| id == &d.id))
            .collect())
    }

    async fn delete_webui_document(&self, user_id: &str, id: &str) -> Result<bool, StorageError> {
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let step: Result<bool, StorageError> = async {
            let changed = tx
                .execute(
                    "DELETE FROM webui_documents WHERE user_id = ?1 AND id = ?2",
                    libsql::params![user_id.to_string(), id.to_string()],
                )
                .await?;
            tx.execute(
                "DELETE FROM webui_doc_embeddings WHERE user_id = ?1 AND doc_id = ?2",
                libsql::params![user_id.to_string(), id.to_string()],
            )
            .await?;
            Ok(changed > 0)
        }
        .await;
        match step {
            Ok(deleted) => {
                tx.commit().await?;
                Ok(deleted)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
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
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let step: Result<(), StorageError> = async {
            let mut rows = tx
                .query(
                    "SELECT EXISTS(SELECT 1 FROM webui_kv WHERE user_id = ?1 AND kind = ?2 AND id = ?3) \
                     OR (SELECT COUNT(*) FROM webui_kv WHERE user_id = ?1 AND kind = ?2) < ?4",
                    libsql::params![
                        user_id.to_string(),
                        kind.to_string(),
                        id.to_string(),
                        MAX_KV_ROWS_PER_KIND
                    ],
                )
                .await?;
            let allowed: i64 = match rows.next().await? {
                Some(row) => row.get(0)?,
                None => 0,
            };
            drop(rows);
            if allowed == 0 {
                return Err(StorageError::Conflict("item limit exceeded".to_string()));
            }
            tx.execute(
                "INSERT INTO webui_kv (user_id, kind, id, updated_at, payload) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(user_id, kind, id) DO UPDATE SET \
                 updated_at = excluded.updated_at, payload = excluded.payload",
                libsql::params![
                    user_id.to_string(),
                    kind.to_string(),
                    id.to_string(),
                    updated_at_ms,
                    payload_json.to_string(),
                ],
            )
            .await?;
            Ok(())
        }
        .await;
        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn get_webui_kv(
        &self,
        user_id: &str,
        kind: &str,
        id: &str,
    ) -> Result<Option<WebuiKvRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT user_id, kind, id, updated_at, payload FROM webui_kv \
                 WHERE user_id = ?1 AND kind = ?2 AND id = ?3 LIMIT 1",
                libsql::params![user_id.to_string(), kind.to_string(), id.to_string()],
            )
            .await?;
        match rows.next().await? {
            Some(row) => Ok(Some(kv_from_row(&row)?)),
            None => Ok(None),
        }
    }

    async fn list_webui_kv(
        &self,
        user_id: &str,
        kind: &str,
    ) -> Result<Vec<WebuiKvRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT user_id, kind, id, updated_at, payload FROM webui_kv \
                 WHERE user_id = ?1 AND kind = ?2 \
                 ORDER BY updated_at DESC, id ASC LIMIT 2000",
                libsql::params![user_id.to_string(), kind.to_string()],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(kv_from_row(&row)?);
        }
        Ok(out)
    }

    async fn delete_webui_kv(
        &self,
        user_id: &str,
        kind: &str,
        id: &str,
    ) -> Result<bool, StorageError> {
        let conn = self.connect()?;
        let changed = conn
            .execute(
                "DELETE FROM webui_kv WHERE user_id = ?1 AND kind = ?2 AND id = ?3",
                libsql::params![user_id.to_string(), kind.to_string(), id.to_string()],
            )
            .await?;
        Ok(changed > 0)
    }

    async fn list_kv_by_kind_all_users(
        &self,
        kind: &str,
        limit: i64,
    ) -> Result<Vec<WebuiKvRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT user_id, kind, id, updated_at, payload FROM webui_kv \
                 WHERE kind = ?1 \
                 ORDER BY updated_at ASC, user_id ASC, id ASC LIMIT ?2",
                libsql::params![kind.to_string(), limit.max(0)],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(kv_from_row(&row)?);
        }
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
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let step: Result<(), StorageError> = async {
            let mut rows = tx
                .query(
                    "SELECT 1 FROM webui_documents WHERE user_id = ?1 AND id = ?2 LIMIT 1",
                    libsql::params![user_id.to_string(), doc_id.to_string()],
                )
                .await?;
            let exists = rows.next().await?.is_some();
            drop(rows);
            if !exists {
                return Err(StorageError::NotFound);
            }
            tx.execute(
                "INSERT INTO webui_doc_embeddings (user_id, doc_id, embeddings_json, updated_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(user_id, doc_id) DO UPDATE SET \
                 embeddings_json = excluded.embeddings_json, updated_at = excluded.updated_at",
                libsql::params![
                    user_id.to_string(),
                    doc_id.to_string(),
                    embeddings_json.to_string(),
                    now_ms()
                ],
            )
            .await?;
            Ok(())
        }
        .await;
        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn get_doc_embeddings(
        &self,
        user_id: &str,
        doc_ids: &[String],
    ) -> Result<Vec<(String, String)>, StorageError> {
        if doc_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT doc_id, embeddings_json FROM webui_doc_embeddings WHERE user_id = ?1",
                [user_id.to_string()],
            )
            .await?;
        let mut by_id = std::collections::HashMap::new();
        while let Some(row) = rows.next().await? {
            let id: String = row.get(0)?;
            let json: String = row.get(1)?;
            by_id.insert(id, json);
        }
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for id in doc_ids {
            if seen.insert(id.as_str()) {
                if let Some(json) = by_id.get(id) {
                    out.push((id.clone(), json.clone()));
                }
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
        let conn = self.connect()?;
        let changed = conn
            .execute(
                "UPDATE webui_shares SET title = ?3, payload = ?4 \
                 WHERE id = ?1 AND user_id = ?2 AND is_active = 1",
                libsql::params![
                    id.to_string(),
                    user_id.to_string(),
                    title.to_string(),
                    payload_json.to_string()
                ],
            )
            .await?;
        Ok(changed > 0)
    }

    async fn insert_webui_comment(&self, row: WebuiCommentRow) -> Result<(), StorageError> {
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let step: Result<(), StorageError> = async {
            let mut rows = tx
                .query(
                    "SELECT COUNT(*) FROM webui_comments WHERE share_id = ?1",
                    [row.share_id.clone()],
                )
                .await?;
            let count: i64 = match rows.next().await? {
                Some(r) => r.get(0)?,
                None => 0,
            };
            drop(rows);
            if count >= MAX_COMMENTS_PER_SHARE {
                return Err(StorageError::Conflict("limit exceeded".to_string()));
            }
            tx.execute(
                "INSERT INTO webui_comments (id, share_id, author, body, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                libsql::params![row.id, row.share_id, row.author, row.body, row.created_at],
            )
            .await?;
            Ok(())
        }
        .await;
        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn list_webui_comments(
        &self,
        share_id: &str,
    ) -> Result<Vec<WebuiCommentRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT id, share_id, author, body, created_at FROM webui_comments \
                 WHERE share_id = ?1 ORDER BY created_at ASC, rowid ASC LIMIT 500",
                [share_id.to_string()],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(WebuiCommentRow {
                id: row.get(0)?,
                share_id: row.get(1)?,
                author: row.get(2)?,
                body: row.get(3)?,
                created_at: row.get(4)?,
            });
        }
        Ok(out)
    }

    async fn record_api_usage_tokens(
        &self,
        key_id: &str,
        owner_user_id: &str,
        prompt_tokens: i64,
        completion_tokens: i64,
    ) -> Result<(), StorageError> {
        let conn = self.connect()?;
        conn.execute(
            "INSERT INTO api_usage_daily \
             (key_id, owner_user_id, day, requests, prompt_tokens, completion_tokens) \
             VALUES (?1, ?2, strftime('%Y-%m-%d', 'now'), 1, ?3, ?4) \
             ON CONFLICT(key_id, day) DO UPDATE SET \
             requests = requests + 1, \
             prompt_tokens = prompt_tokens + excluded.prompt_tokens, \
             completion_tokens = completion_tokens + excluded.completion_tokens",
            libsql::params![
                key_id.to_string(),
                owner_user_id.to_string(),
                prompt_tokens.max(0),
                completion_tokens.max(0)
            ],
        )
        .await?;
        Ok(())
    }

    async fn get_api_usage_today(
        &self,
        owner_user_id: &str,
    ) -> Result<Vec<ApiUsageRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT key_id, day, requests, prompt_tokens, completion_tokens \
                 FROM api_usage_daily \
                 WHERE owner_user_id = ?1 AND day = strftime('%Y-%m-%d', 'now') \
                 ORDER BY key_id ASC",
                [owner_user_id.to_string()],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(ApiUsageRow {
                key_id: row.get(0)?,
                day: row.get(1)?,
                requests: row.get(2)?,
                prompt_tokens: row.get(3)?,
                completion_tokens: row.get(4)?,
            });
        }
        Ok(out)
    }

    async fn set_api_key_quota(
        &self,
        owner_user_id: &str,
        key_id: &str,
        daily_requests: i64,
        daily_tokens: i64,
    ) -> Result<bool, StorageError> {
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let step: Result<bool, StorageError> = async {
            let mut rows = tx
                .query(
                    "SELECT 1 FROM api_keys WHERE id = ?1 AND user_id = ?2 LIMIT 1",
                    libsql::params![key_id.to_string(), owner_user_id.to_string()],
                )
                .await?;
            let owned = rows.next().await?.is_some();
            drop(rows);
            if !owned {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO api_key_quotas (key_id, owner_user_id, daily_requests, daily_tokens) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(key_id) DO UPDATE SET \
                 owner_user_id = excluded.owner_user_id, \
                 daily_requests = excluded.daily_requests, \
                 daily_tokens = excluded.daily_tokens",
                libsql::params![
                    key_id.to_string(),
                    owner_user_id.to_string(),
                    daily_requests.max(0),
                    daily_tokens.max(0)
                ],
            )
            .await?;
            Ok(true)
        }
        .await;
        match step {
            Ok(owned) => {
                tx.commit().await?;
                Ok(owned)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn get_api_key_quota(&self, key_id: &str) -> Result<Option<KeyQuotaRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT key_id, daily_requests, daily_tokens FROM api_key_quotas WHERE key_id = ?1",
                [key_id.to_string()],
            )
            .await?;
        match rows.next().await? {
            Some(row) => Ok(Some(KeyQuotaRow {
                key_id: row.get(0)?,
                daily_requests: row.get(1)?,
                daily_tokens: row.get(2)?,
            })),
            None => Ok(None),
        }
    }

    async fn list_api_key_quotas(
        &self,
        owner_user_id: &str,
    ) -> Result<Vec<KeyQuotaRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT key_id, daily_requests, daily_tokens FROM api_key_quotas \
                 WHERE owner_user_id = ?1 ORDER BY key_id ASC",
                [owner_user_id.to_string()],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(KeyQuotaRow {
                key_id: row.get(0)?,
                daily_requests: row.get(1)?,
                daily_tokens: row.get(2)?,
            });
        }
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

        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let step: Result<(), StorageError> = async {
            tx.execute(
                "DELETE FROM webui_sessions WHERE expires_at <= ?1",
                libsql::params![now_ms],
            )
            .await?;
            tx.execute(
                "INSERT INTO webui_sessions \
                 (token_hash, user_id, api_key, api_key_id, revoke_on_logout, expires_at, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(token_hash) DO UPDATE SET \
                 user_id = excluded.user_id, api_key = excluded.api_key, \
                 api_key_id = excluded.api_key_id, revoke_on_logout = excluded.revoke_on_logout, \
                 expires_at = excluded.expires_at, created_at = excluded.created_at",
                libsql::params![
                    row.token_hash.clone(),
                    row.user_id.clone(),
                    row.api_key.clone(),
                    row.api_key_id.clone(),
                    row.revoke_on_logout as i64,
                    row.expires_at,
                    row.created_at,
                ],
            )
            .await?;
            tx.execute(
                "DELETE FROM webui_sessions WHERE user_id = ?1 AND token_hash NOT IN \
                 (SELECT token_hash FROM webui_sessions WHERE user_id = ?1 \
                  ORDER BY created_at DESC, token_hash DESC LIMIT 500)",
                libsql::params![row.user_id],
            )
            .await?;
            Ok(())
        }
        .await;
        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn get_webui_session(
        &self,
        token_hash: &str,
        now_ms: i64,
    ) -> Result<Option<WebuiSessionRow>, StorageError> {
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let step: Result<Option<WebuiSessionRow>, StorageError> = async {
            let mut rows = tx
                .query(
                    "SELECT token_hash, user_id, api_key, api_key_id, revoke_on_logout, expires_at, created_at \
                     FROM webui_sessions WHERE token_hash = ?1 LIMIT 1",
                    libsql::params![token_hash.to_string()],
                )
                .await?;
            let found = match rows.next().await? {
                Some(row) => Some(session_from_row(&row)?),
                None => None,
            };
            drop(rows);
            match found {
                Some(found) if found.expires_at <= now_ms => {
                    tx.execute(
                        "DELETE FROM webui_sessions WHERE token_hash = ?1 AND expires_at <= ?2",
                        libsql::params![token_hash.to_string(), now_ms],
                    )
                    .await?;
                    Ok(None)
                }
                other => Ok(other),
            }
        }
        .await;
        match step {
            Ok(found) => {
                tx.commit().await?;
                Ok(found)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn delete_webui_session(
        &self,
        token_hash: &str,
    ) -> Result<Option<WebuiSessionRow>, StorageError> {
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let step: Result<Option<WebuiSessionRow>, StorageError> = async {
            let mut rows = tx
                .query(
                    "SELECT token_hash, user_id, api_key, api_key_id, revoke_on_logout, expires_at, created_at \
                     FROM webui_sessions WHERE token_hash = ?1 LIMIT 1",
                    libsql::params![token_hash.to_string()],
                )
                .await?;
            let found = match rows.next().await? {
                Some(row) => Some(session_from_row(&row)?),
                None => None,
            };
            drop(rows);
            if found.is_some() {
                tx.execute(
                    "DELETE FROM webui_sessions WHERE token_hash = ?1",
                    libsql::params![token_hash.to_string()],
                )
                .await?;
            }
            Ok(found)
        }
        .await;
        match step {
            Ok(found) => {
                tx.commit().await?;
                Ok(found)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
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
        let cleaned = clean_email_or_synthetic(user_id, email);
        match self.ensure_user_tx(user_id, &cleaned, is_admin).await {
            Ok(()) => Ok(()),
            Err(StorageError::Conflict(ref msg))
                if msg.contains("users.email")
                    || (msg.contains("UNIQUE") && msg.contains("email")) =>
            {
                let synthetic = format!("{user_id}@users.cowabunga.local");
                self.ensure_user_tx(user_id, &synthetic, is_admin).await
            }
            Err(err) => Err(err),
        }
    }

    async fn is_admin_user(&self, user_id: &str) -> Result<bool, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT is_admin FROM users WHERE id = ?1",
                libsql::params![user_id.to_string()],
            )
            .await?;
        match rows.next().await? {
            Some(row) => Ok(row.get::<i64>(0)? != 0),
            None => Ok(false),
        }
    }

    async fn update_api_key_policy(
        &self,
        user_id: &str,
        key_id: &str,
        policy: &KeyPolicy,
    ) -> Result<bool, StorageError> {
        validate_key_policy(policy)?;
        let conn = self.connect()?;
        let changed = conn
            .execute(
                "UPDATE api_keys SET scopes = ?1, allowed_models = ?2, allowed_cidrs = ?3, workspace_id = ?4 \
                 WHERE id = ?5 AND user_id = ?6",
                libsql::params![
                    encode_policy_list(&policy.scopes),
                    encode_policy_list(&policy.allowed_models),
                    encode_policy_list(&policy.allowed_cidrs),
                    policy.workspace_id.clone(),
                    key_id.to_string(),
                    user_id.to_string(),
                ],
            )
            .await?;
        Ok(changed > 0)
    }

    async fn create_workspace(
        &self,
        id: &str,
        name: &str,
        owner_user_id: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let clean_name = validate_workspace_new(id, name, owner_user_id)?;
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let step: Result<(), StorageError> = async {
            let exists = {
                let mut rows = tx
                    .query(
                        "SELECT 1 FROM workspaces WHERE id = ?1",
                        libsql::params![id.to_string()],
                    )
                    .await?;
                rows.next().await?.is_some()
            };
            if exists {
                return Err(StorageError::Conflict("workspace exists".to_string()));
            }
            tx.execute(
                "INSERT INTO workspaces (id, name, owner_user_id, created_at) VALUES (?1, ?2, ?3, ?4)",
                libsql::params![
                    id.to_string(),
                    clean_name,
                    owner_user_id.to_string(),
                    now_ms,
                ],
            )
            .await?;
            tx.execute(
                "INSERT INTO workspace_members (workspace_id, user_id, role, created_at) \
                 VALUES (?1, ?2, 'owner', ?3)",
                libsql::params![id.to_string(), owner_user_id.to_string(), now_ms],
            )
            .await?;
            Ok(())
        }
        .await;

        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn get_workspace(&self, id: &str) -> Result<Option<WorkspaceRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT id, name, owner_user_id, created_at FROM workspaces WHERE id = ?1",
                libsql::params![id.to_string()],
            )
            .await?;
        match rows.next().await? {
            Some(row) => Ok(Some(workspace_from_row(&row)?)),
            None => Ok(None),
        }
    }

    async fn list_user_workspaces(&self, user_id: &str) -> Result<Vec<WorkspaceRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT w.id, w.name, w.owner_user_id, w.created_at \
                 FROM workspaces w INNER JOIN workspace_members m ON w.id = m.workspace_id \
                 WHERE m.user_id = ?1 ORDER BY w.name ASC, w.id ASC",
                libsql::params![user_id.to_string()],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(workspace_from_row(&row)?);
        }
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
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let step: Result<(), StorageError> = async {
            let exists = {
                let mut rows = tx
                    .query(
                        "SELECT 1 FROM workspaces WHERE id = ?1",
                        libsql::params![workspace_id.to_string()],
                    )
                    .await?;
                rows.next().await?.is_some()
            };
            if !exists {
                return Err(StorageError::NotFound);
            }
            tx.execute(
                "INSERT INTO workspace_members (workspace_id, user_id, role, created_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(workspace_id, user_id) DO UPDATE SET \
                 role = CASE WHEN workspace_members.role = 'owner' THEN 'owner' ELSE excluded.role END",
                libsql::params![
                    workspace_id.to_string(),
                    user_id.to_string(),
                    role.to_string(),
                    now_ms,
                ],
            )
            .await?;
            Ok(())
        }
        .await;

        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn remove_workspace_member(
        &self,
        workspace_id: &str,
        user_id: &str,
    ) -> Result<bool, StorageError> {
        let conn = self.connect()?;
        let changed = conn
            .execute(
                "DELETE FROM workspace_members WHERE workspace_id = ?1 AND user_id = ?2 AND role != 'owner'",
                libsql::params![workspace_id.to_string(), user_id.to_string()],
            )
            .await?;
        Ok(changed > 0)
    }

    async fn list_workspace_members(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<WorkspaceMemberRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT user_id, role, created_at FROM workspace_members \
                 WHERE workspace_id = ?1 \
                 ORDER BY CASE WHEN role='owner' THEN 0 ELSE 1 END, user_id ASC",
                libsql::params![workspace_id.to_string()],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(workspace_member_from_row(&row)?);
        }
        Ok(out)
    }

    async fn is_workspace_member(
        &self,
        workspace_id: &str,
        user_id: &str,
    ) -> Result<bool, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT 1 FROM workspace_members WHERE workspace_id = ?1 AND user_id = ?2",
                libsql::params![workspace_id.to_string(), user_id.to_string()],
            )
            .await?;
        Ok(rows.next().await?.is_some())
    }

    async fn delete_workspace(
        &self,
        workspace_id: &str,
        owner_user_id: &str,
    ) -> Result<bool, StorageError> {
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let step: Result<bool, StorageError> = async {
            let existing_owner: Option<String> = {
                let mut rows = tx
                    .query(
                        "SELECT owner_user_id FROM workspaces WHERE id = ?1",
                        libsql::params![workspace_id.to_string()],
                    )
                    .await?;
                match rows.next().await? {
                    Some(row) => Some(row.get(0)?),
                    None => None,
                }
            };
            match existing_owner {
                None => return Ok(false),
                Some(owner) if owner != owner_user_id => return Ok(false),
                Some(_) => {}
            }
            tx.execute(
                "DELETE FROM workspace_members WHERE workspace_id = ?1",
                libsql::params![workspace_id.to_string()],
            )
            .await?;
            tx.execute(
                "DELETE FROM workspaces WHERE id = ?1",
                libsql::params![workspace_id.to_string()],
            )
            .await?;
            tx.execute(
                "UPDATE api_keys SET workspace_id = NULL WHERE workspace_id = ?1",
                libsql::params![workspace_id.to_string()],
            )
            .await?;
            Ok(true)
        }
        .await;

        match step {
            Ok(deleted) => {
                tx.commit().await?;
                Ok(deleted)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn upsert_webauthn_credential(
        &self,
        row: WebauthnCredentialRow,
    ) -> Result<(), StorageError> {
        validate_webauthn_row(&row)?;
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let step: Result<(), StorageError> = async {
            let existing_user: Option<String> = {
                let mut rows = tx
                    .query(
                        "SELECT user_id FROM webauthn_credentials WHERE cred_id = ?1",
                        libsql::params![row.cred_id.clone()],
                    )
                    .await?;
                match rows.next().await? {
                    Some(r) => Some(r.get(0)?),
                    None => None,
                }
            };
            if let Some(owner) = existing_user {
                if owner != row.user_id {
                    return Err(StorageError::Conflict(
                        "credential already registered".to_string(),
                    ));
                }
                tx.execute(
                    "UPDATE webauthn_credentials SET label = ?2, passkey_json = ?3, \
                     last_used_at = COALESCE(?4, last_used_at) WHERE cred_id = ?1",
                    libsql::params![
                        row.cred_id.clone(),
                        row.label.clone(),
                        row.passkey_json.clone(),
                        row.last_used_at,
                    ],
                )
                .await?;
            } else {
                let count: i64 = {
                    let mut rows = tx
                        .query(
                            "SELECT COUNT(*) FROM webauthn_credentials WHERE user_id = ?1",
                            libsql::params![row.user_id.clone()],
                        )
                        .await?;
                    match rows.next().await? {
                        Some(r) => r.get(0)?,
                        None => 0,
                    }
                };
                if count >= 20 {
                    return Err(StorageError::Conflict(
                        "Maximum 20 passkeys per user".to_string(),
                    ));
                }
                tx.execute(
                    "INSERT INTO webauthn_credentials (cred_id, user_id, label, passkey_json, created_at, last_used_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    libsql::params![
                        row.cred_id.clone(),
                        row.user_id.clone(),
                        row.label.clone(),
                        row.passkey_json.clone(),
                        row.created_at,
                        row.last_used_at,
                    ],
                )
                .await?;
            }
            Ok(())
        }
        .await;

        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn get_webauthn_credential(
        &self,
        cred_id: &str,
    ) -> Result<Option<WebauthnCredentialRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT cred_id, user_id, label, passkey_json, created_at, last_used_at \
                 FROM webauthn_credentials WHERE cred_id = ?1",
                libsql::params![cred_id.to_string()],
            )
            .await?;
        match rows.next().await? {
            Some(row) => Ok(Some(webauthn_from_row(&row)?)),
            None => Ok(None),
        }
    }

    async fn list_webauthn_credentials(
        &self,
        user_id: &str,
    ) -> Result<Vec<WebauthnCredentialRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT cred_id, user_id, label, passkey_json, created_at, last_used_at \
                 FROM webauthn_credentials WHERE user_id = ?1 \
                 ORDER BY created_at DESC, cred_id ASC",
                libsql::params![user_id.to_string()],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(webauthn_from_row(&row)?);
        }
        Ok(out)
    }

    async fn touch_webauthn_credential(
        &self,
        cred_id: &str,
        passkey_json: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let conn = self.connect()?;
        let changed = conn
            .execute(
                "UPDATE webauthn_credentials SET passkey_json = ?1, last_used_at = ?2 WHERE cred_id = ?3",
                libsql::params![passkey_json.to_string(), now_ms, cred_id.to_string()],
            )
            .await?;
        if changed == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    async fn delete_webauthn_credential(
        &self,
        user_id: &str,
        cred_id: &str,
    ) -> Result<bool, StorageError> {
        let conn = self.connect()?;
        let changed = conn
            .execute(
                "DELETE FROM webauthn_credentials WHERE user_id = ?1 AND cred_id = ?2",
                libsql::params![user_id.to_string(), cred_id.to_string()],
            )
            .await?;
        Ok(changed > 0)
    }

    async fn upsert_api_run(&self, row: ApiRunRow) -> Result<(), StorageError> {
        validate_api_run_row(&row)?;
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let step: Result<(), StorageError> = async {
            tx.execute(
                "INSERT INTO api_runs (run_id, user_id, thread_id, model, status, response_json, error, last_seq, created_at, updated_at, completed_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
                 ON CONFLICT(run_id) DO UPDATE SET \
                 thread_id = excluded.thread_id, model = excluded.model, status = excluded.status, \
                 response_json = excluded.response_json, error = excluded.error, last_seq = excluded.last_seq, \
                 updated_at = excluded.updated_at, completed_at = excluded.completed_at",
                libsql::params![
                    row.run_id.clone(),
                    row.user_id.clone(),
                    row.thread_id.clone(),
                    row.model.clone(),
                    row.status.clone(),
                    row.response_json.clone(),
                    row.error.clone(),
                    row.last_seq,
                    row.created_at,
                    row.updated_at,
                    row.completed_at,
                ],
            )
            .await?;
            tx.execute(
                "DELETE FROM api_runs WHERE user_id = ?1 AND status != 'running' AND run_id NOT IN (\
                 SELECT run_id FROM api_runs WHERE user_id = ?1 AND status != 'running' \
                 ORDER BY updated_at DESC, run_id DESC LIMIT 480)",
                libsql::params![row.user_id.clone()],
            )
            .await?;
            Ok(())
        }
        .await;

        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn get_api_run(
        &self,
        run_id: &str,
        user_id: &str,
    ) -> Result<Option<ApiRunRow>, StorageError> {
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT run_id, user_id, thread_id, model, status, response_json, error, last_seq, created_at, updated_at, completed_at \
                 FROM api_runs WHERE run_id = ?1 AND user_id = ?2",
                libsql::params![run_id.to_string(), user_id.to_string()],
            )
            .await?;
        match rows.next().await? {
            Some(row) => Ok(Some(api_run_from_row(&row)?)),
            None => Ok(None),
        }
    }

    async fn list_api_runs(
        &self,
        user_id: &str,
        limit: usize,
    ) -> Result<Vec<ApiRunRow>, StorageError> {
        let limit = limit.clamp(1, 100) as i64;
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT run_id, user_id, thread_id, model, status, response_json, error, last_seq, created_at, updated_at, completed_at \
                 FROM api_runs WHERE user_id = ?1 ORDER BY created_at DESC, run_id ASC LIMIT ?2",
                libsql::params![user_id.to_string(), limit],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(api_run_from_row(&row)?);
        }
        Ok(out)
    }

    async fn insert_api_request_metric(
        &self,
        row: ApiRequestMetricRow,
    ) -> Result<(), StorageError> {
        let row = normalize_api_metric_row(row)?;
        let cutoff = row.created_at.saturating_sub(30 * 86_400_000);
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let step: Result<(), StorageError> = async {
            tx.execute(
                "INSERT INTO api_request_metrics (\
                 trace_id, span_id, user_id, key_id, model, backend, stream, status_code, \
                 ttft_ms, total_ms, prompt_tokens, completion_tokens, tokens_per_sec, cost_usd, \
                 queue_ms, route_reason, created_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                libsql::params![
                    row.trace_id.clone(),
                    row.span_id.clone(),
                    row.user_id.clone(),
                    row.key_id.clone(),
                    row.model.clone(),
                    row.backend.clone(),
                    row.stream as i64,
                    row.status_code,
                    row.ttft_ms,
                    row.total_ms,
                    row.prompt_tokens,
                    row.completion_tokens,
                    row.tokens_per_sec,
                    row.cost_usd,
                    row.queue_ms,
                    row.route_reason.clone(),
                    row.created_at,
                ],
            )
            .await?;
            tx.execute(
                "DELETE FROM api_request_metrics WHERE created_at < ?1",
                libsql::params![cutoff],
            )
            .await?;
            Ok(())
        }
        .await;

        match step {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn list_api_request_metrics(
        &self,
        since_ms: i64,
        limit: usize,
    ) -> Result<Vec<ApiRequestMetricRow>, StorageError> {
        let limit = limit.clamp(1, 20_000) as i64;
        let conn = self.connect()?;
        let mut rows = conn
            .query(
                "SELECT trace_id, span_id, user_id, key_id, model, backend, stream, status_code, \
                 ttft_ms, total_ms, prompt_tokens, completion_tokens, tokens_per_sec, cost_usd, \
                 queue_ms, route_reason, created_at \
                 FROM api_request_metrics WHERE created_at >= ?1 ORDER BY created_at DESC LIMIT ?2",
                libsql::params![since_ms, limit],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(api_metric_from_row(&row)?);
        }
        Ok(out)
    }
}

async fn query_chat_rows(
    tx: &libsql::Transaction,
    sql: &str,
    user_id: &str,
) -> Result<Vec<WebuiChatRow>, libsql::Error> {
    let mut rows = tx.query(sql, [user_id.to_string()]).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(WebuiChatRow {
            id: row.get(0)?,
            updated_at: row.get(1)?,
            payload_json: row.get(2)?,
        });
    }
    debug_assert!(out.len() <= MAX_WEBUI_CHATS_RETURNED);
    Ok(out)
}

fn share_from_row(row: &libsql::Row) -> Result<ShareRow, libsql::Error> {
    Ok(ShareRow {
        id: row.get(0)?,
        user_id: row.get(1)?,
        title: row.get(2)?,
        payload_json: row.get(3)?,
        created_at: row.get(4)?,
        is_active: row.get::<i64>(5)? != 0,
        live: row.get::<i64>(6)? != 0,
        thread_id: row.get(7)?,
    })
}

fn kv_from_row(row: &libsql::Row) -> Result<WebuiKvRow, libsql::Error> {
    Ok(WebuiKvRow {
        user_id: row.get(0)?,
        kind: row.get(1)?,
        id: row.get(2)?,
        updated_at: row.get(3)?,
        payload_json: row.get(4)?,
    })
}

fn doc_from_row(row: &libsql::Row) -> Result<WebuiDocRow, libsql::Error> {
    Ok(WebuiDocRow {
        id: row.get(0)?,
        user_id: row.get(1)?,
        name: row.get(2)?,
        chunks_json: row.get(3)?,
        chunk_count: row.get(4)?,
        size_bytes: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn session_from_row(row: &libsql::Row) -> Result<WebuiSessionRow, libsql::Error> {
    Ok(WebuiSessionRow {
        token_hash: row.get(0)?,
        user_id: row.get(1)?,
        api_key: row.get(2)?,
        api_key_id: row.get(3)?,
        revoke_on_logout: row.get::<i64>(4)? != 0,
        expires_at: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn workspace_from_row(row: &libsql::Row) -> Result<WorkspaceRow, libsql::Error> {
    Ok(WorkspaceRow {
        id: row.get(0)?,
        name: row.get(1)?,
        owner_user_id: row.get(2)?,
        created_at: row.get(3)?,
    })
}

fn workspace_member_from_row(row: &libsql::Row) -> Result<WorkspaceMemberRow, libsql::Error> {
    Ok(WorkspaceMemberRow {
        user_id: row.get(0)?,
        role: row.get(1)?,
        created_at: row.get(2)?,
    })
}

fn webauthn_from_row(row: &libsql::Row) -> Result<WebauthnCredentialRow, libsql::Error> {
    Ok(WebauthnCredentialRow {
        cred_id: row.get(0)?,
        user_id: row.get(1)?,
        label: row.get(2)?,
        passkey_json: row.get(3)?,
        created_at: row.get(4)?,
        last_used_at: row.get(5)?,
    })
}

fn api_run_from_row(row: &libsql::Row) -> Result<ApiRunRow, libsql::Error> {
    Ok(ApiRunRow {
        run_id: row.get(0)?,
        user_id: row.get(1)?,
        thread_id: row.get(2)?,
        model: row.get(3)?,
        status: row.get(4)?,
        response_json: row.get(5)?,
        error: row.get(6)?,
        last_seq: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
        completed_at: row.get(10)?,
    })
}

fn api_metric_from_row(row: &libsql::Row) -> Result<ApiRequestMetricRow, libsql::Error> {
    Ok(ApiRequestMetricRow {
        trace_id: row.get(0)?,
        span_id: row.get(1)?,
        user_id: row.get(2)?,
        key_id: row.get(3)?,
        model: row.get(4)?,
        backend: row.get(5)?,
        stream: row.get::<i64>(6)? != 0,
        status_code: row.get(7)?,
        ttft_ms: row.get(8)?,
        total_ms: row.get(9)?,
        prompt_tokens: row.get(10)?,
        completion_tokens: row.get(11)?,
        tokens_per_sec: row.get(12)?,
        cost_usd: row.get(13)?,
        queue_ms: row.get(14)?,
        route_reason: row.get(15)?,
        created_at: row.get(16)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_suffix() -> String {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{}-{nanos}-{n}", std::process::id())
    }

    async fn pragma_busy_timeout(conn: &libsql::Connection) -> i64 {
        let mut rows = conn.query("PRAGMA busy_timeout", ()).await.unwrap();
        let row = rows.next().await.unwrap().unwrap();
        row.get(0).unwrap()
    }

    #[tokio::test]
    async fn memory_storage_health_check() {
        let store = crate::MemoryStorage::new();
        store.health_check().await.unwrap();
    }

    #[tokio::test]
    async fn memory_storage_reports_error_when_unhealthy() {
        let store = crate::MemoryStorage::new();
        store.fail().await;
        assert!(store.health_check().await.is_err());
    }

    #[tokio::test]
    async fn libsql_in_memory_runs_migrations_and_is_healthy() {
        let store = LibsqlStorage::new(LibsqlConfig {
            url: ":memory:".to_string(),
            auth_token: None,
        })
        .await
        .unwrap();

        store.health_check().await.unwrap();
    }

    #[tokio::test]
    async fn local_connections_report_busy_timeout_at_least_5000ms() {
        let path = std::env::temp_dir()
            .join(format!("cb-busy-timeout-{}.db", unique_suffix()))
            .to_string_lossy()
            .to_string();
        let store = LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap();

        for _ in 0..5 {
            let conn = store.connect().unwrap();
            let t = pragma_busy_timeout(&conn).await;
            assert!(t >= 5000, "busy_timeout was {t}, expected >= 5000");

            let helper_conn = connect_local(&store.db).unwrap();
            let t2 = pragma_busy_timeout(&helper_conn).await;
            assert!(t2 >= 5000, "helper busy_timeout was {t2}");
        }
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{path}{suffix}"));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 16)]
    async fn concurrent_local_initialization_50_fresh_trials_barrier_synchronized() {
        for trial in 0..50usize {
            let path = std::env::temp_dir()
                .join(format!("cb-mig-race-{trial}-{}.db", unique_suffix()))
                .to_string_lossy()
                .to_string();
            let workers = if trial % 2 == 0 { 2usize } else { 8usize };
            let barrier = Arc::new(tokio::sync::Barrier::new(workers));

            let mut handles = Vec::new();
            for _ in 0..workers {
                let url = path.clone();
                let barrier = barrier.clone();
                handles.push(tokio::spawn(async move {
                    barrier.wait().await;
                    LibsqlStorage::new(LibsqlConfig {
                        url,
                        auth_token: None,
                    })
                    .await
                }));
            }
            let mut stores = Vec::new();
            for h in handles {
                let res = h.await.expect("initializer task must not panic");
                stores.push(res.unwrap_or_else(|e| {
                    panic!("trial {trial} ({workers} workers) got storage error: {e}")
                }));
            }

            // Also verify run_migrations called concurrently on separate open connections
            // for a fresh file never double-applies or fails.
            let check_db = Builder::new_local(&path).build().await.unwrap();
            let conn = connect_local(&check_db).unwrap();
            let mut rows = conn
                .query(
                    "SELECT count(*), count(DISTINCT version) FROM cowabunga_schema_migrations",
                    (),
                )
                .await
                .unwrap();
            let row = rows.next().await.unwrap().unwrap();
            let total: i64 = row.get(0).unwrap();
            let distinct: i64 = row.get(1).unwrap();
            let expected = crate::migrations::migrations().len() as i64;
            assert_eq!(
                total, expected,
                "trial {trial} expected exactly {expected} migration rows"
            );
            assert_eq!(distinct, expected);

            // Concurrent extra run_migrations on the already migrated file returns 0 new versions.
            let mut c1 = connect_local(&check_db).unwrap();
            let mut c2 = connect_local(&check_db).unwrap();
            let b2 = Arc::new(tokio::sync::Barrier::new(2));
            let r1 = {
                let b2 = b2.clone();
                tokio::spawn(async move {
                    b2.wait().await;
                    run_migrations(&mut c1).await
                })
            };
            let r2 = {
                let b2 = b2.clone();
                tokio::spawn(async move {
                    b2.wait().await;
                    run_migrations(&mut c2).await
                })
            };
            let (m1, m2) = tokio::join!(r1, r2);
            assert_eq!(m1.unwrap().unwrap().len(), 0);
            assert_eq!(m2.unwrap().unwrap().len(), 0);

            drop(stores);
            drop(conn);
            drop(check_db);
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{path}{suffix}"));
            }
        }
    }

    fn chat_item(id: &str, ts: i64) -> WebuiChatWrite {
        WebuiChatWrite {
            id: id.to_string(),
            updated_at: ts,
            payload_json: format!("{{\"id\":\"{id}\",\"updatedAt\":{ts}}}"),
        }
    }

    fn doc_item(id: &str, user_id: &str, ts: i64) -> WebuiDocRow {
        WebuiDocRow {
            id: id.to_string(),
            user_id: user_id.to_string(),
            name: format!("{id}.txt"),
            chunks_json: "[\"alpha beta\"]".to_string(),
            chunk_count: 1,
            size_bytes: 10,
            created_at: ts,
        }
    }

    async fn run_webui_storage_checks(store: &dyn Storage) {
        let rows = store
            .sync_webui_chats(
                "user-a",
                &[],
                vec![chat_item("c1", 100), chat_item("c2", 200)],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "c2");

        // Equal and older timestamps keep existing row; newer replaces.
        let rows = store
            .sync_webui_chats(
                "user-a",
                &[],
                vec![
                    WebuiChatWrite {
                        id: "c1".to_string(),
                        updated_at: 100,
                        payload_json: "{\"id\":\"c1\",\"v\":2}".to_string(),
                    },
                    chat_item("c1", 50),
                    chat_item("c1", 150),
                ],
            )
            .await
            .unwrap();
        let c1 = rows.iter().find(|r| r.id == "c1").unwrap();
        assert_eq!(c1.updated_at, 150);

        // Tombstones run before upserts and are scoped per user.
        store
            .sync_webui_chats("user-b", &[], vec![chat_item("c1", 10)])
            .await
            .unwrap();
        let rows = store
            .sync_webui_chats(
                "user-a",
                &["c1".to_string(), "c2".to_string()],
                vec![chat_item("c1", 5)],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].updated_at, 5, "delete then upsert re-inserts fresh");
        let other = store.sync_webui_chats("user-b", &[], vec![]).await.unwrap();
        assert_eq!(other.len(), 1, "user-b chat untouched by user-a tombstone");

        store
            .sync_webui_chats("user-a", &[], vec![chat_item("only-a", 10)])
            .await
            .unwrap();
        assert!(!store.delete_webui_chat("user-b", "only-a").await.unwrap());
        assert!(store.delete_webui_chat("user-a", "only-a").await.unwrap());
        assert!(store.delete_webui_chat("user-b", "c1").await.unwrap());
        assert!(store.delete_webui_chat("user-a", "c1").await.unwrap());
        assert!(
            store
                .sync_webui_chats("user-a", &[], vec![])
                .await
                .unwrap()
                .is_empty()
        );

        // Shares: token hash only, revoke and ownership checks.
        store
            .insert_share(
                "user-a",
                "share-1",
                "hash-1",
                "Title",
                "{\"title\":\"Title\"}",
                1000,
            )
            .await
            .unwrap();
        let fetched = store
            .get_active_share_by_token_hash("hash-1")
            .await
            .unwrap()
            .unwrap();
        assert!(fetched.is_active);
        assert_eq!(fetched.user_id, "user-a");
        assert!(!store.revoke_share("user-b", "share-1").await.unwrap());
        assert!(store.revoke_share("user-a", "share-1").await.unwrap());
        assert!(store.revoke_share("user-a", "share-1").await.unwrap());
        assert!(
            store
                .get_active_share_by_token_hash("hash-1")
                .await
                .unwrap()
                .is_none()
        );
        assert!(!store.list_shares("user-a").await.unwrap()[0].is_active);
        assert_eq!(store.list_shares("user-b").await.unwrap().len(), 0);
        assert_eq!(store.list_shares("user-a").await.unwrap().len(), 1);
        assert!(
            store
                .get_active_share_by_token_hash("nope")
                .await
                .unwrap()
                .is_none()
        );

        // Documents: scoping, empty ids, limit 100 conflict.
        assert!(
            store
                .get_webui_documents("user-a", &[])
                .await
                .unwrap()
                .is_empty()
        );
        for i in 0..100 {
            store
                .insert_webui_document(doc_item(&format!("doc-{i}"), "user-a", 100 + i))
                .await
                .unwrap();
        }
        assert!(matches!(
            store
                .insert_webui_document(doc_item("doc-extra", "user-a", 999))
                .await,
            Err(StorageError::Conflict(_))
        ));
        store
            .insert_webui_document(doc_item("doc-other-user", "user-b", 1))
            .await
            .unwrap();
        assert_eq!(
            store.list_webui_documents("user-a").await.unwrap().len(),
            100
        );
        let cross = store
            .get_webui_documents("user-a", &["doc-other-user".to_string()])
            .await
            .unwrap();
        assert!(cross.is_empty());
        assert!(
            !store
                .delete_webui_document("user-a", "doc-other-user")
                .await
                .unwrap()
        );
        assert!(
            store
                .delete_webui_document("user-a", "doc-0")
                .await
                .unwrap()
        );
        assert!(
            !store
                .delete_webui_document("user-a", "doc-0")
                .await
                .unwrap()
        );
        store
            .insert_webui_document(doc_item("doc-after-delete", "user-a", 2000))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn memory_storage_webui_pack2_contract() {
        run_webui_storage_checks(&crate::MemoryStorage::new()).await;
    }

    #[tokio::test]
    async fn libsql_storage_webui_pack2_contract_and_persistence() {
        let path = std::env::temp_dir()
            .join(format!("cb-pack2-storage-{}.db", unique_suffix()))
            .to_string_lossy()
            .to_string();
        {
            let store = LibsqlStorage::new(LibsqlConfig {
                url: path.clone(),
                auth_token: None,
            })
            .await
            .unwrap();
            run_webui_storage_checks(&store).await;
            store
                .sync_webui_chats("user-a", &[], vec![chat_item("persist", 777)])
                .await
                .unwrap();
            store
                .insert_share("user-a", "share-p", "hash-p", "P", "{\"title\":\"P\"}", 5)
                .await
                .unwrap();
        }

        let reopened = LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap();
        let rows = reopened
            .sync_webui_chats("user-a", &[], vec![])
            .await
            .unwrap();
        assert!(
            rows.iter()
                .any(|r| r.id == "persist" && r.updated_at == 777)
        );
        assert!(
            reopened
                .get_active_share_by_token_hash("hash-p")
                .await
                .unwrap()
                .is_some()
        );

        drop(reopened);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{path}{suffix}"));
        }
    }
}
