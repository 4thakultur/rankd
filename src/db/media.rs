// SPDX-License-Identifier: AGPL-3.0-only
//! Local title metadata, per-user state (rating, like), external ratings.

use sqlx::SqlitePool;

use crate::domain::media::Genre;
use crate::domain::{MediaType, Rating};
use crate::providers::{ExternalRatings, MediaDetails};
use crate::util::now;

#[derive(Debug, Clone)]
pub struct MediaRow {
    pub id: i64,
    pub media_type: String,
    pub tmdb_id: i64,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub runtime_minutes: Option<i64>,
    pub genres: String,
}

impl MediaRow {
    pub fn kind(&self) -> MediaType {
        self.media_type.parse().unwrap_or(MediaType::Movie)
    }

    pub fn genre_list(&self) -> Vec<Genre> {
        serde_json::from_str(&self.genres).unwrap_or_default()
    }
}

/// Insert or refresh a title from provider details. Returns the local media ID.
pub async fn upsert(db: &SqlitePool, d: &MediaDetails) -> Result<i64, sqlx::Error> {
    let now = now();
    let kind = d.media_type.as_str();
    let genres = serde_json::to_string(&d.genres).unwrap_or_else(|_| "[]".into());
    let directors = serde_json::to_string(&d.directors).unwrap_or_else(|_| "[]".into());
    let id = sqlx::query_scalar!(
        r#"INSERT INTO media (media_type, tmdb_id, title, original_title, year, overview, poster_path,
                backdrop_path, runtime_minutes, genres, release_date, theatrical_date, digital_date, status,
                next_episode_date, next_episode_label, imdb_id, directors, fetched_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
           ON CONFLICT (media_type, tmdb_id) DO UPDATE SET
                title = excluded.title, original_title = excluded.original_title, year = excluded.year,
                overview = excluded.overview, poster_path = excluded.poster_path,
                backdrop_path = excluded.backdrop_path, runtime_minutes = excluded.runtime_minutes,
                genres = excluded.genres, release_date = excluded.release_date,
                theatrical_date = excluded.theatrical_date, digital_date = excluded.digital_date,
                status = excluded.status, next_episode_date = excluded.next_episode_date,
                next_episode_label = excluded.next_episode_label, imdb_id = excluded.imdb_id,
                directors = excluded.directors, fetched_at = excluded.fetched_at
           RETURNING id AS "id!""#,
        kind,
        d.tmdb_id,
        d.title,
        d.original_title,
        d.year,
        d.overview,
        d.poster_path,
        d.backdrop_path,
        d.runtime_minutes,
        genres,
        d.release_date,
        d.theatrical_date,
        d.digital_date,
        d.status,
        d.next_episode_date,
        d.next_episode_label,
        d.imdb_id,
        directors,
        now
    )
    .fetch_one(db)
    .await?;
    Ok(id)
}

/// Whether a stored title is out yet (ratings and diary entries require it).
pub async fn availability(
    db: &SqlitePool,
    media_id: i64,
) -> Result<crate::domain::media::Availability, sqlx::Error> {
    let r = sqlx::query!(
        "SELECT release_date, theatrical_date, digital_date, status FROM media WHERE id = ?",
        media_id
    )
    .fetch_one(db)
    .await?;
    Ok(crate::domain::media::Availability::of(
        &[
            r.release_date.as_deref(),
            r.theatrical_date.as_deref(),
            r.digital_date.as_deref(),
        ],
        r.status.as_deref(),
        crate::util::today(),
    ))
}

pub async fn by_tmdb(
    db: &SqlitePool,
    kind: MediaType,
    tmdb_id: i64,
) -> Result<Option<MediaRow>, sqlx::Error> {
    let k = kind.as_str();
    sqlx::query_as!(
        MediaRow,
        "SELECT id, media_type, tmdb_id, title, year, poster_path, runtime_minutes, genres
         FROM media WHERE media_type = ? AND tmdb_id = ?",
        k,
        tmdb_id
    )
    .fetch_optional(db)
    .await
}

// --- Per-user state ---------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct UserMedia {
    pub rating: Option<i64>,
    pub liked: bool,
    pub watched: bool,
}

impl UserMedia {
    pub fn rating(&self) -> Option<Rating> {
        self.rating.and_then(|r| Rating::new(r).ok())
    }
}

