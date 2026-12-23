//! Turso/libSQL adapter for the storage seam.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use libsql::{Builder, TransactionBehavior};
use sha2::Digest;

use crate::error::StorageError;
use crate::migrations::run_migrations;
use crate::storage::{ApiKeyRecord, ApiKeySummary, MAX_ACTIVE_KEYS_PER_USER, Storage};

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
            assert_eq!(total, 2, "trial {trial} expected exactly 2 migration rows");
            assert_eq!(distinct, 2);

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
}
