// SPDX-License-Identifier: AGPL-3.0-only
//! Rankd: a self-hosted movie and TV diary.

pub mod auth;
pub mod cache;
pub mod config;
pub mod crypto;
pub mod db;
pub mod domain;
pub mod error;
pub mod i18n;
pub mod jobs;
pub mod providers;
pub mod ratings;
pub mod routes;
pub mod state;
pub mod templates_filters;
pub mod util;
pub mod web;

use std::sync::Arc;

use tokio::sync::RwLock;

use crate::cache::ApiCache;
use crate::config::Config;
use crate::providers::jellyfin::Jellyfin;
use crate::providers::mdblist::MdbList;
use crate::providers::seerr::Seerr;
use crate::providers::tmdb::Tmdb;
use crate::providers::{MetadataProvider, RatingsProvider, RequestProvider};
use crate::state::AppState;

#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Migrate(#[from] db::MigrateError),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
}

/// Connect, migrate, and assemble the application state from the configuration.
pub async fn build_state(cfg: Config) -> Result<AppState, StartupError> {
    let db = db::connect(&cfg.database_url).await?;
    db::migrate(&db, &cfg.backup_dir).await?;
    let settings = db::settings::load(&db).await?;
    let http = providers::http::client()?;

    let metadata: Arc<dyn MetadataProvider> = Arc::new(Tmdb::new(
        http.clone(),
        ApiCache::new(db.clone()),
        cfg.tmdb_api_key.clone(),
        cfg.tmdb_base_url.clone(),
        cfg.tmdb_image_base_url.clone(),
        cfg.tmdb_language.clone(),
        cfg.tmdb_region.clone(),
    ));
    let ratings: Option<Arc<dyn RatingsProvider>> = cfg.mdblist_api_key.clone().map(|key| {
        Arc::new(MdbList::new(
            http.clone(),
            key,
            cfg.mdblist_base_url.clone(),
        )) as Arc<dyn RatingsProvider>
    });
    let setup_token = if db::users::count(&db).await? == 0 {
        let token = crypto::random_token(18);
        let url = cfg
            .public_url
            .join(&format!("setup?token={token}"))
            .map(|u| u.to_string())
            .unwrap_or_default();
        tracing::warn!(
            "no account yet: finish setup at {url} (setup code: {token}). \
             The code changes at every restart until setup is done."
        );
        Some(token)
    } else {
        None
    };
    let jellyfin = cfg
        .jellyfin_url
        .clone()
        .map(|u| Arc::new(Jellyfin::new(http.clone(), u)));
    let requests: Option<Arc<dyn RequestProvider>> = cfg
        .seerr
        .clone()
        .map(|s| Arc::new(Seerr::new(http.clone(), s.url, s.api_key)) as Arc<dyn RequestProvider>);

    Ok(AppState {
        db,
        crypto: Arc::new(crypto::Crypto::new(&cfg.secret_key)),
        limiter: Arc::new(auth::ratelimit::RateLimiter::new()),
        settings: Arc::new(RwLock::new(settings)),
        metadata,
        ratings,
        jellyfin,
        requests,
        quick_connect: Arc::new(routes::jellyfin::QuickConnectStore::default()),
        setup_token: Arc::new(std::sync::Mutex::new(setup_token)),
        cfg: Arc::new(cfg),
    })
}
