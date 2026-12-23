//! Shared application state.

use std::sync::Arc;

use cowabunga_db::Storage;
use crate::backend::{Backend, StubBackend};
use crate::routes::threads::ThreadStore;
use cowabunga_models::ModelRegistry;

/// Application state shared across axum handlers.
pub struct AppState {
    pub storage: Arc<dyn Storage>,
    pub model_registry: Arc<ModelRegistry>,
    pub backend: Arc<dyn Backend>,
    pub threads: ThreadStore,
}

impl AppState {
    pub fn new(storage: Arc<dyn Storage>, model_registry: Arc<ModelRegistry>) -> Self {
        Self {
            storage,
            model_registry,
            backend: Arc::new(StubBackend),
            threads: ThreadStore::default(),
        }
    }

    pub fn with_backend(mut self, backend: Arc<dyn Backend>) -> Self {
        self.backend = backend;
        self
    }
}
