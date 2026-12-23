//! CowabungaAI API entry point.
//!
//! Storage and API key rules:
//! - `COWABUNGA_DEV_MODE` enables explicit dev mode when set to `1` or `true`
//!   (case-insensitive). If unset, `DEV` is consulted the same way. Dev mode is
//!   disabled by default.
//! - `TURSO_URL` with `libsql://` or `https://` uses remote TLS libSQL storage
//!   (optional `TURSO_AUTH_TOKEN`). A value without `://` (and not `:memory:`)
//!   uses local-file `LibsqlStorage` with migrations. Both paths seed
//!   `COWABUNGA_API_KEY` (SHA-256 hex hash in `api_keys.key_hash` plus a `users`
//!   row) when `COWABUNGA_API_KEY` is non-empty, so `test-key` is never added.
//! - `http://` and any other non-TLS `://` scheme, or an unset `TURSO_URL`, never
//!   get passed to `Builder::new_local` (no local file named after a URL) and
//!   never start an open server:
//!   - Dev mode (`COWABUNGA_DEV_MODE=1`): uses `MemoryStorage` seeded with
//!     `test-key` plus `COWABUNGA_API_KEY` if also set, with a distinct
//!     `user_id` principal per key.
//!   - Non-dev mode with non-empty `COWABUNGA_API_KEY`: uses `MemoryStorage`
//!     seeded ONLY with `COWABUNGA_API_KEY` (`test-key` returns 401). Ephemeral
//!     in-memory storage is used for keys/threads; set `TURSO_URL` for durable
//!     API keys. `COWABUNGA_ALLOW_INMEMORY=1` (or
//!     `COWABUNGA_ALLOW_MEMORY_STORAGE=1`) is accepted as an explicit opt-in
//!     marker but never substitutes for a key or dev mode.
//!   - Non-dev mode without `COWABUNGA_API_KEY`: fails closed with `Err` at
//!     startup.
//!
//! Model and bind rules:
//! - Registers `COWABUNGA_MODEL` (default `ThinkingCap-Qwen4-35B-A3B-Q4_K_M`)
//!   backed by `OpenAiCompatBackend` at `COWABUNGA_MODEL_BASE_URL` (default
//!   `http://127.0.0.1:8330/v1`), sending `COWABUNGA_UPSTREAM_MODEL` (defaults to
//!   `COWABUNGA_MODEL`) upstream via model mapping, with `COWABUNGA_MODEL_API_KEY`
//!   (default `qwen4`).
//! - `stub-model` is registered only in dev mode or when `COWABUNGA_ENABLE_STUB`
//!   is `1`/`true`.
//! - Optional gRPC models: `COWABUNGA_GRPC_MODELS` (`name=endpoint,...`) and/or
//!   `COWABUNGA_GRPC_MODEL_ENDPOINT` with `COWABUNGA_GRPC_MODEL` (default model
//!   name `llama-cpp-python`) register `GrpcBackend` channels with a bounded
//!   non-fatal startup connect and per-model dispatch through `model_backends`.
//! - Bind address: `COWABUNGA_BIND` if non-empty, else `0.0.0.0:$PORT` if `PORT`
//!   is set non-empty, else `0.0.0.0:8080`.

use std::env;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use cowabunga_api::backend::{Backend, GrpcBackend, OpenAiCompatBackend};
use cowabunga_api::router::router;
use cowabunga_api::state::AppState;
use cowabunga_db::storage::ApiKeyRecord;
use cowabunga_db::{LibsqlConfig, LibsqlStorage, MemoryStorage, Storage};
use cowabunga_models::ModelRegistry;
use cowabunga_models::config::Model;
use sha2::{Digest, Sha256};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,cowabunga_api=debug".into()),
        )
        .with(tracing_subscriber::fmt::layer().json())
        .init();

    tracing::info!("CowabungaAI API starting");

    let dev_mode = dev_mode_from_env();
    let storage_env = StorageEnv::from_env(dev_mode);
    let storage = build_storage(&storage_env).await?;

    let model_env = ModelEnv::from_env(dev_mode);
    let setup = build_model_setup(&model_env).await;
    let model_names: Vec<&str> = setup.registry.iter().map(|m| m.name.as_str()).collect();
    tracing::info!(models = ?model_names, "configured model registry");

    let state = Arc::new(setup.into_state(storage));
    let app = router(state);

    let bind_addr = resolve_bind_addr(env::var("COWABUNGA_BIND").ok(), env::var("PORT").ok());
    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(listener, app).await?;

    Ok(())
}

