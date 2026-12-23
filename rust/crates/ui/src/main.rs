//! CowabungaAI Rust WebUI server binary.

#[tokio::main]
async fn main() {
    cowabunga_ui::server::serve_from_env().await;
}
