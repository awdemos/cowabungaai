//! OpenAI-compatible model list and retrieval endpoints.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};

use crate::error::ApiError;
use crate::pack3_runtime::Pack3Runtime;
use crate::state::AppState;
use crate::types::models::{Model, ModelList};

fn model_object(name: &str, created: i64, pack3: &Pack3Runtime) -> Model {
    let capabilities = if pack3.is_vision(name) {
        vec!["text".to_string(), "image".to_string(), "tools".to_string()]
    } else {
        vec!["text".to_string(), "tools".to_string()]
    };
    Model {
        id: name.to_string(),
        object: "model",
        created,
        owned_by: "cowabungaai".to_string(),
        context_window: Some(pack3.model_context(name)),
        capabilities,
    }
}

pub async fn list_models(State(state): State<Arc<AppState>>) -> Json<ModelList> {
    let mut models: Vec<Model> = state
        .model_registry
        .iter()
        .map(|m| model_object(&m.name, state.created_at, &state.pack3))
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Json(ModelList::new(models))
}

pub async fn get_model(
    State(state): State<Arc<AppState>>,
    Path(model_id): Path<String>,
) -> Result<Response, ApiError> {
    state
        .model_registry
        .get(&model_id)
        .ok_or_else(|| ApiError::ModelNotAvailable(model_id.clone()))?;
    Ok(Json(model_object(&model_id, state.created_at, &state.pack3)).into_response())
}
