use std::sync::Arc;

use lumen::app_config::Config;
use lumen::server::{router, AppState};
use lumen::util::log;

#[tokio::main]
async fn main() {
    let cfg = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(message) => {
            eprintln!("configuration error: {message}");
            eprintln!(
                "required: LUMEN_UPSTREAM_BASE; optional: LUMEN_PASSPORT_BASE, \
                 LUMEN_PHONE, LUMEN_PASSWORD, LUMEN_COOKIE_FILE, LUMEN_API_KEY, \
                 LUMEN_ADDR, LUMEN_DEFAULT_MODEL"
            );
            std::process::exit(2);
        }
    };

    let addr = cfg.addr.clone();
    let state = match AppState::new(cfg) {
        Ok(state) => Arc::new(state),
        Err(e) => {
            eprintln!("startup error: {e}");
            std::process::exit(1);
        }
    };

    state.up.warmup().await;

    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("could not bind {addr}: {e}");
            std::process::exit(1);
        }
    };
    log(format!("listening on http://{addr}"));

    let app = router(state);
    if let Err(e) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        eprintln!("server error: {e}");
        std::process::exit(1);
    }
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    log("shutting down");
}