pub async fn user_state(
    db: &SqlitePool,
    user_id: i64,
    media_id: i64,
) -> Result<UserMedia, sqlx::Error> {
    let row = sqlx::query_as!(
        UserMedia,
        r#"SELECT rating, liked AS "liked: bool", watched AS "watched: bool"
           FROM user_media WHERE user_id = ? AND media_id = ?"#,
        user_id,
        media_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.unwrap_or_default())
}

async fn ensure_row(db: &SqlitePool, user_id: i64, media_id: i64) -> Result<(), sqlx::Error> {
    let now = now();
    sqlx::query!(
        "INSERT INTO user_media (user_id, media_id, updated_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
        user_id,
        media_id,
        now
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn set_rating(
    db: &SqlitePool,
    user_id: i64,
    media_id: i64,
    rating: Option<Rating>,
) -> Result<(), sqlx::Error> {
    ensure_row(db, user_id, media_id).await?;
    let now = now();
    let r = rating.map(|r| i64::from(r.half_stars()));
    sqlx::query!(
        "UPDATE user_media SET rating = ?, watched = CASE WHEN ? IS NULL THEN watched ELSE 1 END, updated_at = ?
         WHERE user_id = ? AND media_id = ?",
        r,
        r,
        now,
        user_id,
        media_id
    )
    .execute(db)
    .await?;
    if let Some(r) = r {
        log_activity(db, user_id, "rating", Some(media_id), None, Some(r)).await?;
    }
    Ok(())
}

pub async fn set_liked(
    db: &SqlitePool,
    user_id: i64,
    media_id: i64,
    liked: bool,
) -> Result<(), sqlx::Error> {
    ensure_row(db, user_id, media_id).await?;
    let now = now();
    sqlx::query!(
        "UPDATE user_media SET liked = ?, updated_at = ? WHERE user_id = ? AND media_id = ?",
        liked,
        now,
        user_id,
        media_id
    )
    .execute(db)
    .await?;
    if liked {
        log_activity(db, user_id, "like", Some(media_id), None, None).await?;
    }
    Ok(())
}

pub async fn mark_watched(db: &SqlitePool, user_id: i64, media_id: i64) -> Result<(), sqlx::Error> {
    ensure_row(db, user_id, media_id).await?;
    let now = now();
    sqlx::query!(
        "UPDATE user_media SET watched = 1, updated_at = ? WHERE user_id = ? AND media_id = ?",
        now,
        user_id,
        media_id
    )
    .execute(db)
    .await?;
    // Watching something removes it from the watchlists, like Letterboxd.
    crate::db::watchlists::remove_everywhere(db, user_id, media_id).await
}

pub async fn log_activity(
    db: &SqlitePool,
    user_id: i64,
    kind: &str,
    media_id: Option<i64>,
    entry_id: Option<i64>,
    rating: Option<i64>,
) -> Result<(), sqlx::Error> {
    let now = now();
    sqlx::query!(
        "INSERT INTO activity (user_id, kind, media_id, entry_id, rating, at) VALUES (?, ?, ?, ?, ?, ?)",
        user_id,
        kind,
        media_id,
        entry_id,
        rating,
        now
    )
    .execute(db)
    .await?;
    Ok(())
}

// --- Instance-wide aggregates -----------------------------------------------------------

/// Average rating across the instance's users, in tenths of a star, and the number of ratings.
pub async fn instance_average(
    db: &SqlitePool,
    media_id: i64,
) -> Result<(Option<i64>, i64), sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT COUNT(rating) AS "n!: i64", SUM(rating) AS "sum: i64"
           FROM user_media WHERE media_id = ? AND rating IS NOT NULL"#,
        media_id
    )
    .fetch_one(db)
    .await?;
    let avg = match (row.n, row.sum) {
        (n, Some(sum)) if n > 0 => Some((sum * 10 + n) / (2 * n)),
        _ => None,
    };
    Ok((avg, row.n))
}

/// Number of ratings at each half-star value (index 0 = ½ star).
pub async fn rating_histogram(db: &SqlitePool, media_id: i64) -> Result<[i64; 10], sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT rating AS "rating!: i64", COUNT(*) AS "n!: i64" FROM user_media
           WHERE media_id = ? AND rating IS NOT NULL GROUP BY rating"#,
        media_id
    )
    .fetch_all(db)
    .await?;
    let mut h = [0i64; 10];
    for r in rows {
        if let Some(slot) = usize::try_from(r.rating - 1)
            .ok()
            .and_then(|i| h.get_mut(i))
        {
            *slot = r.n;
        }
    }
    Ok(h)
}

