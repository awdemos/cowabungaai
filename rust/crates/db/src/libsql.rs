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
    ApiKeyRecord, ApiKeySummary, MAX_ACTIVE_KEYS_PER_USER, MAX_WEBUI_CHATS_RETURNED,
    MAX_WEBUI_DOCUMENTS_PER_USER, ShareRow, Storage, WebuiChatRow, WebuiChatWrite, WebuiDocRow,
};

/// Busy timeout applied to every local libSQL connection so concurrent
/// writers/migrators wait for locks instead of failing with `database is locked`.
pub const LOCAL_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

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
                "SELECT id, user_id, name FROM api_keys WHERE key_hash = ? AND is_active = TRUE AND (expires_at IS NULL OR expires_at > datetime('now'))",
                [hash],
            )
            .await?;

        let row = rows.next().await?.ok_or(StorageError::NotFound)?;
        Ok(ApiKeyRecord {
            id: row.get(0)?,
            user_id: row.get(1)?,
            name: row.get(2)?,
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
                "SELECT id, name, CAST(created_at AS TEXT), CAST(last_used_at AS TEXT), is_active \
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
        let conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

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
            tx.rollback().await?;
            return Err(StorageError::Conflict(
                "Active API key limit reached (50). Revoke unused keys first.".to_string(),
            ));
        }

        let email = format!("{user_id}@api-keys.cowabungaai.local");
        let step: Result<(), libsql::Error> = async {
            tx.execute(
                "INSERT INTO users (id, email, is_active) VALUES (?1, ?2, TRUE) ON CONFLICT(id) DO NOTHING",
                libsql::params![user_id.to_string(), email],
            )
            .await?;
            tx.execute(
                "INSERT INTO api_keys (id, user_id, key_hash, name, is_active) \
                 VALUES (?1, ?2, ?3, ?4, TRUE)",
                libsql::params![
                    key_id.to_string(),
                    user_id.to_string(),
                    key_hash.to_string(),
                    name.to_string()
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
                Err(StorageError::from(err))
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

    async fn insert_share(
        &self,
        user_id: &str,
        id: &str,
        token_hash: &str,
        title: &str,
        payload_json: &str,
        created_at_ms: i64,
    ) -> Result<(), StorageError> {
        let conn = self.connect()?;
        conn.execute(
            "INSERT INTO webui_shares (id, token_hash, user_id, title, payload, created_at, is_active) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)",
            libsql::params![
                id.to_string(),
                token_hash.to_string(),
                user_id.to_string(),
                title.to_string(),
                payload_json.to_string(),
                created_at_ms,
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
                "SELECT id, user_id, title, payload, created_at, is_active \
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
                "SELECT id, user_id, title, payload, created_at, is_active \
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
        let changed = conn
            .execute(
                "DELETE FROM webui_documents WHERE user_id = ?1 AND id = ?2",
                libsql::params![user_id.to_string(), id.to_string()],
            )
            .await?;
        Ok(changed > 0)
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
            store
                .delete_webui_document("user-a", "doc-other-user")
                .await
                .unwrap()
                == false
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
