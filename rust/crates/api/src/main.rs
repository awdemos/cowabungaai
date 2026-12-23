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
//!   - Non-dev mode requires explicit opt-in `COWABUNGA_ALLOW_INMEMORY=1` (or
//!     alias `COWABUNGA_ALLOW_MEMORY_STORAGE=1`, `1`/`true` case-insensitive)
//!     AND non-empty `COWABUNGA_API_KEY` to start ephemeral `MemoryStorage`
//!     seeded ONLY with `COWABUNGA_API_KEY` (`test-key` returns 401). Never
//!     automatic with `COWABUNGA_API_KEY` alone.
//!   - All other non-dev cases fail closed with `Err` at startup naming
//!     `TURSO_URL` (local file path, `libsql://`, or `https://`), the
//!     `COWABUNGA_API_KEY` requirement, and `COWABUNGA_ALLOW_INMEMORY=1` or
//!     `COWABUNGA_DEV_MODE=1` escape hatches.
//! - libSQL env-bootstrap rows use `name = 'env-bootstrap'`: all rows share one
//!   canonical operator `user_id` (`user-operator` on fresh installs, otherwise
//!   the earliest existing bootstrap `user_id`) and that `users` row has
//!   `is_admin = TRUE`. Conflict updates never overwrite `is_active`
//!   (revocations survive restart). Seeding a new `COWABUNGA_API_KEY` revokes
//!   prior `env-bootstrap` rows with a different `key_hash` (operator-created
//!   keys with other names are never revoked).
//!   Omitting `COWABUNGA_API_KEY` on restart leaves stored keys untouched.
//!   One-shot operator recovery: `COWABUNGA_RESET_BOOTSTRAP_KEY=1` re-enables
//!   only the currently configured `COWABUNGA_API_KEY` bootstrap row; unset
//!   after recovery.
//!
//! Model and bind rules:
//! - `COWABUNGA_MODEL` (default `ThinkingCap-Qwen4-35B-A3B-Q4_K_M`) can be backed
//!   by an OpenAI-compatible HTTP server at `COWABUNGA_MODEL_BASE_URL` using
//!   `COWABUNGA_UPSTREAM_MODEL` (defaults to `COWABUNGA_MODEL`) as upstream model
//!   ID and `COWABUNGA_MODEL_API_KEY` (default `qwen4`), OR by gRPC.
//! - gRPC endpoints: `COWABUNGA_GRPC_MODELS` in exact format
//!   `name=http://host:port,...` (comma-separated `name=URI` pairs; URIs must
//!   start with `http://` or `https://`; bare `host:port` entries are rejected
//!   with a WARN and skipped) and/or `COWABUNGA_GRPC_MODEL_ENDPOINT` with
//!   `COWABUNGA_GRPC_MODEL` (default name `llama-cpp-python`). Each `name` is the
//!   public client-facing model ID registered in `model_registry` and looked up
//!   in `GrpcBackend` channels by `request.model`.
//! - Model ownership and HTTP interaction:
//!   - A name present in valid gRPC config owns that model ID: no competing
//!     `openai-compat` registry entry, `model_backends` mapping, or `/ready` HTTP
//!     probe is created for that name (even if `COWABUNGA_MODEL_BASE_URL` is set).
//!   - If `COWABUNGA_MODEL_BASE_URL` is unset/empty AND valid gRPC models exist,
//!     pure gRPC-only mode runs with NO loopback HTTP default model or probe.
//!   - If `COWABUNGA_MODEL_BASE_URL` is unset/empty and no valid gRPC models are
//!     configured, HTTP model falls back to local default
//!     `http://127.0.0.1:8330/v1` so local default runs still work.
//!   - If `COWABUNGA_MODEL_BASE_URL` is explicitly set non-empty and `COWABUNGA_MODEL`
//!     is not gRPC-owned, HTTP model registers under `COWABUNGA_MODEL` alongside
//!     any differently named gRPC models.
//!   - gRPC channels register via bounded non-fatal startup connect and are
//!     health-probed by `/ready` (`GrpcBackend::health_check`).
//! - Extra HTTP OpenAI-compatible models: `COWABUNGA_HTTP_MODELS` comma-separated
//!   `name=base_url` or `name=base_url@upstream_model` pairs (`base_url` must start
//!   with `http://` or `https://`; `upstream_model` defaults to `name`). Names owned
//!   by primary or gRPC config or already registered are skipped. Names in
//!   `COWABUNGA_MODEL_CONTEXTS` (`name=tokens`, 1024..=2097152) and
//!   `COWABUNGA_VISION_MODELS` (comma-separated model IDs) annotate `/openai/v1/models`
//!   with `context_window` and `capabilities` via `Pack3Runtime`.
//! - A background scheduler task (`spawn_scheduler`) runs due user schedules from
//!   KV every 15s once `AppState` is wrapped in `Arc`.
//! - `stub-model` is registered only in dev mode or when `COWABUNGA_ENABLE_STUB`
//!   is `1`/`true`.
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
    state
        .pack3
        .telemetry
        .start_background(Arc::clone(&state.storage));
    cowabunga_api::routes::pack3_schedules::spawn_scheduler(Arc::clone(&state));
    let app = router(state);

    let bind_addr = resolve_bind_addr(env::var("COWABUNGA_BIND").ok(), env::var("PORT").ok());
    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;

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
    pub reset_bootstrap_key: bool,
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
            reset_bootstrap_key: flag_value(
                env::var("COWABUNGA_RESET_BOOTSTRAP_KEY").ok().as_deref(),
            ),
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
                    scopes: Vec::new(),
                    allowed_models: Vec::new(),
                    allowed_cidrs: Vec::new(),
                    workspace_id: None,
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
                        scopes: Vec::new(),
                        allowed_models: Vec::new(),
                        allowed_cidrs: Vec::new(),
                        workspace_id: None,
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
    reset_bootstrap: bool,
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
    // Schema migrations must already have run (LibsqlStorage::new for local files,
    // or explicit remote migration init before seeding). Seed only in one tx.
    let conn = if remote {
        db.connect()?
    } else {
        cowabunga_db::libsql::connect_local(&db)?
    };
    let tx = conn
        .transaction_with_behavior(libsql::TransactionBehavior::Immediate)
        .await?;

    let (key_id, _, key_hash) = key_material(raw_key);
    let step: Result<(), libsql::Error> = async {
        let canonical_user_id = {
            let mut rows = tx
                .query(
                    "SELECT user_id FROM api_keys WHERE name = 'env-bootstrap' \
                     ORDER BY created_at ASC, id ASC LIMIT 1",
                    (),
                )
                .await?;
            let found = match rows.next().await? {
                Some(row) => row.get::<String>(0).ok(),
                None => None,
            };
            found
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "user-operator".to_string())
        };
        let email = format!("{canonical_user_id}@operator.cowabunga.local");
        tx.execute(
            "INSERT INTO users (id, email, is_active, is_admin) VALUES (?1, ?2, TRUE, TRUE) \
             ON CONFLICT(id) DO UPDATE SET is_admin = TRUE, is_active = TRUE",
            libsql::params![canonical_user_id.clone(), email],
        )
        .await?;
        tx.execute(
            "UPDATE api_keys SET user_id = ?1 WHERE name = 'env-bootstrap'",
            libsql::params![canonical_user_id.clone()],
        )
        .await?;
        tx.execute(
            "INSERT INTO api_keys (id, user_id, key_hash, name, is_active) \
             VALUES (?1, ?2, ?3, 'env-bootstrap', TRUE) \
             ON CONFLICT(id) DO UPDATE SET \
                 user_id = excluded.user_id, key_hash = excluded.key_hash, \
                 name = excluded.name",
            libsql::params![key_id.clone(), canonical_user_id, key_hash.clone()],
        )
        .await?;
        tx.execute(
            "UPDATE api_keys SET is_active = FALSE WHERE name = 'env-bootstrap' AND key_hash != ?1",
            libsql::params![key_hash],
        )
        .await?;
        if reset_bootstrap {
            tx.execute(
                "UPDATE api_keys SET is_active = TRUE WHERE id = ?1 AND name = 'env-bootstrap'",
                libsql::params![key_id],
            )
            .await?;
        }
        Ok(())
    }
    .await;

    match step {
        Ok(()) => tx.commit().await.map_err(anyhow::Error::from),
        Err(e) => {
            let _ = tx.rollback().await;
            Err(anyhow::Error::from(e)).context("failed to seed libSQL bootstrap API key")
        }
    }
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
                if cfg.reset_bootstrap_key {
                    tracing::warn!(
                        "COWABUNGA_RESET_BOOTSTRAP_KEY active: re-enabling current env bootstrap key"
                    );
                }
                // LibsqlStorage::new does not run migrations on remote URLs; run
                // migration init once here so seeding finds migrated tables.
                let rdb = libsql::Builder::new_remote(
                    url.to_string(),
                    cfg.turso_auth_token.clone().unwrap_or_default(),
                )
                .build()
                .await?;
                let mut rconn = rdb.connect()?;
                cowabunga_db::migrations::run_migrations(&mut rconn)
                    .await
                    .context("failed to initialize remote libSQL schema before seeding")?;
                seed_libsql_api_key(
                    url,
                    cfg.turso_auth_token.as_deref(),
                    true,
                    &key,
                    cfg.reset_bootstrap_key,
                )
                .await?;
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
                if cfg.reset_bootstrap_key {
                    tracing::warn!(
                        "COWABUNGA_RESET_BOOTSTRAP_KEY active: re-enabling current env bootstrap key"
                    );
                }
                seed_libsql_api_key(url, None, false, &key, cfg.reset_bootstrap_key).await?;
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
            let key = non_empty(cfg.api_key.clone());
            if cfg.allow_inmemory && key.is_some() {
                tracing::warn!(
                    "explicit COWABUNGA_ALLOW_INMEMORY opt-in: using ephemeral non-dev in-memory storage seeded only with COWABUNGA_API_KEY"
                );
                let storage = build_memory_storage(key.as_deref(), false).await;
                return Ok(Arc::new(storage));
            }
            anyhow::bail!(
                "fail-closed startup: TURSO_URL is unset or unsupported (expected local file path, libsql://, or https://) and non-dev ephemeral MemoryStorage requires non-empty COWABUNGA_API_KEY plus explicit COWABUNGA_ALLOW_INMEMORY=1; configure TURSO_URL, set COWABUNGA_ALLOW_INMEMORY=1 with COWABUNGA_API_KEY, or set COWABUNGA_DEV_MODE=1 for development"
            )
        }
    }
}

