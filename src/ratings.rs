// SPDX-License-Identifier: AGPL-3.0-only
//! External ratings with caching and a persisted MDBList daily budget.

use crate::db::media as repo;
use crate::domain::MediaType;
use crate::providers::{ExternalRatings, ProviderError};
use crate::state::AppState;
use crate::util::{format_date, now, today};

const PROVIDER: &str = "mdblist";
/// Keep a margin under the daily quota for retries and clock skew.
const SAFETY_MARGIN: i64 = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// MDBList not configured.
    Disabled,
    Available(ExternalRatings),
    Unavailable,
}

/// Ratings for a title: cache if fresh, MDBList if budget allows, stale cache otherwise.
pub async fn for_media(
    state: &AppState,
    media_id: i64,
    kind: MediaType,
    tmdb_id: i64,
) -> Result<Outcome, sqlx::Error> {
    let Some(provider) = &state.ratings else {
        return Ok(Outcome::Disabled);
    };
    let cached = repo::external_ratings(&state.db, media_id).await?;
    if let Some((r, fetched_at)) = &cached {
        if now() - fetched_at < crate::cache::RATINGS_TTL {
            return Ok(Outcome::Available(r.clone()));
        }
    }
    let limit = i64::from(state.cfg.mdblist_daily_limit) - SAFETY_MARGIN;
    let day = format_date(today());
    if !repo::try_consume_quota(&state.db, PROVIDER, &day, limit.max(0)).await? {
        tracing::info!("MDBList daily budget nearly used up, serving cache");
        return Ok(cached.map_or(Outcome::Unavailable, |(r, _)| Outcome::Available(r)));
    }
    match provider.ratings(kind, tmdb_id).await {
        Ok(r) => {
            repo::save_external_ratings(&state.db, media_id, &r).await?;
            Ok(Outcome::Available(r))
        }
        Err(ProviderError::NotFound) => {
            // Remember the miss so we don't spend budget on it again before the TTL.
            let empty = ExternalRatings::default();
            repo::save_external_ratings(&state.db, media_id, &empty).await?;
            Ok(Outcome::Available(empty))
        }
        Err(e) => {
            tracing::warn!(error = %e, "MDBList request failed");
            Ok(cached.map_or(Outcome::Unavailable, |(r, _)| Outcome::Available(r)))
        }
    }
}