fn flag_value(value: Option<&str>) -> bool {
    value
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|s| s == "1" || s == "true")
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn dev_mode_from_env() -> bool {
    match env::var("COWABUNGA_DEV_MODE") {
        Ok(v) => flag_value(Some(&v)),
        Err(_) => flag_value(env::var("DEV").ok().as_deref()),
    }
}

fn resolve_bind_addr(bind: Option<String>, port: Option<String>) -> String {
    if let Some(bind) = non_empty(bind) {
        return bind;
    }
    if let Some(port) = non_empty(port) {
        return format!("0.0.0.0:{port}");
    }
    "0.0.0.0:8080".to_string()
}

/// Returns `(key_id, user_id, sha256_hex)`. Principal identity is derived from
/// key identity so distinct API keys never share a `user_id`.
fn key_material(raw_key: &str) -> (String, String, String) {
    let hash = hex::encode(Sha256::digest(raw_key.as_bytes()));
    let prefix = &hash[..24];
    (format!("key-{prefix}"), format!("user-{prefix}"), hash)
}

#[derive(Debug, Clone)]
pub(crate) struct StorageEnv {
    pub turso_url: Option<String>,
    pub turso_auth_token: Option<String>,
    pub api_key: Option<String>,
    pub dev_mode: bool,
    pub allow_inmemory: bool,
}

impl StorageEnv {
    pub fn from_env(dev_mode: bool) -> Self {
        Self {
            turso_url: non_empty(env::var("TURSO_URL").ok()),
            turso_auth_token: non_empty(env::var("TURSO_AUTH_TOKEN").ok()),
            api_key: non_empty(env::var("COWABUNGA_API_KEY").ok()),
            dev_mode,
            allow_inmemory: flag_value(env::var("COWABUNGA_ALLOW_INMEMORY").ok().as_deref())
                || flag_value(env::var("COWABUNGA_ALLOW_MEMORY_STORAGE").ok().as_deref()),
        }
    }
}

async fn build_memory_storage(api_key: Option<&str>, include_test_key: bool) -> MemoryStorage {
    let storage = MemoryStorage::new();
    let mut seen_test_key = false;
    if include_test_key {
        let (id, user_id, _) = key_material("test-key");
        storage
            .add_api_key(
                "test-key".to_string(),
                ApiKeyRecord {
                    id,
                    user_id,
                    name: "dev-test".to_string(),
                },
            )
            .await;
        seen_test_key = true;
    }
    if let Some(key) = api_key.filter(|k| !k.is_empty()) {
        if !(seen_test_key && key == "test-key") {
            let (id, user_id, _) = key_material(key);
            storage
                .add_api_key(
                    key.to_string(),
                    ApiKeyRecord {
                        id,
                        user_id,
                        name: "env".to_string(),
                    },
                )
                .await;
        }
    }
    storage
}

