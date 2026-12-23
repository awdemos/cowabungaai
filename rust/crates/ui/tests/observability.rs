use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use cowabunga_ui::server::{AppCfg, SESSION_COOKIE, Session, build_router, make_env_filter};
use tower::ServiceExt;
use tracing::{Level, enabled};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;

#[derive(Clone)]
struct SharedWriter(Arc<Mutex<Vec<u8>>>);

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for SharedWriter {
    type Writer = SharedWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[test]
fn env_filter_reads_rust_log_and_falls_back_on_invalid_value() {
    static ENV_LOCK: Mutex<()> = Mutex::new(());
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe { std::env::set_var("RUST_LOG", "warn,cowabunga_ui=debug") };
    let filter = make_env_filter();
    let sub = tracing_subscriber::registry().with(filter);
    tracing::subscriber::with_default(sub, || {
        assert!(enabled!(target: "cowabunga_ui", Level::DEBUG));
        assert!(!enabled!(target: "unrelated_crate", Level::INFO));
    });

    unsafe { std::env::remove_var("RUST_LOG") };
    let default_filter = make_env_filter();
    let sub2 = tracing_subscriber::registry().with(default_filter);
    tracing::subscriber::with_default(sub2, || {
        assert!(enabled!(target: "cowabunga_ui", Level::INFO));
        assert!(!enabled!(target: "cowabunga_ui", Level::DEBUG));
    });
}

#[tokio::test]
async fn proxy_transport_error_emits_warn_without_logging_api_key() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let dead_base = format!("http://{}", addr);

    let logs = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_new("info").unwrap())
        .with_writer(SharedWriter(Arc::clone(&logs)))
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("install test subscriber");

    let mut cfg = AppCfg::new(dead_base.clone(), "model-1".to_string());
    cfg.models_timeout = Duration::from_millis(200);
    let cfg = Arc::new(cfg);
    {
        let mut sessions = cfg.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.insert(
            "tok-log".to_string(),
            Session {
                api_key: "super-secret-user-key".to_string(),
                expires_at: Instant::now() + Duration::from_secs(3600),
            },
        );
    }
    let router = build_router(cfg);
    let req = Request::builder()
        .method("GET")
        .uri("/ui-api/models")
        .header(header::HOST, "localhost:3000")
        .header(header::COOKIE, format!("{}=tok-log", SESSION_COOKIE))
        .body(Body::empty())
        .unwrap();
    let resp = router.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let body =
        String::from_utf8(to_bytes(resp.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert!(!body.contains(&dead_base));
    assert!(!body.contains("super-secret-user-key"));

    tokio::time::sleep(Duration::from_millis(50)).await;
    let text = String::from_utf8(logs.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap();
    assert!(
        text.contains("WARN"),
        "expected WARN log record, got: {}",
        text
    );
    assert!(text.contains("models proxy upstream"));
    assert!(!text.contains("super-secret-user-key"));
}
