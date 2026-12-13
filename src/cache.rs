// SPDX-License-Identifier: AGPL-3.0-only
//! Database-backed cache for external API responses.

use sqlx::SqlitePool;

use crate::util::now;

pub const TMDB_TTL: i64 = 7 * 24 * 3600;
pub const SEARCH_TTL: i64 = 24 * 3600;
/// Discover lists (trending, new releases…) change daily.
pub const CATALOG_TTL: i64 = 12 * 3600;
pub const RATINGS_TTL: i64 = 5 * 24 * 3600;

#[derive(Clone)]
pub struct ApiCache {
    db: SqlitePool,
}

pub struct Cached {
    pub body: String,
    pub fetched_at: i64,
}

impl Cached {
    /// Fresh if fetched less than `ttl` seconds ago.
    pub fn fresh(&self, ttl: i64) -> bool {
        now() - self.fetched_at < ttl
    }
}

impl ApiCache {
    pub fn new(db: SqlitePool) -> Self {
        Self { db }
    }

    /// Return the cached body (fresh or stale).
    pub async fn get(&self, provider: &str, key: &str) -> Result<Option<Cached>, sqlx::Error> {
        let row = sqlx::query!(
            "SELECT body, fetched_at FROM api_cache WHERE provider = ? AND cache_key = ?",
            provider,
            key
        )
        .fetch_optional(&self.db)
        .await?;
        Ok(row.map(|r| Cached {
            body: r.body,
            fetched_at: r.fetched_at,
        }))
    }

    pub async fn put(
        &self,
        provider: &str,
        key: &str,
        body: &str,
        ttl: i64,
    ) -> Result<(), sqlx::Error> {
        let now = now();
        let expires = now + ttl;
        sqlx::query!(
            "INSERT INTO api_cache (provider, cache_key, body, fetched_at, expires_at) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (provider, cache_key) DO UPDATE SET body = excluded.body,
                 fetched_at = excluded.fetched_at, expires_at = excluded.expires_at",
            provider,
            key,
            body,
            now,
            expires
        )
        .execute(&self.db)
        .await?;
        Ok(())
    }

    /// Delete entries that expired more than `grace` seconds ago.
    pub async fn purge(&self, grace: i64) -> Result<u64, sqlx::Error> {
        let cutoff = now() - grace;
        Ok(
            sqlx::query!("DELETE FROM api_cache WHERE expires_at < ?", cutoff)
                .execute(&self.db)
                .await?
                .rows_affected(),
        )
    }
}
