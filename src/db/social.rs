// SPDX-License-Identifier: AGPL-3.0-only
//! Follows, activity feed, profile stats.

use sqlx::SqlitePool;

use crate::domain::Rating;
use crate::util::now;

pub async fn is_following(
    db: &SqlitePool,
    follower: i64,
    followee: i64,
) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "n!: i64" FROM follows WHERE follower_id = ? AND followee_id = ?"#,
        follower,
        followee
    )
    .fetch_one(db)
    .await?
        > 0)
}

pub async fn set_following(
    db: &SqlitePool,
    follower: i64,
    followee: i64,
    on: bool,
) -> Result<(), sqlx::Error> {
    if follower == followee {
        return Ok(());
    }
    if on {
        let now = now();
        sqlx::query!(
            "INSERT INTO follows (follower_id, followee_id, created_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
            follower,
            followee,
            now
        )
        .execute(db)
        .await?;
    } else {
        sqlx::query!(
            "DELETE FROM follows WHERE follower_id = ? AND followee_id = ?",
            follower,
            followee
        )
        .execute(db)
        .await?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct FeedItem {
    pub kind: String,
    pub at: i64,
    pub rating: Option<i64>,
    pub username: String,
    pub display_name: String,
    pub media_type: Option<String>,
    pub tmdb_id: Option<i64>,
    pub title: Option<String>,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub review: Option<String>,
    pub spoiler: Option<bool>,
    pub rewatch: Option<bool>,
    pub list_id: Option<i64>,
    pub list_name: Option<String>,
}

impl FeedItem {
    pub fn stars(&self) -> String {
        self.rating
            .and_then(|r| Rating::new(r).ok())
            .map(|r| r.to_string())
            .unwrap_or_default()
    }

    pub fn initial(&self) -> String {
        self.display_name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
    }

    pub fn verb_key(&self) -> &'static str {
        match self.kind.as_str() {
            "diary" if self.rewatch == Some(true) => "feed.rewatched",
            "diary" => "feed.watched",
            "review" => "feed.reviewed",
            "rating" => "feed.rated",
            "like" => "feed.liked",
            "list_add" => "feed.list_added",
            _ => "feed.other",
        }
    }

    pub fn ago(&self) -> String {
        crate::util::ago(self.at)
    }
}

/// Activity of the viewer and the people they follow (visible profiles only).
pub async fn feed(
    db: &SqlitePool,
    viewer: i64,
    limit: i64,
    before: i64,
) -> Result<Vec<FeedItem>, sqlx::Error> {
    sqlx::query_as!(
        FeedItem,
        r#"SELECT a.kind, a.at, a.rating, u.username, u.display_name,
                  m.media_type AS "media_type?", m.tmdb_id AS "tmdb_id?", m.title AS "title?", m.year, m.poster_path,
                  d.review, d.spoiler AS "spoiler?: bool", d.rewatch AS "rewatch?: bool",
                  l.id AS "list_id?", l.name AS "list_name?"
           FROM activity a
           JOIN users u ON u.id = a.user_id
           LEFT JOIN media m ON m.id = a.media_id
           LEFT JOIN diary_entries d ON d.id = a.entry_id
           LEFT JOIN lists l ON l.id = a.list_id
           WHERE a.at < ? AND u.disabled = 0
             AND (a.user_id = ? OR (u.profile_public = 1 AND a.user_id IN
                   (SELECT followee_id FROM follows WHERE follower_id = ?)))
           ORDER BY a.at DESC, a.id DESC LIMIT ?"#,
        before,
        viewer,
        viewer,
        limit
    )
    .fetch_all(db)
    .await
}

#[derive(Debug, Clone, Default)]
pub struct ProfileStats {
    pub movies: i64,
    pub shows: i64,
    pub this_year: i64,
    pub followers: i64,
    pub following: i64,
}

pub async fn profile_stats(
    db: &SqlitePool,
    user_id: i64,
    year: i32,
) -> Result<ProfileStats, sqlx::Error> {
    let y = format!("{year}-01-01");
    let row = sqlx::query!(
        r#"SELECT
            (SELECT COUNT(*) FROM user_media um JOIN media m ON m.id = um.media_id
               WHERE um.user_id = ?1 AND um.watched = 1 AND m.media_type = 'movie') AS "movies!: i64",
            (SELECT COUNT(*) FROM user_media um JOIN media m ON m.id = um.media_id
               WHERE um.user_id = ?1 AND um.watched = 1 AND m.media_type = 'tv') AS "shows!: i64",
            (SELECT COUNT(*) FROM diary_entries WHERE user_id = ?1 AND watched_on >= ?2) AS "this_year!: i64",
            (SELECT COUNT(*) FROM follows WHERE followee_id = ?1) AS "followers!: i64",
            (SELECT COUNT(*) FROM follows WHERE follower_id = ?1) AS "following!: i64""#,
        user_id,
        y
    )
    .fetch_one(db)
    .await?;
    Ok(ProfileStats {
        movies: row.movies,
        shows: row.shows,
        this_year: row.this_year,
        followers: row.followers,
        following: row.following,
    })
}

#[derive(Debug, Clone)]
pub struct Member {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub following: bool,
    pub avatar_version: Option<String>,
}

impl Member {
    pub fn initial(&self) -> String {
        self.display_name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
    }
}

pub async fn members(db: &SqlitePool, viewer: i64) -> Result<Vec<Member>, sqlx::Error> {
    sqlx::query_as!(
        Member,
        r#"SELECT u.id, u.username, u.display_name,
                  EXISTS (SELECT 1 FROM follows f WHERE f.follower_id = ?1 AND f.followee_id = u.id) AS "following!: bool",
                  a.version AS "avatar_version?"
           FROM users u LEFT JOIN user_avatars a ON a.user_id = u.id
           WHERE u.disabled = 0 AND u.id != ?1 AND u.profile_public = 1
           ORDER BY u.display_name"#,
        viewer
    )
    .fetch_all(db)
    .await
}
