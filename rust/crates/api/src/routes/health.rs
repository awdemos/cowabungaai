//! Health/readiness/liveness endpoints.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::Serialize;

use crate::backend::Backend;
use crate::state::AppState;

/// Response for `GET /healthz`.
#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub timestamp: String,
    pub version: &'static str,
    pub models_loaded: usize,
}

/// Individual readiness checks.
#[derive(Debug, Serialize)]
pub struct ReadinessChecks {
    pub database: bool,
    pub models: bool,
}

/// Response for `GET /ready`.
#[derive(Debug, Serialize)]
pub struct ReadinessResponse {
    pub ready: bool,
    pub timestamp: String,
    pub checks: ReadinessChecks,
}

/// Response for `GET /live`.
#[derive(Debug, Serialize)]
pub struct LivenessResponse {
    pub status: &'static str,
    pub timestamp: String,
}

/// Cheap liveness endpoint; `models_loaded` counts non-stub model entries.
pub async fn healthz(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    let models_loaded = state
        .model_registry
        .iter()
        .filter(|m| m.backend != "stub")
        .count();
    Json(HealthResponse {
        status: "healthy",
        timestamp: chrono::Utc::now().to_rfc3339(),
        version: env!("CARGO_PKG_VERSION"),
        models_loaded,
    })
}

pub async fn ready(State(state): State<Arc<AppState>>) -> Response {
    let database = matches!(
        tokio::time::timeout(Duration::from_secs(3), state.storage.health_check()).await,
        Ok(Ok(()))
    );

    let mut backends: Vec<Arc<dyn Backend>> = Vec::new();
    for entry in state.model_registry.iter().filter(|m| m.backend != "stub") {
        let backend = state.backend_for_model(&entry.name, &entry.backend);
        if !backends.iter().any(|b| Arc::ptr_eq(b, &backend)) {
            backends.push(backend);
        }
    }

    let models = if backends.is_empty() {
        true
    } else {
        let probes = backends.into_iter().map(|b| async move {
            tokio::time::timeout(Duration::from_secs(4), b.health_check())
                .await
                .unwrap_or(false)
        });
        futures::future::join_all(probes)
            .await
            .into_iter()
            .all(|ok| ok)
    };

    let ready = database && models;
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    (
        status,
        Json(ReadinessResponse {
            ready,
            timestamp: chrono::Utc::now().to_rfc3339(),
            checks: ReadinessChecks { database, models },
        }),
    )
        .into_response()
}

pub async fn live() -> Json<LivenessResponse> {
    Json(LivenessResponse {
        status: "alive",
        timestamp: chrono::Utc::now().to_rfc3339(),
    })
}
