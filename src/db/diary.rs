// SPDX-License-Identifier: AGPL-3.0-only
//! Diary entries (watches, rewatches), tags and reviews.

use sqlx::SqlitePool;

use crate::domain::{MediaType, Rating};
use crate::util::now;

pub const MAX_REVIEW_LEN: usize = 20_000;
pub const MAX_TAGS: usize = 20;

pub struct NewEntry<'a> {
    pub user_id: i64,
    pub media_id: i64,
    pub watched_on: &'a str,
    pub rating: Option<Rating>,
    pub liked: bool,
    pub rewatch: bool,
    pub review: Option<&'a str>,
    pub spoiler: bool,
    pub tags: &'a [String],
}

/// Normalize a comma-separated tag string: trimmed, lowercase, deduplicated.
pub fn parse_tags(input: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for t in input.split(',') {
        let t: String = t.trim().to_lowercase().chars().take(40).collect();
        if !t.is_empty() && !tags.contains(&t) {
            tags.push(t);
        }
    }
    tags.truncate(MAX_TAGS);
    tags
}

pub async fn add(db: &SqlitePool, e: NewEntry<'_>) -> Result<i64, sqlx::Error> {
    let now = now();
    let rating = e.rating.map(|r| i64::from(r.half_stars()));
    let mut tx = db.begin().await?;
    let id = sqlx::query!(
        "INSERT INTO diary_entries (user_id, media_id, watched_on, rating, liked, rewatch, review, spoiler, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        e.user_id,
        e.media_id,
        e.watched_on,
        rating,
        e.liked,
        e.rewatch,
        e.review,
        e.spoiler,
        now,
        now
    )
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();
    for tag in e.tags {
        sqlx::query!(
            "INSERT INTO diary_tags (entry_id, tag) VALUES (?, ?) ON CONFLICT DO NOTHING",
            id,
            tag
        )
        .execute(&mut *tx)
        .await?;
    }
    let kind = if e.review.is_some() {
        "review"
    } else {
        "diary"
    };
    sqlx::query!(
        "INSERT INTO activity (user_id, kind, media_id, entry_id, rating, at) VALUES (?, ?, ?, ?, ?, ?)",
        e.user_id,
        kind,
        e.media_id,
        id,
        rating,
        now
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// True if `entry_id` is the user's most recent watch of the title (by date, then creation).
pub async fn is_latest(
    db: &SqlitePool,
    user_id: i64,
    media_id: i64,
    entry_id: i64,
) -> Result<bool, sqlx::Error> {
    let latest = sqlx::query_scalar!(
        "SELECT id FROM diary_entries WHERE user_id = ? AND media_id = ?
         ORDER BY watched_on DESC, created_at DESC, id DESC LIMIT 1",
        user_id,
        media_id
    )
    .fetch_optional(db)
    .await?;
    Ok(latest == Some(entry_id))
}

pub async fn delete(db: &SqlitePool, user_id: i64, entry_id: i64) -> Result<bool, sqlx::Error> {
    let res = sqlx::query!(
        "DELETE FROM diary_entries WHERE id = ? AND user_id = ?",
        entry_id,
        user_id
    )
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}

#[derive(Debug, Clone)]
pub struct DiaryRow {
    pub id: i64,
    pub watched_on: String,
    pub rating: Option<i64>,
    pub liked: bool,
    pub rewatch: bool,
    pub review: Option<String>,
    pub spoiler: bool,
    pub media_type: String,
    pub tmdb_id: i64,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub tags: Option<String>,
}

impl DiaryRow {
    pub fn stars(&self) -> String {
        self.rating
            .and_then(|r| Rating::new(r).ok())
            .map(|r| r.to_string())
            .unwrap_or_default()
    }

    pub fn tag_list(&self) -> Vec<&str> {
        self.tags
            .as_deref()
            .map(|t| t.split(',').collect())
            .unwrap_or_default()
    }

    pub fn date_label(&self) -> String {
        crate::util::parse_date(&self.watched_on)
            .map(crate::util::human_date)
            .unwrap_or_else(|| self.watched_on.clone())
    }
}

pub async fn for_user(
    db: &SqlitePool,
    user_id: i64,
    kind: Option<MediaType>,
    limit: i64,
    offset: i64,
) -> Result<Vec<DiaryRow>, sqlx::Error> {
    let k = kind.map(MediaType::as_str);
    sqlx::query_as!(
        DiaryRow,
        r#"SELECT d.id, d.watched_on, d.rating, d.liked AS "liked: bool", d.rewatch AS "rewatch: bool",
                  d.review, d.spoiler AS "spoiler: bool",
                  m.media_type, m.tmdb_id, m.title, m.year, m.poster_path,
                  (SELECT GROUP_CONCAT(tag, ',') FROM diary_tags t WHERE t.entry_id = d.id) AS "tags?: String"
           FROM diary_entries d JOIN media m ON m.id = d.media_id
           WHERE d.user_id = ? AND (? IS NULL OR m.media_type = ?)
           ORDER BY d.watched_on DESC, d.created_at DESC, d.id DESC
           LIMIT ? OFFSET ?"#,
        user_id,
        k,
        k,
        limit,
        offset
    )
    .fetch_all(db)
    .await
}

pub async fn for_user_and_media(
    db: &SqlitePool,
    user_id: i64,
    media_id: i64,
) -> Result<Vec<DiaryRow>, sqlx::Error> {
    sqlx::query_as!(
        DiaryRow,
        r#"SELECT d.id, d.watched_on, d.rating, d.liked AS "liked: bool", d.rewatch AS "rewatch: bool",
                  d.review, d.spoiler AS "spoiler: bool",
                  m.media_type, m.tmdb_id, m.title, m.year, m.poster_path,
                  (SELECT GROUP_CONCAT(tag, ',') FROM diary_tags t WHERE t.entry_id = d.id) AS "tags?: String"
           FROM diary_entries d JOIN media m ON m.id = d.media_id
           WHERE d.user_id = ? AND d.media_id = ?
           ORDER BY d.watched_on DESC, d.created_at DESC, d.id DESC"#,
        user_id,
        media_id
    )
    .fetch_all(db)
    .await
}

#[derive(Debug, Clone)]
pub struct ReviewRow {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub watched_on: String,
    pub rating: Option<i64>,
    pub liked: bool,
    pub rewatch: bool,
    pub review: String,
    pub spoiler: bool,
    pub avatar_version: Option<String>,
}

impl ReviewRow {
    pub fn stars(&self) -> String {
        self.rating
            .and_then(|r| Rating::new(r).ok())
            .map(|r| r.to_string())
            .unwrap_or_default()
    }

    pub fn date_label(&self) -> String {
        crate::util::parse_date(&self.watched_on)
            .map(crate::util::human_date)
            .unwrap_or_else(|| self.watched_on.clone())
    }

    pub fn initial(&self) -> String {
        self.display_name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
    }
}

/// Reviews of a title written on this instance, by users whose profile is visible
/// (or by the viewer themself).
pub async fn reviews_for_media(
    db: &SqlitePool,
    media_id: i64,
    viewer_id: i64,
) -> Result<Vec<ReviewRow>, sqlx::Error> {
    sqlx::query_as!(
        ReviewRow,
        r#"SELECT d.id, u.username, u.display_name, d.watched_on, d.rating,
                  d.liked AS "liked: bool", d.rewatch AS "rewatch: bool",
                  d.review AS "review!", d.spoiler AS "spoiler: bool",
                  a.version AS "avatar_version?"
           FROM diary_entries d JOIN users u ON u.id = d.user_id
           LEFT JOIN user_avatars a ON a.user_id = u.id
           WHERE d.media_id = ? AND d.review IS NOT NULL AND d.review != ''
             AND u.disabled = 0 AND (u.profile_public = 1 OR u.id = ?)
           ORDER BY d.created_at DESC LIMIT 50"#,
        media_id,
        viewer_id
    )
    .fetch_all(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags() {
        assert_eq!(
            parse_tags(" Cinéma, cinéma ,  , noël"),
            vec!["cinéma", "noël"]
        );
        assert_eq!(parse_tags(&"a,".repeat(5)), vec!["a"]);
        assert_eq!(
            parse_tags(&(0..30).map(|i| i.to_string()).collect::<Vec<_>>().join(",")).len(),
            MAX_TAGS
        );
    }
}
