//! CowabungaAI Studio UI server (Leptos SSR + Axum).

use axum::{
    Router,
    routing::{delete, get, post},
};
use leptos::prelude::*;

use cowabunga_ui::{api_routes, api_routes::AppState, store::Store, upstream::UpstreamClient};

#[tokio::main]
async fn main() {
    let _ = any_spawner::Executor::init_tokio();
    let conf = get_configuration(None).unwrap();
    let leptos_options = conf.leptos_options;
    let addr = leptos_options.site_addr;

    tracing_subscriber::fmt::init();

    let up = UpstreamClient::from_env();
    let store = Store::new(up.clone());
    if let Err(e) = store.init_db().await {
        tracing::warn!("UI store init_db warning: {e}");
    }

    let state = AppState {
        up,
        store,
        default_model: std::env::var("DEFAULT_MODEL").unwrap_or_else(|_| "lfm3".to_string()),
        api_base_public: std::env::var("PUBLIC_API_DOCS_BASE")
            .unwrap_or_else(|_| "http://127.0.0.1:18080".to_string()),
        leptos_options,
    };

    let app = Router::new()
        .route("/", get(api_routes::index_handler))
        .route("/static/app.css", get(api_routes::css_handler))
        .route("/static/app.js", get(api_routes::js_handler))
        .route("/healthz", get(api_routes::healthz))
        .route("/ui/models", get(api_routes::models_route))
        .route("/ui/chat", post(api_routes::chat_nonstream_route))
        .route("/ui/chat/stream", post(api_routes::chat_stream_route))
        .route("/ui/markdown", post(api_routes::markdown_route))
        .route("/ui/embeddings", post(api_routes::embeddings_route))
        .route("/ui/gpu", get(api_routes::gpu_route))
        .route(
            "/ui/prefs",
            get(api_routes::get_prefs_route).put(api_routes::save_prefs_route),
        )
        .route(
            "/ui/prompts",
            get(api_routes::list_prompts_route).post(api_routes::save_prompt_route),
        )
        .route("/ui/prompts/{id}", delete(api_routes::delete_prompt_route))
        .route(
            "/ui/threads",
            get(api_routes::list_threads_route).post(api_routes::save_thread_route),
        )
        .route(
            "/ui/threads/{id}",
            get(api_routes::get_thread_route).delete(api_routes::delete_thread_route),
        )
        .route(
            "/ui/keys",
            get(api_routes::list_keys_route).post(api_routes::create_key_route),
        )
        .route("/ui/keys/{id}", delete(api_routes::revoke_key_route))
        .route("/ui/keys/test", post(api_routes::test_key_route))
        .route("/ui/keys/test-chat", post(api_routes::test_chat_route))
        .route("/ui/threads/{id}/autotitle", post(api_routes::autotitle_thread_route))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    tracing::info!("CowabungaAI Studio UI listening on {}", addr);
    axum::serve(listener, app).await.unwrap();
}
