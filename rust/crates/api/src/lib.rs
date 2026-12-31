//! CowabungaAI API — OpenAI-compatible REST API server.

#![allow(clippy::result_large_err)]

pub mod auth;
pub mod backend;
pub mod error;
pub mod router;
pub mod routes;
pub mod state;
pub mod types;
