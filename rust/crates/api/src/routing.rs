//! Inference-aware routing, circuit breaking, and model concurrency queues.

use serde_json::{Value, json};

#[derive(Default)]
pub struct RouterState {
    _private: (),
}

impl RouterState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot_json(&self) -> Value {
        json!({})
    }
}