// --- External ratings -------------------------------------------------------------------

pub async fn external_ratings(
    db: &SqlitePool,
    media_id: i64,
) -> Result<Option<(ExternalRatings, i64)>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT imdb, imdb_votes, tomatometer, popcornmeter, fetched_at FROM external_ratings WHERE media_id = ?",
        media_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| {
        (
            ExternalRatings {
                imdb: r.imdb,
                imdb_votes: r.imdb_votes,
                tomatometer: r.tomatometer,
                popcornmeter: r.popcornmeter,
            },
            r.fetched_at,
        )
    }))
}

pub async fn save_external_ratings(
    db: &SqlitePool,
    media_id: i64,
    r: &ExternalRatings,
) -> Result<(), sqlx::Error> {
    let now = now();
    sqlx::query!(
        "INSERT INTO external_ratings (media_id, imdb, imdb_votes, tomatometer, popcornmeter, fetched_at)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT (media_id) DO UPDATE SET imdb = excluded.imdb, imdb_votes = excluded.imdb_votes,
             tomatometer = excluded.tomatometer, popcornmeter = excluded.popcornmeter,
             fetched_at = excluded.fetched_at",
        media_id,
        r.imdb,
        r.imdb_votes,
        r.tomatometer,
        r.popcornmeter,
        now
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Increment today's request counter for `provider` if under `limit`. Returns false when exhausted.
pub async fn try_consume_quota(
    db: &SqlitePool,
    provider: &str,
    day: &str,
    limit: i64,
) -> Result<bool, sqlx::Error> {
    let mut tx = db.begin().await?;
    sqlx::query!(
        "INSERT INTO api_usage (provider, day, count) VALUES (?, ?, 0) ON CONFLICT DO NOTHING",
        provider,
        day
    )
    .execute(&mut *tx)
    .await?;
    let res = sqlx::query!(
        "UPDATE api_usage SET count = count + 1 WHERE provider = ? AND day = ? AND count < ?",
        provider,
        day,
        limit
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(res.rows_affected() == 1)
}

pub async fn quota_used(db: &SqlitePool, provider: &str, day: &str) -> Result<i64, sqlx::Error> {
    Ok(sqlx::query_scalar!(
        "SELECT count FROM api_usage WHERE provider = ? AND day = ?",
        provider,
        day
    )
    .fetch_optional(db)
    .await?
    .unwrap_or(0))
}

// --- Lists of titles for a user ---------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PosterItem {
    pub media_type: String,
    pub tmdb_id: i64,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub rating: Option<i64>,
    pub liked: bool,
}

impl PosterItem {
    pub fn stars(&self) -> String {
        self.rating
            .and_then(|r| Rating::new(r).ok())
            .map(|r| r.to_string())
            .unwrap_or_default()
    }
}

pub async fn liked(
    db: &SqlitePool,
    user_id: i64,
    kind: Option<MediaType>,
) -> Result<Vec<PosterItem>, sqlx::Error> {
    let k = kind.map(MediaType::as_str);
    sqlx::query_as!(
        PosterItem,
        r#"SELECT m.media_type, m.tmdb_id, m.title, m.year, m.poster_path, um.rating, um.liked AS "liked: bool"
           FROM user_media um JOIN media m ON m.id = um.media_id
           WHERE um.user_id = ? AND um.liked = 1 AND (? IS NULL OR m.media_type = ?)
           ORDER BY um.updated_at DESC"#,
        user_id,
        k,
        k
    )
    .fetch_all(db)
    .await
}

/// The user's mark on a title they know: rating and whether they've seen it.
#[derive(Debug, Clone)]
pub struct UserMark {
    pub media_type: String,
    pub tmdb_id: i64,
    pub rating: Option<i64>,
    pub seen: bool,
}

/// Every title the user has seen or rated, to flag them in a filmography.
pub async fn seen_marks(db: &SqlitePool, user_id: i64) -> Result<Vec<UserMark>, sqlx::Error> {
    sqlx::query_as!(
        UserMark,
        r#"SELECT m.media_type, m.tmdb_id, um.rating, (um.watched = 1 OR um.rating IS NOT NULL) AS "seen!: bool"
           FROM user_media um JOIN media m ON m.id = um.media_id
           WHERE um.user_id = ? AND (um.watched = 1 OR um.rating IS NOT NULL)"#,
        user_id
    )
    .fetch_all(db)
    .await
}

// --- Discover ----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Seed {
    pub tmdb_id: i64,
    pub title: String,
}

/// Titles the user loved (liked or rated 4 stars and up), most recent first: the basis for
/// personal recommendations.
pub async fn recommendation_seeds(
    db: &SqlitePool,
    user_id: i64,
    kind: MediaType,
    limit: i64,
) -> Result<Vec<Seed>, sqlx::Error> {
    let k = kind.as_str();
    sqlx::query_as!(
        Seed,
        r#"SELECT m.tmdb_id, m.title
           FROM user_media um JOIN media m ON m.id = um.media_id
           WHERE um.user_id = ? AND m.media_type = ? AND (um.liked = 1 OR um.rating >= 8)
           ORDER BY um.updated_at DESC
           LIMIT ?"#,
        user_id,
        k,
        limit
    )
    .fetch_all(db)
    .await
}

/// TMDB ids of every title the user has interacted with (rated, watched, watchlisted…).
pub async fn known_tmdb_ids(
    db: &SqlitePool,
    user_id: i64,
    kind: MediaType,
) -> Result<Vec<i64>, sqlx::Error> {
    let k = kind.as_str();
    sqlx::query_scalar!(
        r#"SELECT m.tmdb_id AS "tmdb_id!" FROM user_media um JOIN media m ON m.id = um.media_id
           WHERE um.user_id = ?1 AND m.media_type = ?2
           UNION
           SELECT m.tmdb_id FROM watchlist_items i
           JOIN watchlists w ON w.id = i.watchlist_id JOIN media m ON m.id = i.media_id
           WHERE w.user_id = ?1 AND m.media_type = ?2"#,
        user_id,
        k
    )
    .fetch_all(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::users::{create, NewUser};

    fn details(id: i64) -> MediaDetails {
        MediaDetails {
            media_type: MediaType::Movie,
            tmdb_id: id,
            title: "Heat".into(),
            original_title: None,
            year: Some(1995),
            tagline: None,
            overview: None,
            poster_path: Some("/p.jpg".into()),
            backdrop_path: None,
            runtime_minutes: Some(170),
            genres: vec![Genre {
                id: 80,
                name: "Crime".into(),
            }],
            release_date: Some("1995-12-15".into()),
            theatrical_date: None,
            digital_date: None,
            status: Some("Released".into()),
            next_episode_date: None,
            next_episode_label: None,
            seasons: None,
            imdb_id: Some("tt0113277".into()),
            directors: vec![crate::providers::PersonRef {
                id: Some(1032),
                name: "Michael Mann".into(),
            }],
            cast: vec![],
        }
    }

    #[tokio::test]
    async fn upsert_rate_average_and_quota() {
        let db = crate::db::test_pool().await;
        let mid = upsert(&db, &details(949)).await.unwrap();
        assert_eq!(upsert(&db, &details(949)).await.unwrap(), mid);
        let mk = |name: &'static str| NewUser {
            username: name,
            display_name: name,
            password_hash: None,
            role: "user",
            jellyfin_id: None,
        };
        let a = create(&db, mk("ann")).await.unwrap();
        let b = create(&db, mk("ben")).await.unwrap();
        set_rating(&db, a, mid, Some(Rating::new(7).unwrap()))
            .await
            .unwrap();
        set_rating(&db, b, mid, Some(Rating::new(8).unwrap()))
            .await
            .unwrap();
        assert_eq!(instance_average(&db, mid).await.unwrap(), (Some(38), 2));
        let h = rating_histogram(&db, mid).await.unwrap();
        assert_eq!((h[6], h[7]), (1, 1));
        let main = crate::db::watchlists::create(&db, a, "À voir")
            .await
            .unwrap();
        crate::db::watchlists::set_item(&db, a, main, mid, true)
            .await
            .unwrap();
        mark_watched(&db, a, mid).await.unwrap();
        assert!(crate::db::watchlists::all_items(&db, a, 10)
            .await
            .unwrap()
            .is_empty());

        for _ in 0..3 {
            assert!(try_consume_quota(&db, "mdblist", "2026-12-12", 3)
                .await
                .unwrap());
        }
        assert!(!try_consume_quota(&db, "mdblist", "2026-12-12", 3)
            .await
            .unwrap());
        assert_eq!(quota_used(&db, "mdblist", "2026-12-12").await.unwrap(), 3);
    }
}