async fn seed_libsql_api_key(
    url: &str,
    auth_token: Option<&str>,
    remote: bool,
    raw_key: &str,
) -> anyhow::Result<()> {
    let db = if remote {
        libsql::Builder::new_remote(url.to_string(), auth_token.unwrap_or("").to_string())
            .build()
            .await
            .context("failed to open remote libSQL database for API key seeding")?
    } else {
        libsql::Builder::new_local(url)
            .build()
            .await
            .context("failed to open local libSQL database for API key seeding")?
    };
    let mut conn = db.connect()?;
    cowabunga_db::migrations::run_migrations(&mut conn)
        .await
        .context("failed to ensure libSQL schema before API key seeding")?;

    let (key_id, user_id, key_hash) = key_material(raw_key);
    let email = format!("{key_id}@api-keys.cowabungaai.local");
    conn.execute(
        "INSERT INTO users (id, email, is_active) VALUES (?1, ?2, TRUE) ON CONFLICT(id) DO NOTHING",
        libsql::params![user_id.clone(), email],
    )
    .await
    .context("failed to upsert API key user row")?;
    conn.execute(
        "INSERT INTO api_keys (id, user_id, key_hash, name, is_active) \
         VALUES (?1, ?2, ?3, 'env', TRUE) \
         ON CONFLICT(id) DO UPDATE SET \
             user_id = excluded.user_id, key_hash = excluded.key_hash, \
             name = excluded.name, is_active = TRUE",
        libsql::params![key_id, user_id, key_hash],
    )
    .await
    .context("failed to upsert hashed API key")?;
    Ok(())
}

