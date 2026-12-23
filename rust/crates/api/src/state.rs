//! Shared application state.

use std::collections::HashMap;
use std::sync::Arc;

use cowabunga_db::Storage;
use cowabunga_models::ModelRegistry;

use crate::backend::{Backend, StubBackend};
use crate::routes::threads::ThreadStore;

/// Application state shared across axum handlers.
pub struct AppState {
    pub storage: Arc<dyn Storage>,
    pub model_registry: Arc<ModelRegistry>,
    pub backend: Arc<dyn Backend>,
    pub model_backends: HashMap<String, Arc<dyn Backend>>,
    pub created_at: i64,
    pub threads: ThreadStore,
    pub pack3: Arc<crate::pack3_runtime::Pack3Runtime>,
}

impl AppState {
    pub fn new(storage: Arc<dyn Storage>, model_registry: Arc<ModelRegistry>) -> Self {
        Self {
            storage,
            model_registry,
            backend: Arc::new(StubBackend),
            model_backends: HashMap::new(),
            created_at: chrono::Utc::now().timestamp(),
            threads: ThreadStore::default(),
            pack3: Arc::new(crate::pack3_runtime::Pack3Runtime::default()),
        }
    }

    pub fn with_backend(mut self, backend: Arc<dyn Backend>) -> Self {
        self.backend = backend;
        self
    }

    pub fn with_pack3(mut self, pack3: Arc<crate::pack3_runtime::Pack3Runtime>) -> Self {
        self.pack3 = pack3;
        self
    }

    pub fn with_threads(mut self, threads: ThreadStore) -> Self {
        self.threads = threads;
        self
    }

    pub fn with_model_backend(
        mut self,
        model: impl Into<String>,
        backend: Arc<dyn Backend>,
    ) -> Self {
        self.model_backends.insert(model.into(), backend);
        self
    }

    pub fn backend_for_model(&self, model_name: &str, backend_kind: &str) -> Arc<dyn Backend> {
        if let Some(b) = self.model_backends.get(model_name) {
            return b.clone();
        }
        if backend_kind == "stub" {
            return Arc::new(StubBackend);
        }
        self.backend.clone()
    }
}
