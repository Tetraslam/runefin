use std::time::Duration;

use anyhow::Result;
use runefin_core::config::{Config, runtime_socket_path};
use runefind::{AppState, api, sync};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,runefind=info")),
        )
        .init();

    let cfg = Config::load_or_default();
    let bind_addr = cfg.daemon_addr.clone();
    let state = AppState::new(cfg)?;

    // Kick off initial background sync + periodic 60s refresh.
    {
        let st = state.clone();
        tokio::spawn(async move {
            loop {
                match sync::sync_all(st.clone()).await {
                    Ok(n) => tracing::info!(items = n, "catalog sync complete"),
                    Err(e) => tracing::warn!(error = %e, "catalog sync failed (will retry)"),
                }
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    let app = api::router(state.clone());

    // Bind Unix domain socket alongside TCP for zero-overhead local IPC.
    let sock_path = runtime_socket_path();
    if sock_path.exists() {
        let _ = std::fs::remove_file(&sock_path);
    }
    if let Some(parent) = sock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(uds) = tokio::net::UnixListener::bind(&sock_path) {
        let uds_app = app.clone();
        tracing::info!(socket = %sock_path.display(), "runefind unix socket listening");
        tokio::spawn(async move {
            if let Err(e) = axum::serve(uds, uds_app).await {
                tracing::warn!(error = %e, "unix socket server exited");
            }
        });
    }

    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    tracing::info!(addr = %bind_addr, "runefind HTTP/SSE listening");
    axum::serve(listener, app).await?;
    Ok(())
}
