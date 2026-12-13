// SPDX-License-Identifier: AGPL-3.0-only
//! Rankd entry point.
//!
//! Usage:
//!   rankd                   start the server
//!   rankd restore <file>    restore a backup (run with the app stopped)
//!   rankd healthcheck       exit 0 if the local server answers /healthz (for Docker)

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{bail, Context};
use rankd::config::Config;
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    // Load `.env` before anything else (including RUST_LOG) and before the async runtime
    // starts its threads, since it sets process environment variables.
    let env_file = load_dotenv()?;

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    if let Some(path) = env_file {
        tracing::info!(path = %path.display(), "loaded environment from file");
    }

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?
        .block_on(run())
}

/// Load variables from a `.env` file in the current directory or a parent, if there is one.
/// Variables already set in the environment take precedence over the file.
/// In Docker, `.env` is excluded from the image and passed by compose (`env_file`) instead.
fn load_dotenv() -> anyhow::Result<Option<PathBuf>> {
    match dotenvy::dotenv() {
        Ok(path) => Ok(Some(path)),
        Err(e) if e.not_found() => Ok(None),
        // An unreadable directory on the search path (e.g. a container running under a
        // different UID than the image's home directory) is not a broken `.env`: skip it.
        Err(dotenvy::Error::Io(io)) if io.kind() == std::io::ErrorKind::PermissionDenied => {
            Ok(None)
        }
        Err(e) => Err(e).context("invalid .env file"),
    }
}

async fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("serve") => serve().await,
        Some("restore") => restore(args.get(1).context("usage: rankd restore <backup-file>")?),
        Some("healthcheck") => healthcheck().await,
        Some(other) => bail!("unknown command {other:?} (expected: serve, restore, healthcheck)"),
    }
}

async fn serve() -> anyhow::Result<()> {
    let cfg = Config::from_env().context("invalid configuration")?;
    tracing::info!(?cfg, "starting Rankd {}", env!("CARGO_PKG_VERSION"));
    let cache_dir = cfg.image_cache_dir();
    std::fs::create_dir_all(&cache_dir).with_context(|| {
        format!(
            "cannot create {} — set DATA_DIR (and DATABASE_URL, BACKUP_DIR) to a writable folder, \
             e.g. DATA_DIR=./data when running with cargo",
            cache_dir.display()
        )
    })?;
    let bind = cfg.bind_addr;
    let state = rankd::build_state(cfg).await.context("startup failed")?;
    rankd::jobs::spawn_all(state.clone());

    let app = rankd::routes::router(state);
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("cannot bind {bind}"))?;
    tracing::info!("listening on http://{bind}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown())
    .await?;
    Ok(())
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
    tracing::info!("shutting down");
}

fn restore(file: &str) -> anyhow::Result<()> {
    let url = std::env::var("DATABASE_URL").unwrap_or_else(|_| "sqlite:///data/rankd.db".into());
    let path = url
        .strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))
        .map(|p| p.split('?').next().unwrap_or(p))
        .context("DATABASE_URL must be a sqlite URL")?;
    let db_path = PathBuf::from(path);
    rankd::jobs::backup::restore(std::path::Path::new(file), &db_path)
        .with_context(|| format!("restore of {file} failed"))?;
    println!("Restored {file} to {}. Remember: RANKD_SECRET_KEY must match the one used when the backup was taken, or 2FA secrets cannot be decrypted.", db_path.display());
    Ok(())
}

async fn healthcheck() -> anyhow::Result<()> {
    let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8091".into());
    let port = bind.rsplit(':').next().unwrap_or("8091");
    let res = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/healthz"))
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await?;
    if !res.status().is_success() {
        bail!("unhealthy: {}", res.status());
    }
    Ok(())
}
