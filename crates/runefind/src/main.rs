use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use runefin_core::config::{Config, runtime_socket_path};
use runefind::{AppState, api, proxy, sync};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,runefind=info")),
        )
        .init();

    // The TCP port is the instance lock: a second daemon must fail here, before it can touch
    // the first one's socket, database or jobs.
    let cfg = Config::load_or_default();
    let addr = api::loopback_addr(&cfg.daemon_addr)?;
    let tcp = TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr} (is runefind already running?)"))?;
    // Covers a daemon on another port with the same data. Held until exit.
    let _owner = AppState::lock_data_dir()?;
    let sock_path = runtime_socket_path();
    let uds = bind_socket(&sock_path).await?;

    let state = AppState::new(cfg)?;
    proxy::resume_queued(&state)?;

    // Initial catalog sync, then a refresh every 60 s.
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
    tokio::spawn(sync::listen_websocket(state.clone()));
    tokio::spawn(sync::watch_seerr(state.clone()));

    let app = api::router(state);
    let uds_app = app.clone();
    tracing::info!(socket = %sock_path.display(), "runefind unix socket listening");
    tokio::spawn(async move {
        if let Err(e) = axum::serve(uds, uds_app).await {
            tracing::warn!(error = %e, "unix socket server exited");
        }
    });

    tracing::info!(%addr, "runefind HTTP/SSE listening");
    axum::serve(tcp, app).await?;
    Ok(())
}

/// Binds the owner-only runtime socket, replacing only a socket this user left behind that
/// nothing answers on.
async fn bind_socket(path: &Path) -> Result<UnixListener> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("inspect {}", path.display())),
        Ok(meta) => {
            let uid = std::fs::metadata("/proc/self")?.uid();
            anyhow::ensure!(
                meta.file_type().is_socket() && meta.uid() == uid,
                "{} exists and is not this user's socket",
                path.display()
            );
            match UnixStream::connect(path).await {
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(path)
                        .with_context(|| format!("remove stale {}", path.display()))?;
                }
                Err(e) => return Err(e).with_context(|| format!("probe {}", path.display())),
                Ok(_) => anyhow::bail!("another daemon is listening on {}", path.display()),
            }
        }
    }
    let listener = UnixListener::bind(path).with_context(|| format!("bind {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_stale_socket_is_replaced() {
        let dir = std::env::temp_dir().join(format!("runefind-sock-{}", uuid::Uuid::new_v4()));
        let path = dir.join("runefin.sock");

        let first = bind_socket(&path).await.unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(bind_socket(&path).await.is_err());
        UnixStream::connect(&path).await.unwrap();

        // Dropping a listener leaves its socket file, like a killed daemon.
        drop(first);
        assert!(path.exists());
        drop(bind_socket(&path).await.unwrap());

        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "keep").unwrap();
        assert!(bind_socket(&path).await.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