pub(crate) fn is_valid_grpc_uri(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn push_grpc_entry(list: &mut Vec<(String, String)>, name: String, url: String) {
    if !is_valid_grpc_uri(&url) {
        tracing::warn!(
            model = %name,
            url = %url,
            "rejecting gRPC model URI without http:// or https:// scheme (expected name=http://host:port)"
        );
        return;
    }
    if !list.iter().any(|(existing, _)| existing == &name) {
        list.push((name, url));
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ModelEnv {
    pub model: String,
    pub base_url: Option<String>,
    pub upstream_model: String,
    pub api_key: Option<String>,
    pub dev_mode: bool,
    pub enable_stub: bool,
    pub grpc_endpoints: Vec<(String, String)>,
    pub http_models: Vec<(String, String, String)>,
}

impl ModelEnv {
    pub fn from_env(dev_mode: bool) -> Self {
        Self::from_lookup(dev_mode, |key| env::var(key).ok())
    }

    pub(crate) fn from_lookup<F>(dev_mode: bool, get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let model = non_empty(get("COWABUNGA_MODEL"))
            .unwrap_or_else(|| "ThinkingCap-Qwen4-35B-A3B-Q4_K_M".to_string());
        let upstream_model =
            non_empty(get("COWABUNGA_UPSTREAM_MODEL")).unwrap_or_else(|| model.clone());
        let base_url = non_empty(get("COWABUNGA_MODEL_BASE_URL"));
        let api_key =
            Some(non_empty(get("COWABUNGA_MODEL_API_KEY")).unwrap_or_else(|| "qwen4".to_string()));
        let enable_stub = flag_value(get("COWABUNGA_ENABLE_STUB").as_deref());

        let mut grpc_endpoints: Vec<(String, String)> = Vec::new();
        if let Some(list) = non_empty(get("COWABUNGA_GRPC_MODELS")) {
            for pair in list.split(',') {
                let pair = pair.trim();
                if pair.is_empty() {
                    continue;
                }
                match pair.split_once('=') {
                    Some((name, url)) => {
                        if let (Some(name), Some(url)) = (
                            non_empty(Some(name.to_string())),
                            non_empty(Some(url.to_string())),
                        ) {
                            push_grpc_entry(&mut grpc_endpoints, name, url);
                        } else {
                            tracing::warn!(entry = %pair, "ignoring gRPC model entry with empty name or URI");
                        }
                    }
                    None => {
                        tracing::warn!(entry = %pair, "ignoring malformed COWABUNGA_GRPC_MODELS entry (expected name=http://host:port)");
                    }
                }
            }
        }
        if let Some(url) = non_empty(get("COWABUNGA_GRPC_MODEL_ENDPOINT")) {
            let name = non_empty(get("COWABUNGA_GRPC_MODEL"))
                .unwrap_or_else(|| "llama-cpp-python".to_string());
            push_grpc_entry(&mut grpc_endpoints, name, url);
        }

        let mut http_models: Vec<(String, String, String)> = Vec::new();
        if let Some(raw) = get("COWABUNGA_HTTP_MODELS") {
            for (name, rest) in cowabunga_api::pack3_runtime::parse_name_value_pairs(&raw) {
                let name_ok = !name.is_empty()
                    && !name
                        .chars()
                        .any(|c| c == '=' || c == ',' || c.is_whitespace());
                let (base_url, upstream) = match rest.rsplit_once('@') {
                    Some((b, u))
                        if b.starts_with("http")
                            && !u.is_empty()
                            && !u.contains('/')
                            && !u.chars().any(char::is_whitespace) =>
                    {
                        (b.trim().to_string(), u.trim().to_string())
                    }
                    _ => (rest.trim().to_string(), name.clone()),
                };
                if !name_ok
                    || !(base_url.starts_with("http://") || base_url.starts_with("https://"))
                {
                    tracing::warn!(entry = %name, "ignoring invalid COWABUNGA_HTTP_MODELS entry");
                    continue;
                }
                if !http_models.iter().any(|(n, _, _)| n == &name) {
                    http_models.push((name, base_url, upstream));
                }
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
            http_models,
        }
    }
}

pub(crate) struct ModelSetup {
    pub registry: ModelRegistry,
    pub default_backend: Option<Arc<OpenAiCompatBackend>>,
    pub per_model: Vec<(String, Arc<dyn Backend>)>,
}

impl ModelSetup {
    pub fn into_state(self, storage: Arc<dyn Storage>) -> AppState {
        let mut state = AppState::new(storage, Arc::new(self.registry));
        if let Some(http) = self.default_backend {
            state = state.with_backend(http);
        }
        for (model, backend) in self.per_model {
            state = state.with_model_backend(model, backend);
        }
        state
    }
}

fn http_base_url_to_register(cfg: &ModelEnv, valid_grpc_names: &[String]) -> Option<String> {
    match non_empty(cfg.base_url.clone()) {
        Some(url) => {
            if valid_grpc_names.iter().any(|n| n == &cfg.model) {
                None
            } else {
                Some(url)
            }
        }
        None => {
            if valid_grpc_names.is_empty() {
                Some("http://127.0.0.1:8330/v1".to_string())
            } else {
                None
            }
        }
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

    // Validate gRPC URIs here as well so direct ModelEnv construction cannot
    // register bare host:port entries or claim model ownership for invalid URIs.
    let mut valid_grpc: Vec<(String, String)> = Vec::new();
    for (name, url) in &cfg.grpc_endpoints {
        push_grpc_entry(&mut valid_grpc, name.clone(), url.clone());
    }
    let valid_grpc_names: Vec<String> = valid_grpc.iter().map(|(n, _)| n.clone()).collect();

    let http_base = http_base_url_to_register(cfg, &valid_grpc_names);
    let http_arc: Option<Arc<OpenAiCompatBackend>> = http_base.map(|base_url| {
        Arc::new(
            OpenAiCompatBackend::new(base_url, cfg.upstream_model.clone(), cfg.api_key.clone())
                .with_model_mapping(cfg.model.clone(), cfg.upstream_model.clone()),
        )
    });
    let mut per_model: Vec<(String, Arc<dyn Backend>)> = Vec::new();
    if let Some(http) = &http_arc {
        registry.add(Model {
            name: cfg.model.clone(),
            backend: "openai-compat".to_string(),
        });
        per_model.push((cfg.model.clone(), http.clone() as Arc<dyn Backend>));
        tracing::info!(model = %cfg.model, base_url = %http.base_url(), "registered HTTP OpenAI-compatible model");
    }

    for (name, base, upstream) in &cfg.http_models {
        if registry.get(name).is_some() || valid_grpc_names.iter().any(|g| g == name) {
            continue;
        }
        let backend = Arc::new(
            OpenAiCompatBackend::new(base.clone(), upstream.clone(), cfg.api_key.clone())
                .with_model_mapping(name.clone(), upstream.clone()),
        );
        registry.add(Model {
            name: name.clone(),
            backend: "openai-compat".to_string(),
        });
        tracing::info!(model = %name, base_url = %backend.base_url(), upstream_model = %upstream, "registered extra HTTP OpenAI-compatible model");
        per_model.push((name.clone(), backend as Arc<dyn Backend>));
    }

    if !valid_grpc.is_empty() {
        let mut grpc = GrpcBackend::new();
        let mut registered_names: Vec<String> = Vec::new();
        for (name, dst) in &valid_grpc {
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
            reset_bootstrap_key: false,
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
    async fn non_dev_memory_with_custom_key_requires_allow_inmemory_opt_in() {
        let mut cfg = storage_env(None, Some("custom-secret"), false);
        let err = match build_storage(&cfg).await {
            Ok(_) => panic!("non-dev memory fallback must fail closed without opt-in"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(msg.contains("TURSO_URL") && msg.contains("COWABUNGA_ALLOW_INMEMORY"));

        cfg.allow_inmemory = true;
        let storage = build_storage(&cfg).await.unwrap_or_else(|e| {
            panic!("explicit allow_inmemory opt-in with key must succeed: {e}")
        });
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
    async fn non_dev_http_turso_url_fails_closed_unless_opted_in_and_never_local_file() {
        let url = "http://turso.cowabungaai.svc.cluster.local:8080";
        let mut cfg = storage_env(Some(url), Some("custom-only"), false);
        assert!(build_storage(&cfg).await.is_err());

        cfg.allow_inmemory = true;
        let storage = build_storage(&cfg)
            .await
            .unwrap_or_else(|e| panic!("http TURSO_URL with opt-in uses memory storage: {e}"));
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
    }

    #[tokio::test]
    async fn non_dev_memory_opt_in_matrix_for_unset_and_http_turso_url() {
        let http_url = Some("http://turso.cowabungaai.svc.cluster.local:8080");
        for turso_url in [None, http_url] {
            for allow_inmemory in [false, true] {
                for api_key in [None, Some("matrix-key")] {
                    let mut cfg = storage_env(turso_url, api_key, false);
                    cfg.allow_inmemory = allow_inmemory;
                    let result = build_storage(&cfg).await;
                    if allow_inmemory && api_key.is_some() {
                        let storage = result
                            .unwrap_or_else(|e| panic!("only (true, Some(key)) may succeed: {e}"));
                        let app = memory_test_router(storage);
                        assert_eq!(
                            get_status(&app, "/openai/v1/models", api_key).await,
                            StatusCode::OK
                        );
                        assert_eq!(
                            get_status(&app, "/openai/v1/models", Some("test-key")).await,
                            StatusCode::UNAUTHORIZED
                        );
                    } else {
                        let err = match result {
                            Ok(_) => panic!("other combinations must fail closed"),
                            Err(e) => e,
                        };
                        let msg = err.to_string();
                        assert!(msg.contains("TURSO_URL"), "error: {msg}");
                        assert!(msg.contains("COWABUNGA_ALLOW_INMEMORY"), "error: {msg}");
                    }
                }
            }
        }
        assert!(flag_value(Some("1")));
        assert!(flag_value(Some("TRUE")));
        assert!(!flag_value(Some("0")));
        assert!(!flag_value(None));
        assert!(
            build_storage(&storage_env(None, Some("   "), false))
                .await
                .is_err()
        );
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
        let storage = build_storage(&storage_env(Some(&path), Some("libsql-key-a"), false))
            .await
            .unwrap();

        // Operator-created key B (not env-bootstrap tagged) coexists with A.
        let (key_id_b, user_b, hash_b) = key_material("libsql-key-b");
        let db = libsql::Builder::new_local(&path).build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute(
            "INSERT INTO users (id, email, is_active) VALUES (?1, ?2, TRUE)",
            libsql::params![user_b.clone(), format!("{key_id_b}@operator.local")],
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO api_keys (id, user_id, key_hash, name, is_active) VALUES (?1, ?2, ?3, 'operator-key', TRUE)",
            libsql::params![key_id_b, user_b, hash_b],
        )
        .await
        .unwrap();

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

    async fn query_is_active(path: &str, raw_key: &str) -> i64 {
        let (_, _, hash) = key_material(raw_key);
        let db = libsql::Builder::new_local(path).build().await.unwrap();
        let conn = db.connect().unwrap();
        let mut rows = conn
            .query(
                "SELECT is_active FROM api_keys WHERE key_hash = ?1",
                libsql::params![hash],
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().expect("key row exists");
        {
            let active: i64 = row.get(0).unwrap();
            active
        }
    }

    async fn insert_operator_key(path: &str, raw_key: &str) {
        let (key_id, user_id, hash) = key_material(raw_key);
        let db = libsql::Builder::new_local(path).build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute(
            "INSERT INTO users (id, email, is_active) VALUES (?1, ?2, TRUE)",
            libsql::params![user_id.clone(), format!("{key_id}@operator.local")],
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO api_keys (id, user_id, key_hash, name, is_active) VALUES (?1, ?2, ?3, 'operator-key', TRUE)",
            libsql::params![key_id, user_id, hash],
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn libsql_bootstrap_rotation_revocation_persistence_and_reset() {
        let path = temp_db_path("rotation");
        let k1 = "bootstrap-key-K1";
        let k2 = "bootstrap-key-K2";

        // Step 1: boot with K1 -> K1 200.
        let s1 = build_storage(&storage_env(Some(&path), Some(k1), false))
            .await
            .unwrap();
        let app1 = memory_test_router(s1);
        assert_eq!(
            get_status(&app1, "/openai/v1/models", Some(k1)).await,
            StatusCode::OK
        );
        drop(app1);

        insert_operator_key(&path, "operator-owned-key").await;

        // Step 2: restart with K2 -> K2 200, rotated-out K1 401 and is_active=0.
        let s2 = build_storage(&storage_env(Some(&path), Some(k2), false))
            .await
            .unwrap();
        let app2 = memory_test_router(s2);
        assert_eq!(
            get_status(&app2, "/openai/v1/models", Some(k2)).await,
            StatusCode::OK
        );
        assert_eq!(
            get_status(&app2, "/openai/v1/models", Some(k1)).await,
            StatusCode::UNAUTHORIZED
        );
        // Operator-owned key never deactivated by stale bootstrap revocation.
        assert_eq!(
            get_status(&app2, "/openai/v1/models", Some("operator-owned-key")).await,
            StatusCode::OK
        );
        drop(app2);
        assert_eq!(query_is_active(&path, k1).await, 0);

        // Step 3: revoke K2 manually -> restart with same env K2 stays 401 / is_active 0.
        {
            let (_, _, k2_hash) = key_material(k2);
            let db = libsql::Builder::new_local(&path).build().await.unwrap();
            let conn = db.connect().unwrap();
            conn.execute(
                "UPDATE api_keys SET is_active = FALSE WHERE key_hash = ?1",
                libsql::params![k2_hash],
            )
            .await
            .unwrap();
        }
        let s3 = build_storage(&storage_env(Some(&path), Some(k2), false))
            .await
            .unwrap();
        let app3 = memory_test_router(s3);
        assert_eq!(
            get_status(&app3, "/openai/v1/models", Some(k2)).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(query_is_active(&path, k2).await, 0);
        drop(app3);

        // Documented one-shot reset override re-enables ONLY current K2.
        let mut reset_cfg = storage_env(Some(&path), Some(k2), false);
        reset_cfg.reset_bootstrap_key = true;
        let s4 = build_storage(&reset_cfg).await.unwrap();
        let app4 = memory_test_router(s4);
        assert_eq!(
            get_status(&app4, "/openai/v1/models", Some(k2)).await,
            StatusCode::OK
        );
        assert_eq!(query_is_active(&path, k2).await, 1);
        assert_eq!(
            get_status(&app4, "/openai/v1/models", Some(k1)).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            get_status(&app4, "/openai/v1/models", Some("operator-owned-key")).await,
            StatusCode::OK
        );
        drop(app4);
        remove_db_files(&path);
    }

    #[tokio::test]
    async fn libsql_bootstrap_rotation_preserves_unified_operator_principal() {
        let path = temp_db_path("unified-operator");
        let k1 = "unified-bootstrap-K1";
        let k2 = "unified-bootstrap-K2";

        let s1 = build_storage(&storage_env(Some(&path), Some(k1), false))
            .await
            .unwrap();
        let rec1 = s1.get_api_key(k1).await.unwrap();
        assert_eq!(rec1.user_id, "user-operator");
        assert!(s1.is_admin_user("user-operator").await.unwrap());
        s1.upsert_webui_chats(
            "user-operator",
            vec![cowabunga_db::storage::WebuiChatWrite {
                id: "chat-operator-1".to_string(),
                updated_at: 12_345,
                payload_json: json!({"id": "chat-operator-1", "title": "kept"}).to_string(),
            }],
        )
        .await
        .unwrap();

        insert_operator_key(&path, "non-bootstrap-op-key").await;
        let (_, non_boot_uid, _) = key_material("non-bootstrap-op-key");
        assert_ne!(non_boot_uid, rec1.user_id);
        drop(s1);

        let s2 = build_storage(&storage_env(Some(&path), Some(k2), false))
            .await
            .unwrap();
        let rec2 = s2.get_api_key(k2).await.unwrap();
        assert_eq!(rec2.user_id, "user-operator");
        assert_eq!(rec1.user_id, rec2.user_id);
        assert!(s2.get_api_key(k1).await.is_err());
        assert!(s2.is_admin_user("user-operator").await.unwrap());
        assert!(!s2.is_admin_user(&non_boot_uid).await.unwrap());

        let non_boot_rec = s2.get_api_key("non-bootstrap-op-key").await.unwrap();
        assert_eq!(non_boot_rec.user_id, non_boot_uid);

        let chats = s2
            .sync_webui_chats("user-operator", &[], Vec::new())
            .await
            .unwrap();
        assert!(chats.iter().any(|c| c.id == "chat-operator-1"));

        let db = libsql::Builder::new_local(&path).build().await.unwrap();
        let conn = db.connect().unwrap();
        let mut rows = conn
            .query(
                "SELECT user_id, is_active FROM api_keys WHERE name = 'env-bootstrap'",
                (),
            )
            .await
            .unwrap();
        let mut bootstrap_rows = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            let uid: String = row.get(0).unwrap();
            let active: i64 = row.get(1).unwrap();
            bootstrap_rows.push((uid, active));
        }
        assert_eq!(bootstrap_rows.len(), 2);
        assert!(bootstrap_rows.iter().all(|(uid, _)| uid == "user-operator"));
        assert_eq!(
            bootstrap_rows.iter().filter(|(_, a)| *a == 0).count(),
            1,
            "prior bootstrap key revoked while current key stays active"
        );
        assert_eq!(bootstrap_rows.iter().filter(|(_, a)| *a == 1).count(), 1);

        let mut urows = conn
            .query("SELECT is_admin FROM users WHERE id = 'user-operator'", ())
            .await
            .unwrap();
        let urow = urows
            .next()
            .await
            .unwrap()
            .expect("operator user row exists");
        assert_eq!(urow.get::<i64>(0).unwrap(), 1);
        drop(rows);
        drop(urows);
        drop(conn);
        drop(db);
        drop(s2);
        remove_db_files(&path);
    }

    #[tokio::test]
    async fn http_models_env_parses_and_registers_extra_models() {
        let cfg = ModelEnv::from_lookup(false, |key| {
            match key {
            "COWABUNGA_MODEL" => Some("primary".to_string()),
            "COWABUNGA_MODEL_BASE_URL" => Some("http://127.0.0.1:18330/v1".to_string()),
            "COWABUNGA_HTTP_MODELS" => Some(
                "alpha=http://127.0.0.1:19001/v1@up-alpha, beta=https://example.test/v1, primary=http://127.0.0.1:1/v1, bad=notaurl, grpc-one=http://127.0.0.1:1/v1"
                    .to_string(),
            ),
            "COWABUNGA_GRPC_MODELS" => {
                Some("grpc-one=http://127.0.0.1:15099".to_string())
            }
            _ => None,
        }
        });
        assert_eq!(cfg.http_models.len(), 4);
        assert!(cfg.http_models.contains(&(
            "alpha".to_string(),
            "http://127.0.0.1:19001/v1".to_string(),
            "up-alpha".to_string()
        )));
        assert!(cfg.http_models.contains(&(
            "beta".to_string(),
            "https://example.test/v1".to_string(),
            "beta".to_string()
        )));
        let setup = build_model_setup(&cfg).await;
        assert_eq!(
            setup.registry.get("alpha").map(|m| m.backend.as_str()),
            Some("openai-compat")
        );
        assert_eq!(
            setup.registry.get("beta").map(|m| m.backend.as_str()),
            Some("openai-compat")
        );
        assert!(setup.registry.get("bad").is_none());
        assert!(
            setup.registry.get("grpc-one").is_none()
                || setup.registry.get("grpc-one").unwrap().backend == "grpc"
        );
        assert!(setup.per_model.iter().any(|(n, _)| n == "alpha"));
        assert!(setup.per_model.iter().any(|(n, _)| n == "beta"));
    }

    #[tokio::test]
    async fn model_setup_non_dev_excludes_stub_and_maps_upstream_model() {
        let cfg = ModelEnv {
            model: "public-alias".to_string(),
            base_url: Some("http://127.0.0.1:59999/v1".to_string()),
            upstream_model: "upstream-model-id".to_string(),
            api_key: Some("qwen4".to_string()),
            dev_mode: false,
            enable_stub: false,
            http_models: Vec::new(),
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
        let body = setup
            .default_backend
            .as_ref()
            .unwrap()
            .build_body(&request, false);
        assert_eq!(body["model"], json!("upstream-model-id"));

        let storage =
            Arc::new(build_memory_storage(Some("env-only"), false).await) as Arc<dyn Storage>;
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
            base_url: Some("http://127.0.0.1:59999/v1".to_string()),
            upstream_model: "http-model".to_string(),
            api_key: Some("qwen4".to_string()),
            dev_mode: false,
            enable_stub: false,
            http_models: Vec::new(),
            grpc_endpoints: vec![("grpc-model".to_string(), format!("http://{addr}"))],
        };
        let setup = build_model_setup(&cfg).await;
        assert!(setup.registry.get("grpc-model").is_some());
        assert_eq!(setup.registry.get("grpc-model").unwrap().backend, "grpc");

        let storage =
            Arc::new(build_memory_storage(Some("grpc-key"), false).await) as Arc<dyn Storage>;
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

    async fn start_repeater_handle() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let handle = tokio::spawn(async move {
            let _ = cowabunga_repeater::serve(addr).await;
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        (addr, handle)
    }

    async fn router_for_setup(setup: ModelSetup, bearer_key: &str) -> axum::Router {
        let storage =
            Arc::new(build_memory_storage(Some(bearer_key), false).await) as Arc<dyn Storage>;
        router(std::sync::Arc::new(setup.into_state(storage)))
    }

    async fn http_get_status(app: &axum::Router, path: &str) -> (StatusCode, Value) {
        let resp = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let st = resp.status();
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
        (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn ops2_a_grpc_name_matching_cowabunga_model_owns_name_and_ready_200() {
        let (addr, server) = start_repeater_handle().await;
        let model_name = "ThinkingCap-Qwen4-35B-A3B-Q4_K_M";
        let cfg = ModelEnv::from_lookup(false, |k| match k {
            "COWABUNGA_MODEL" => Some(model_name.to_string()),
            "COWABUNGA_MODEL_BASE_URL" => Some("http://127.0.0.1:1/v1".to_string()),
            "COWABUNGA_GRPC_MODELS" => Some(format!("{model_name}=http://{addr}")),
            _ => None,
        });
        let setup = build_model_setup(&cfg).await;
        assert_eq!(
            setup.registry.len(),
            1,
            "only one registry entry for gRPC-owned name"
        );
        assert_eq!(setup.registry.get(model_name).unwrap().backend, "grpc");
        assert!(
            setup.default_backend.is_none(),
            "no HTTP default backend created for gRPC-owned name"
        );
        assert_eq!(setup.per_model.len(), 1);

        let app = router_for_setup(setup, "grpc-bearer").await;
        let (st, body) = http_get_status(&app, "/ready").await;
        assert_eq!(st, StatusCode::OK, "ready body: {body}");
        assert_eq!(body["checks"]["models"], json!(true));

        let (st_chat, chat_body) = post_json(
            &app,
            "/openai/v1/chat/completions",
            "grpc-bearer",
            json!({
                "model": model_name,
                "messages": [{"role": "user", "content": "ping gRPC owner"}],
                "stream": false,
                "max_tokens": 16
            }),
        )
        .await;
        assert_eq!(st_chat, StatusCode::OK, "chat body: {chat_body}");
        server.abort();
    }

    #[tokio::test]
    async fn ops2_b_pure_grpc_distinct_name_no_loopback_and_ready_503_when_stopped() {
        let (addr, server) = start_repeater_handle().await;
        // Distinct gRPC model name, COWABUNGA_MODEL_BASE_URL unset -> pure gRPC only.
        let cfg = ModelEnv::from_lookup(false, |k| match k {
            "COWABUNGA_GRPC_MODELS" => Some(format!("grpc-only-model=http://{addr}")),
            _ => None,
        });
        assert!(cfg.base_url.is_none());
        let setup = build_model_setup(&cfg).await;
        assert_eq!(setup.registry.len(), 1);
        assert_eq!(
            setup.registry.get("grpc-only-model").unwrap().backend,
            "grpc"
        );
        assert!(
            setup
                .registry
                .get("ThinkingCap-Qwen4-35B-A3B-Q4_K_M")
                .is_none()
        );
        assert!(setup.default_backend.is_none());

        let app = router_for_setup(setup, "grpc-bearer").await;
        let (st, _) = http_get_status(&app, "/ready").await;
        assert_eq!(st, StatusCode::OK);
        let (st_chat, _) = post_json(
            &app,
            "/openai/v1/chat/completions",
            "grpc-bearer",
            json!({
                "model": "grpc-only-model",
                "messages": [{"role": "user", "content": "hello repeater"}],
                "stream": false
            }),
        )
        .await;
        assert_eq!(st_chat, StatusCode::OK);

        // Also verify when COWABUNGA_MODEL itself is the gRPC name and MODEL_BASE_URL unset.
        let (addr2, server2) = start_repeater_handle().await;
        let cfg_default_model = ModelEnv::from_lookup(false, |k| match k {
            "COWABUNGA_GRPC_MODELS" => Some(format!("default-grpc=http://{addr2}")),
            "COWABUNGA_MODEL" => Some("default-grpc".to_string()),
            _ => None,
        });
        let setup2 = build_model_setup(&cfg_default_model).await;
        assert!(setup2.default_backend.is_none());
        let app2 = router_for_setup(setup2, "grpc-bearer").await;
        assert_eq!(http_get_status(&app2, "/ready").await.0, StatusCode::OK);
        let (st_default_chat, _) = post_json(
            &app2,
            "/openai/v1/chat/completions",
            "grpc-bearer",
            json!({
                "model": "default-grpc",
                "messages": [{"role": "user", "content": "hi"}],
                "stream": false
            }),
        )
        .await;
        assert_eq!(st_default_chat, StatusCode::OK);
        server2.abort();

        // Stop gRPC server -> /ready flips to 503 on gRPC health check (not loopback HTTP).
        server.abort();
        tokio::time::sleep(Duration::from_millis(150)).await;
        let (st_down, body_down) = http_get_status(&app, "/ready").await;
        assert_eq!(
            st_down,
            StatusCode::SERVICE_UNAVAILABLE,
            "body: {body_down}"
        );
        assert_eq!(body_down["checks"]["models"], json!(false));
    }

    #[tokio::test]
    async fn ops2_c_and_d_bare_host_port_rejected_http_unreachable_503_and_fallback() {
        // (c) bare host:port without scheme rejected with no gRPC registration.
        let parsed = ModelEnv::from_lookup(false, |k| {
            match k {
            "COWABUNGA_GRPC_MODELS" => Some(
                "bare-model=127.0.0.1:15051,https-model=https://127.0.0.1:2,http-model=http://127.0.0.1:3,badentry"
                    .to_string(),
            ),
            "COWABUNGA_GRPC_MODEL_ENDPOINT" => Some("10.0.0.1:50051".to_string()),
            _ => None,
        }
        });
        let names: Vec<&str> = parsed
            .grpc_endpoints
            .iter()
            .map(|(n, _)| n.as_str())
            .collect();
        assert_eq!(names, vec!["https-model", "http-model"]);

        // Direct ModelEnv with bare gRPC entry: build_model_setup also skips it.
        let direct_bare = ModelEnv {
            model: "http-main".to_string(),
            base_url: Some("http://127.0.0.1:1/v1".to_string()),
            upstream_model: "http-main".to_string(),
            api_key: None,
            dev_mode: false,
            enable_stub: false,
            http_models: Vec::new(),
            grpc_endpoints: vec![("bare-direct".to_string(), "127.0.0.1:15051".to_string())],
        };
        let setup_bare = build_model_setup(&direct_bare).await;
        assert!(setup_bare.registry.get("bare-direct").is_none());
        assert_eq!(
            setup_bare.registry.get("http-main").unwrap().backend,
            "openai-compat"
        );

        // (d) HTTP-only config with unreachable MODEL_BASE_URL yields /ready 503.
        let app_http = router_for_setup(setup_bare, "http-bearer").await;
        let (st_ready, body_ready) = http_get_status(&app_http, "/ready").await;
        assert_eq!(st_ready, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body_ready["checks"]["models"], json!(false));

        // Unset base_url AND no valid gRPC -> loopback default preserved.
        let local_default = ModelEnv {
            model: "local-model".to_string(),
            base_url: None,
            upstream_model: "local-model".to_string(),
            api_key: Some("qwen4".to_string()),
            dev_mode: false,
            enable_stub: false,
            http_models: Vec::new(),
            grpc_endpoints: Vec::new(),
        };
        let setup_local = build_model_setup(&local_default).await;
        assert_eq!(
            setup_local.default_backend.as_ref().unwrap().base_url(),
            "http://127.0.0.1:8330/v1"
        );
        assert_eq!(
            setup_local.registry.get("local-model").unwrap().backend,
            "openai-compat"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn concurrent_seed_libsql_api_key_after_migration_is_atomic_idempotent() {
        let path = temp_db_path("seed-race");
        let s = LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap();
        drop(s);

        let mut handles = Vec::new();
        for _ in 0..8 {
            let p = path.clone();
            handles.push(tokio::spawn(async move {
                seed_libsql_api_key(&p, None, false, "shared-env-key", false).await
            }));
        }
        for h in handles {
            h.await.unwrap().expect("concurrent seeding must not fail");
        }

        let reopened = LibsqlStorage::new(LibsqlConfig {
            url: path.clone(),
            auth_token: None,
        })
        .await
        .unwrap();
        assert!(reopened.get_api_key("shared-env-key").await.is_ok());
        drop(reopened);

        let db = libsql::Builder::new_local(&path).build().await.unwrap();
        let conn = cowabunga_db::libsql::connect_local(&db).unwrap();
        let (_, _, hash) = key_material("shared-env-key");
        let mut rows = conn
            .query(
                "SELECT count(*) FROM api_keys WHERE key_hash = ?1",
                libsql::params![hash],
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        let count: i64 = row.get(0).unwrap();
        assert_eq!(count, 1);
        remove_db_files(&path);
    }
}
