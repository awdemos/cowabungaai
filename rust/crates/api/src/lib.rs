//! CowabungaAI API — OpenAI-compatible REST API server.

pub mod auth;
pub mod backend;
pub mod error;
pub mod otel;
pub mod pack3_runtime;
pub mod router;
pub mod routes;
pub mod routing;
pub mod run_manager;
pub mod schema_guard;
pub mod ssrf;
pub mod state;
pub mod types;