pub(crate) async fn build_storage(cfg: &StorageEnv) -> anyhow::Result<Arc<dyn Storage>> {
    let turso_url = non_empty(cfg.turso_url.clone());
    match turso_url.as_deref() {
        Some(url) if url.starts_with("libsql://") || url.starts_with("https://") => {
            tracing::info!(%url, "using remote libSQL storage");
            let storage = LibsqlStorage::new(LibsqlConfig {
                url: url.to_string(),
                auth_token: cfg.turso_auth_token.clone(),
            })
            .await?;
            if let Some(key) = non_empty(cfg.api_key.clone()) {
                seed_libsql_api_key(url, cfg.turso_auth_token.as_deref(), true, &key).await?;
            }
            Ok(Arc::new(storage))
        }
        Some(url) if !url.contains("://") && url != ":memory:" => {
            tracing::info!(%url, "using local-file libSQL storage");
            let storage = LibsqlStorage::new(LibsqlConfig {
                url: url.to_string(),
                auth_token: None,
            })
            .await?;
            if let Some(key) = non_empty(cfg.api_key.clone()) {
                seed_libsql_api_key(url, None, false, &key).await?;
            }
            Ok(Arc::new(storage))
        }
        _ => {
            if let Some(url) = turso_url.as_deref().filter(|u| u.contains("://")) {
                tracing::warn!(
                    %url,
                    "TURSO_URL uses a non-TLS or unsupported scheme; libSQL remote requires libsql:// or https://"
                );
            }
            if cfg.dev_mode {
                tracing::warn!(
                    "dev mode in-memory storage active with test-key credential; do not use in production"
                );
                let key = non_empty(cfg.api_key.clone());
                let storage = build_memory_storage(key.as_deref(), true).await;
                return Ok(Arc::new(storage));
            }
            if let Some(key) = non_empty(cfg.api_key.clone()) {
                tracing::warn!(
                    "using ephemeral non-dev in-memory storage seeded only with COWABUNGA_API_KEY"
                );
                let storage = build_memory_storage(Some(&key), false).await;
                return Ok(Arc::new(storage));
            }
            if cfg.allow_inmemory {
                anyhow::bail!(
                    "fail-closed startup: COWABUNGA_ALLOW_INMEMORY requires a non-empty COWABUNGA_API_KEY outside COWABUNGA_DEV_MODE=1"
                );
            }
            anyhow::bail!(
                "fail-closed startup: no usable TURSO_URL (expected local file path, libsql://, or https://) and COWABUNGA_API_KEY is not set; set COWABUNGA_API_KEY or explicitly enable COWABUNGA_DEV_MODE=1"
            )
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ModelEnv {
    pub model: String,
    pub base_url: String,
    pub upstream_model: String,
    pub api_key: Option<String>,
    pub dev_mode: bool,
    pub enable_stub: bool,
    pub grpc_endpoints: Vec<(String, String)>,
}

impl ModelEnv {
    pub fn from_env(dev_mode: bool) -> Self {
        let model = non_empty(env::var("COWABUNGA_MODEL").ok())
            .unwrap_or_else(|| "ThinkingCap-Qwen4-35B-A3B-Q4_K_M".to_string());
        let upstream_model =
            non_empty(env::var("COWABUNGA_UPSTREAM_MODEL").ok()).unwrap_or_else(|| model.clone());
        let base_url = non_empty(env::var("COWABUNGA_MODEL_BASE_URL").ok())
            .unwrap_or_else(|| "http://127.0.0.1:8330/v1".to_string());
        let api_key = Some(
            non_empty(env::var("COWABUNGA_MODEL_API_KEY").ok())
                .unwrap_or_else(|| "qwen4".to_string()),
        );
        let enable_stub = flag_value(env::var("COWABUNGA_ENABLE_STUB").ok().as_deref());

        let mut grpc_endpoints: Vec<(String, String)> = Vec::new();
        if let Some(list) = non_empty(env::var("COWABUNGA_GRPC_MODELS").ok()) {
            for pair in list.split(',') {
                if let Some((name, url)) = pair.split_once('=') {
                    if let (Some(name), Some(url)) = (
                        non_empty(Some(name.to_string())),
                        non_empty(Some(url.to_string())),
                    ) {
                        if !grpc_endpoints.iter().any(|(existing, _)| existing == &name) {
                            grpc_endpoints.push((name, url));
                        }
                    }
                }
            }
        }
        if let Some(url) = non_empty(env::var("COWABUNGA_GRPC_MODEL_ENDPOINT").ok()) {
            let name = non_empty(env::var("COWABUNGA_GRPC_MODEL").ok())
                .unwrap_or_else(|| "llama-cpp-python".to_string());
            if !grpc_endpoints.iter().any(|(existing, _)| existing == &name) {
                grpc_endpoints.push((name, url));
            }
        }

        Self {
            model,
            base_url,
            upstream_model,
            api_key,
            dev_mode,
            enable_stub,
            grpc_endpoints,
        }
    }
}

pub(crate) struct ModelSetup {
    pub registry: ModelRegistry,
    pub default_backend: Arc<OpenAiCompatBackend>,
    pub per_model: Vec<(String, Arc<dyn Backend>)>,
}

impl ModelSetup {
    pub fn into_state(self, storage: Arc<dyn Storage>) -> AppState {
        let mut state =
            AppState::new(storage, Arc::new(self.registry)).with_backend(self.default_backend);
        for (model, backend) in self.per_model {
            state = state.with_model_backend(model, backend);
        }
        state
    }
}

pub(crate) async fn build_model_setup(cfg: &ModelEnv) -> ModelSetup {
    let mut registry = ModelRegistry::new();
    if cfg.dev_mode || cfg.enable_stub {
        registry.add(Model {
            name: "stub-model".to_string(),
            backend: "stub".to_string(),
        });
    }

    let http_backend = OpenAiCompatBackend::new(
        cfg.base_url.clone(),
        cfg.upstream_model.clone(),
        cfg.api_key.clone(),
    )
    .with_model_mapping(cfg.model.clone(), cfg.upstream_model.clone());
    let http_arc = Arc::new(http_backend);
    registry.add(Model {
        name: cfg.model.clone(),
        backend: "openai-compat".to_string(),
    });
    let mut per_model: Vec<(String, Arc<dyn Backend>)> =
        vec![(cfg.model.clone(), http_arc.clone() as Arc<dyn Backend>)];

    if !cfg.grpc_endpoints.is_empty() {
        let mut grpc = GrpcBackend::new();
        let mut registered_names: Vec<String> = Vec::new();
        for (name, dst) in &cfg.grpc_endpoints {
            let endpoint = match dst.parse::<tonic::transport::Endpoint>() {
                Ok(ep) => ep.connect_timeout(Duration::from_secs(5)),
                Err(err) => {
                    tracing::warn!(model = %name, url = %dst, error = %err, "invalid gRPC model endpoint URL");
                    continue;
                }
            };
            match tokio::time::timeout(
                Duration::from_secs(6),
                grpc.register(name.clone(), endpoint),
            )
            .await
            {
                Ok(Ok(())) => {
                    registry.add(Model {
                        name: name.clone(),
                        backend: "grpc".to_string(),
                    });
                    registered_names.push(name.clone());
                }
                Ok(Err(err)) => {
                    tracing::warn!(model = %name, url = %dst, error = %err, "gRPC model backend connect failed; model skipped");
                }
                Err(_) => {
                    tracing::warn!(model = %name, url = %dst, "gRPC model backend connect timed out; model skipped");
                }
            }
        }
        if !registered_names.is_empty() {
            let grpc_arc = Arc::new(grpc);
            for name in registered_names {
                per_model.push((name, grpc_arc.clone() as Arc<dyn Backend>));
            }
        }
    }

    ModelSetup {
        registry,
        default_backend: http_arc,
        per_model,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode, header};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    fn memory_test_router(storage: Arc<dyn Storage>) -> axum::Router {
        let mut registry = ModelRegistry::new();
        registry.add(Model {
            name: "stub-model".to_string(),
            backend: "stub".to_string(),
        });
        router(Arc::new(AppState::new(storage, Arc::new(registry))))
    }

    async fn get_status(app: &axum::Router, uri: &str, key: Option<&str>) -> StatusCode {
        let mut builder = Request::get(uri);
        if let Some(k) = key {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {k}"));
        }
        app.clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    async fn post_json(
        app: &axum::Router,
        uri: &str,
        key: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let resp = app
            .clone()
            .oneshot(
                Request::post(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn storage_env(turso_url: Option<&str>, api_key: Option<&str>, dev_mode: bool) -> StorageEnv {
        StorageEnv {
            turso_url: turso_url.map(str::to_string),
            turso_auth_token: None,
            api_key: api_key.map(str::to_string),
            dev_mode,
            allow_inmemory: false,
        }
    }

    fn temp_db_path(label: &str) -> String {
        std::env::temp_dir()
            .join(format!("cb-api-{label}-{}.db", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .to_string()
    }

    fn remove_db_files(path: &str) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{path}{suffix}"));
        }
    }

    #[test]
    fn key_material_gives_distinct_principals_per_key() {
        let (id1, user1, _) = key_material("key-one");
        let (id2, user2, _) = key_material("key-two");
        assert_ne!(id1, id2);
        assert_ne!(user1, user2);
        assert_eq!(key_material("key-one").1, user1);
    }

    #[test]
    fn bind_address_prefers_cowabunga_bind_then_port_then_default() {
        assert_eq!(
            resolve_bind_addr(Some("127.0.0.1:9999".into()), Some("7777".into())),
            "127.0.0.1:9999"
        );
        assert_eq!(resolve_bind_addr(None, Some("7777".into())), "0.0.0.0:7777");
        assert_eq!(resolve_bind_addr(Some(" ".into()), None), "0.0.0.0:8080");
    }

    #[tokio::test]
    async fn non_dev_memory_with_custom_key_accepts_custom_and_rejects_test_key() {
        let storage = build_storage(&storage_env(None, Some("custom-secret"), false))
            .await
            .expect("memory fallback with env key must succeed");
        let app = memory_test_router(storage);
        assert_eq!(
            get_status(&app, "/openai/v1/models", Some("custom-secret")).await,
            StatusCode::OK
        );
        assert_eq!(
            get_status(&app, "/openai/v1/models", Some("test-key")).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            get_status(&app, "/openai/v1/models", None).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn non_dev_http_turso_url_never_becomes_local_file_and_rejects_test_key() {
        let url = "http://turso.cowabungaai.svc.cluster.local:8080";
        let storage = build_storage(&storage_env(Some(url), Some("custom-only"), false))
            .await
            .expect("http TURSO_URL with env key uses memory fallback");
        let app = memory_test_router(storage);
        assert_eq!(
            get_status(&app, "/openai/v1/models", Some("custom-only")).await,
            StatusCode::OK
        );
        assert_eq!(
            get_status(&app, "/openai/v1/models", Some("test-key")).await,
            StatusCode::UNAUTHORIZED
        );
        assert!(!std::path::Path::new(url).exists());
        assert!(!std::path::Path::new("http:").exists());

        let err = build_storage(&storage_env(Some(url), None, false)).await;
        assert!(
            err.is_err(),
            "http TURSO_URL without env key must fail closed"
        );
    }

    #[tokio::test]
    async fn non_dev_without_key_or_usable_storage_fails_closed() {
        assert!(
            build_storage(&storage_env(None, None, false))
                .await
                .is_err()
        );
        assert!(
            build_storage(&storage_env(None, Some("   "), false))
                .await
                .is_err()
        );
        let mut cfg = storage_env(None, None, false);
        cfg.allow_inmemory = true;
        assert!(build_storage(&cfg).await.is_err());
    }

    #[tokio::test]
    async fn dev_mode_seeds_test_key_with_distinct_principal_from_custom_key() {
        let storage = build_storage(&storage_env(None, Some("custom-dev-key"), true))
            .await
            .expect("dev memory storage must succeed");
        let test_rec = storage.get_api_key("test-key").await.unwrap();
        let env_rec = storage.get_api_key("custom-dev-key").await.unwrap();
        assert_ne!(test_rec.user_id, env_rec.user_id);
        assert_ne!(test_rec.id, env_rec.id);

        let app = memory_test_router(storage);
        assert_eq!(
            get_status(&app, "/openai/v1/models", Some("test-key")).await,
            StatusCode::OK
        );
        assert_eq!(
            get_status(&app, "/openai/v1/models", Some("custom-dev-key")).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn libsql_local_seeds_hashed_key_and_persists_across_reopen() {
        let path = temp_db_path("persist");
        let storage = build_storage(&storage_env(Some(&path), Some("libsql-custom-key"), false))
            .await
            .expect("libSQL local storage must initialize and seed key");
        let record = storage.get_api_key("libsql-custom-key").await.unwrap();
        assert!(record.user_id.starts_with("user-"));
        assert!(storage.get_api_key("test-key").await.is_err());

        let app = memory_test_router(storage.clone());
        assert_eq!(
            get_status(&app, "/openai/v1/models", Some("libsql-custom-key")).await,
            StatusCode::OK
        );
        assert_eq!(
            get_status(&app, "/openai/v1/models", Some("test-key")).await,
            StatusCode::UNAUTHORIZED
        );
        drop(app);
        drop(storage);

        // Reopen without seeding env key: key must already be persisted in DB.
        let reopened = build_storage(&storage_env(Some(&path), None, false))
            .await
            .expect("reopen existing libSQL file");
        let app2 = memory_test_router(reopened);
        assert_eq!(
            get_status(&app2, "/openai/v1/models", Some("libsql-custom-key")).await,
            StatusCode::OK
        );
        assert_eq!(
            get_status(&app2, "/openai/v1/models", Some("test-key")).await,
            StatusCode::UNAUTHORIZED
        );
        drop(app2);
        remove_db_files(&path);
    }

    #[tokio::test]
    async fn libsql_two_seeded_keys_enforce_distinct_users_and_thread_bola() {
        let path = temp_db_path("bola");
        let first = build_storage(&storage_env(Some(&path), Some("libsql-key-a"), false))
            .await
            .unwrap();
        let storage = build_storage(&storage_env(Some(&path), Some("libsql-key-b"), false))
            .await
            .unwrap();
        drop(first);

        let rec_a = storage.get_api_key("libsql-key-a").await.unwrap();
        let rec_b = storage.get_api_key("libsql-key-b").await.unwrap();
        assert_ne!(rec_a.user_id, rec_b.user_id);

        let mut registry = ModelRegistry::new();
        registry.add(Model {
            name: "stub-model".to_string(),
            backend: "stub".to_string(),
        });
        let app = router(Arc::new(AppState::new(storage, Arc::new(registry))));

        let (st, thread) = post_json(
            &app,
            "/openai/v1/threads",
            "libsql-key-a",
            json!({"metadata": {"owner": "a"}}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let tid = thread["id"].as_str().unwrap();

        assert_eq!(
            get_status(
                &app,
                &format!("/openai/v1/threads/{tid}"),
                Some("libsql-key-b")
            )
            .await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get_status(
                &app,
                &format!("/openai/v1/threads/{tid}"),
                Some("libsql-key-a")
            )
            .await,
            StatusCode::OK
        );

        drop(app);
        remove_db_files(&path);
    }

    #[tokio::test]
    async fn model_setup_non_dev_excludes_stub_and_maps_upstream_model() {
        let cfg = ModelEnv {
            model: "public-alias".to_string(),
            base_url: "http://127.0.0.1:59999/v1".to_string(),
            upstream_model: "upstream-model-id".to_string(),
            api_key: Some("qwen4".to_string()),
            dev_mode: false,
            enable_stub: false,
            grpc_endpoints: Vec::new(),
        };
        let setup = build_model_setup(&cfg).await;
        assert!(setup.registry.get("stub-model").is_none());
        assert_eq!(
            setup.registry.get("public-alias").unwrap().backend,
            "openai-compat"
        );

        let request = cowabunga_api::types::chat::ChatCompletionRequest {
            model: "public-alias".to_string(),
            messages: vec![cowabunga_api::types::chat::ChatMessage {
                role: "user".to_string(),
                content: Some(json!("hello")),
                name: None,
                extra: Default::default(),
            }],
            stream: false,
            max_tokens: Some(8),
            max_completion_tokens: None,
            temperature: None,
            top_p: None,
            stop: None,
            functions: None,
            stream_options: None,
            extra: Default::default(),
        };
        let body = setup.default_backend.build_body(&request, false);
        assert_eq!(body["model"], json!("upstream-model-id"));

        let storage = build_storage(&storage_env(None, Some("env-only"), false))
            .await
            .unwrap();
        let state = setup.into_state(storage);
        assert!(state.model_backends.contains_key("public-alias"));
        let app = router(Arc::new(state));
        let resp = app
            .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let health: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(health["models_loaded"], json!(1));

        let mut dev_cfg = cfg.clone();
        dev_cfg.dev_mode = true;
        let dev_setup = build_model_setup(&dev_cfg).await;
        assert!(dev_setup.registry.get("stub-model").is_some());

        let mut stub_cfg = cfg;
        stub_cfg.enable_stub = true;
        let stub_setup = build_model_setup(&stub_cfg).await;
        assert!(stub_setup.registry.get("stub-model").is_some());
    }

    #[tokio::test]
    async fn grpc_model_setup_routes_chat_via_router_with_repeater() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        tokio::spawn(async move {
            cowabunga_repeater::serve(addr).await.unwrap();
        });
        tokio::time::sleep(Duration::from_millis(150)).await;

        let cfg = ModelEnv {
            model: "http-model".to_string(),
            base_url: "http://127.0.0.1:59999/v1".to_string(),
            upstream_model: "http-model".to_string(),
            api_key: Some("qwen4".to_string()),
            dev_mode: false,
            enable_stub: false,
            grpc_endpoints: vec![("grpc-model".to_string(), format!("http://{addr}"))],
        };
        let setup = build_model_setup(&cfg).await;
        assert!(setup.registry.get("grpc-model").is_some());
        assert_eq!(setup.registry.get("grpc-model").unwrap().backend, "grpc");

        let storage = build_storage(&storage_env(None, Some("grpc-key"), false))
            .await
            .unwrap();
        let app = router(Arc::new(setup.into_state(storage)));

        let (st, body) = post_json(
            &app,
            "/openai/v1/chat/completions",
            "grpc-key",
            json!({
                "model": "grpc-model",
                "messages": [{"role": "user", "content": "hello gRPC"}],
                "stream": false,
                "max_tokens": 16
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "body: {body}");
        assert!(
            body["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("")
                .contains("hello gRPC")
        );

        let (st, err_body) = post_json(
            &app,
            "/openai/v1/chat/completions",
            "grpc-key",
            json!({
                "model": "not-registered-model",
                "messages": [{"role": "user", "content": "hi"}],
                "stream": false
            }),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert!(err_body["error"]["message"].is_string());
    }
}
