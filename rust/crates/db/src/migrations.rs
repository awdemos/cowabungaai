//! Embedded SQL migrations run through libsql.

use libsql::TransactionBehavior;

use crate::error::StorageError;

/// A single migration: version, name, and SQL body.
#[derive(Debug, Clone)]
pub struct Migration {
    pub version: String,
    pub name: String,
    pub sql: String,
}

/// All embedded migrations in version order.
pub fn migrations() -> Vec<Migration> {
    vec![
        Migration {
            version: "1".to_string(),
            name: "initial_schema".to_string(),
            sql: include_str!("../../../migrations/refinery/V1__initial_schema.sql").to_string(),
        },
        Migration {
            version: "2".to_string(),
            name: "reconcile_assistant_table".to_string(),
            sql: include_str!("../../../migrations/refinery/V2__reconcile_assistant_table.sql")
                .to_string(),
        },
        Migration {
            version: "3".to_string(),
            name: "webui_pack2".to_string(),
            sql: include_str!("../../../migrations/refinery/V3__webui_pack2.sql").to_string(),
        },
        Migration {
            version: "4".to_string(),
            name: "webui_pack3".to_string(),
            sql: include_str!("../../../migrations/refinery/V4__webui_pack3.sql").to_string(),
        },
        Migration {
            version: "5".to_string(),
            name: "webui_sessions".to_string(),
            sql: include_str!("../../../migrations/refinery/V5__webui_sessions.sql").to_string(),
        },
        Migration {
            version: "6".to_string(),
            name: "platform_hardening".to_string(),
            sql: include_str!("../../../migrations/refinery/V6__platform_hardening.sql")
                .to_string(),
        },
    ]
}

/// Run migrations on a libsql connection, tracking applied versions in
/// `cowabunga_schema_migrations`. Each migration's DDL and version row insert
/// run in one `IMMEDIATE` transaction with the applied-version check inside
/// that transaction, so concurrent initializers never double-apply a version.
pub async fn run_migrations(conn: &mut libsql::Connection) -> Result<Vec<String>, StorageError> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS cowabunga_schema_migrations (
            version TEXT PRIMARY KEY,
            applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
            name TEXT
        )",
        (),
    )
    .await?;

    let mut newly_applied = Vec::new();
    for migration in migrations() {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let step: Result<bool, libsql::Error> = async {
            let mut rows = tx
                .query(
                    "SELECT 1 FROM cowabunga_schema_migrations WHERE version = ?1",
                    libsql::params![migration.version.clone()],
                )
                .await?;
            let already_applied = rows.next().await?.is_some();
            drop(rows);
            if already_applied {
                return Ok(false);
            }

            tx.execute_batch(&migration.sql).await?;
            tx.execute(
                "INSERT INTO cowabunga_schema_migrations (version, name) VALUES (?1, ?2)",
                libsql::params![migration.version.clone(), migration.name.clone()],
            )
            .await?;
            Ok(true)
        }
        .await;

        match step {
            Ok(true) => {
                tx.commit().await?;
                newly_applied.push(migration.version.clone());
                tracing::info!(version = %migration.version, name = %migration.name, "applied migration");
            }
            Ok(false) => {
                tx.rollback().await?;
            }
            Err(err) => {
                let _ = tx.rollback().await;
                return Err(StorageError::from(err));
            }
        }
    }

    Ok(newly_applied)
}
