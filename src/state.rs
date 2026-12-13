// SPDX-License-Identifier: AGPL-3.0-only

use std::sync::Arc;

use sqlx::SqlitePool;
use tokio::sync::RwLock;

use crate::auth::ratelimit::RateLimiter;
use crate::config::Config;
use crate::crypto::Crypto;
use crate::db::settings::InstanceSettings;
use crate::providers::jellyfin::Jellyfin;
use crate::providers::{MetadataProvider, RatingsProvider, RequestProvider};

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub cfg: Arc<Config>,
    pub crypto: Arc<Crypto>,
    pub limiter: Arc<RateLimiter>,
    pub settings: Arc<RwLock<InstanceSettings>>,
    pub metadata: Arc<dyn MetadataProvider>,
    /// `None` when MDBList is not configured: the app works without external ratings.
    pub ratings: Option<Arc<dyn RatingsProvider>>,
    pub jellyfin: Option<Arc<Jellyfin>>,
    /// `None` when Seerr is not configured: no request button.
    pub requests: Option<Arc<dyn RequestProvider>>,
    pub quick_connect: Arc<crate::routes::jellyfin::QuickConnectStore>,
    /// One-time token required by the first-run setup screen, printed in the logs at startup.
    /// `None` once an account exists.
    pub setup_token: Arc<std::sync::Mutex<Option<String>>>,
}

impl AppState {
    pub fn setup_token(&self) -> Option<String> {
        self.setup_token.lock().ok().and_then(|t| t.clone())
    }
}
