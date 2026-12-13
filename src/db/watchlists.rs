// SPDX-License-Identifier: AGPL-3.0-only
//! Watchlists: any number of user-named lists ("Horror", "Fantasy"…), private to their
//! owner. There is no built-in one: a user starts with none and creates their own.

use sqlx::SqlitePool;

use crate::db::media::PosterItem;
use crate::domain::MediaType;
use crate::util::now;

pub const MAX_NAME: usize = 60;
/// Posters shown on a watchlist's cover mosaic.
const COVER_POSTERS: i64 = 4;

#[derive(Debug, Clone)]
pub struct Watchlist {
    pub id: i64,
    pub name: String,
    pub item_count: i64,
}

/// A watchlist with up to four poster paths for its cover.
#[derive(Debug, Clone)]
pub struct WatchlistCard {
    pub list: Watchlist,
    pub covers: Vec<String>,
}

/// A watchlist and whether a given title is in it (title page sheet).
#[derive(Debug, Clone)]
pub struct Membership {
    pub list: Watchlist,
    pub contains: bool,
}

/// The user's watchlists, most recently changed first.
pub async fn for_user(db: &SqlitePool, user_id: i64) -> Result<Vec<Watchlist>, sqlx::Error> {
    sqlx::query_as!(
        Watchlist,
        r#"SELECT w.id AS "id!", w.name,
                  (SELECT COUNT(*) FROM watchlist_items i WHERE i.watchlist_id = w.id) AS "item_count!: i64"
           FROM watchlists w WHERE w.user_id = ?
           ORDER BY w.updated_at DESC, w.id DESC"#,
        user_id
    )
    .fetch_all(db)
    .await
}

pub async fn cards(db: &SqlitePool, user_id: i64) -> Result<Vec<WatchlistCard>, sqlx::Error> {
    let mut out = vec![];
    for list in for_user(db, user_id).await? {
        let covers = covers(db, list.id).await?;
        out.push(WatchlistCard { list, covers });
    }
    Ok(out)
}

/// Poster paths of the most recently added titles, for a watchlist's artwork.
pub async fn covers(db: &SqlitePool, list_id: i64) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT m.poster_path AS "p!" FROM watchlist_items i JOIN media m ON m.id = i.media_id
               WHERE i.watchlist_id = ? AND m.poster_path IS NOT NULL
               ORDER BY i.added_at DESC LIMIT ?"#,
        list_id,
        COVER_POSTERS
    )
    .fetch_all(db)
    .await
}

/// A watchlist owned by `user_id`.
pub async fn get(db: &SqlitePool, user_id: i64, id: i64) -> Result<Option<Watchlist>, sqlx::Error> {
    sqlx::query_as!(
        Watchlist,
        r#"SELECT w.id AS "id!", w.name,
                  (SELECT COUNT(*) FROM watchlist_items i WHERE i.watchlist_id = w.id) AS "item_count!: i64"
           FROM watchlists w WHERE w.id = ? AND w.user_id = ?"#,
        id,
        user_id
    )
    .fetch_optional(db)
    .await
}

pub async fn create(db: &SqlitePool, user_id: i64, name: &str) -> Result<i64, sqlx::Error> {
    let now = now();
    Ok(sqlx::query!(
        "INSERT INTO watchlists (user_id, name, created_at, updated_at) VALUES (?, ?, ?, ?)",
        user_id,
        name,
        now,
        now
    )
    .execute(db)
    .await?
    .last_insert_rowid())
}

/// Rename one of the user's watchlists.
pub async fn rename(
    db: &SqlitePool,
    user_id: i64,
    id: i64,
    name: &str,
) -> Result<bool, sqlx::Error> {
    let now = now();
    Ok(sqlx::query!(
        "UPDATE watchlists SET name = ?, updated_at = ? WHERE id = ? AND user_id = ?",
        name,
        now,
        id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1)
}

/// Delete one of the user's watchlists.
pub async fn delete(db: &SqlitePool, user_id: i64, id: i64) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query!(
        "DELETE FROM watchlists WHERE id = ? AND user_id = ?",
        id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1)
}

/// Titles of a watchlist, most recently added first, with the owner's rating and like.
pub async fn items(
    db: &SqlitePool,
    watchlist_id: i64,
    kind: Option<MediaType>,
) -> Result<Vec<PosterItem>, sqlx::Error> {
    let k = kind.map(MediaType::as_str);
    sqlx::query_as!(
        PosterItem,
        r#"SELECT m.media_type, m.tmdb_id, m.title, m.year, m.poster_path, um.rating,
                  COALESCE(um.liked, 0) AS "liked!: bool"
           FROM watchlist_items i
           JOIN watchlists w ON w.id = i.watchlist_id
           JOIN media m ON m.id = i.media_id
           LEFT JOIN user_media um ON um.user_id = w.user_id AND um.media_id = m.id
           WHERE i.watchlist_id = ? AND (? IS NULL OR m.media_type = ?)
           ORDER BY i.added_at DESC"#,
        watchlist_id,
        k,
        k
    )
    .fetch_all(db)
    .await
}

/// Titles in any of the user's watchlists (each once), most recently added first.
pub async fn all_items(
    db: &SqlitePool,
    user_id: i64,
    limit: i64,
) -> Result<Vec<PosterItem>, sqlx::Error> {
    sqlx::query_as!(
        PosterItem,
        r#"SELECT m.media_type, m.tmdb_id, m.title, m.year, m.poster_path, um.rating,
                  COALESCE(um.liked, 0) AS "liked!: bool"
           FROM media m
           JOIN (SELECT i.media_id, MAX(i.added_at) AS added_at
                 FROM watchlist_items i JOIN watchlists w ON w.id = i.watchlist_id
                 WHERE w.user_id = ? GROUP BY i.media_id) x ON x.media_id = m.id
           LEFT JOIN user_media um ON um.user_id = ? AND um.media_id = m.id
           ORDER BY x.added_at DESC, m.id DESC
           LIMIT ?"#,
        user_id,
        user_id,
        limit
    )
    .fetch_all(db)
    .await
}

/// Every watchlist of the user, flagged with whether it contains `media_id`.
pub async fn membership(
    db: &SqlitePool,
    user_id: i64,
    media_id: i64,
) -> Result<Vec<Membership>, sqlx::Error> {
    let lists = for_user(db, user_id).await?;
    let ids = sqlx::query_scalar!(
        r#"SELECT i.watchlist_id AS "id!" FROM watchlist_items i JOIN watchlists w ON w.id = i.watchlist_id
           WHERE w.user_id = ? AND i.media_id = ?"#,
        user_id,
        media_id
    )
    .fetch_all(db)
    .await?;
    Ok(lists
        .into_iter()
        .map(|list| Membership {
            contains: ids.contains(&list.id),
            list,
        })
        .collect())
}

/// Add or remove a title from one of the user's watchlists. Returns false if the
/// watchlist does not belong to the user.
pub async fn set_item(
    db: &SqlitePool,
    user_id: i64,
    watchlist_id: i64,
    media_id: i64,
    on: bool,
) -> Result<bool, sqlx::Error> {
    if get(db, user_id, watchlist_id).await?.is_none() {
        return Ok(false);
    }
    let now = now();
    if on {
        // Watchlists are private: adding to one is never published to the activity feed.
        sqlx::query!(
            "INSERT INTO watchlist_items (watchlist_id, media_id, added_at) VALUES (?, ?, ?)
             ON CONFLICT DO NOTHING",
            watchlist_id,
            media_id,
            now
        )
        .execute(db)
        .await?;
    } else {
        sqlx::query!(
            "DELETE FROM watchlist_items WHERE watchlist_id = ? AND media_id = ?",
            watchlist_id,
            media_id
        )
        .execute(db)
        .await?;
    }
    sqlx::query!(
        "UPDATE watchlists SET updated_at = ? WHERE id = ?",
        now,
        watchlist_id
    )
    .execute(db)
    .await?;
    Ok(true)
}

/// Remove a title from all of the user's watchlists (once it has been watched).
pub async fn remove_everywhere(
    db: &SqlitePool,
    user_id: i64,
    media_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "DELETE FROM watchlist_items WHERE media_id = ?
           AND watchlist_id IN (SELECT id FROM watchlists WHERE user_id = ?)",
        media_id,
        user_id
    )
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::users::{create as create_user, NewUser};

    async fn setup() -> (SqlitePool, i64, i64, i64) {
        let db = crate::db::test_pool().await;
        let mk = |name: &'static str| NewUser {
            username: name,
            display_name: name,
            password_hash: None,
            role: "user",
            jellyfin_id: None,
        };
        let a = create_user(&db, mk("ann")).await.unwrap();
        let b = create_user(&db, mk("ben")).await.unwrap();
        let now = now();
        let mid = sqlx::query!(
            "INSERT INTO media (media_type, tmdb_id, title, fetched_at) VALUES ('movie', 1, 'Heat', ?)",
            now
        )
        .execute(&db)
        .await
        .unwrap()
        .last_insert_rowid();
        (db, a, b, mid)
    }

    #[tokio::test]
    async fn no_builtin_watchlist() {
        let (db, a, b, _) = setup().await;
        assert!(for_user(&db, a).await.unwrap().is_empty(), "starts empty");
        let horror = create(&db, a, "Horreur").await.unwrap();
        let fantasy = create(&db, a, "Fantasy").await.unwrap();
        assert_eq!(for_user(&db, a).await.unwrap().len(), 2);
        assert!(rename(&db, a, horror, "Épouvante").await.unwrap());
        assert!(!rename(&db, b, horror, "x").await.unwrap(), "not the owner");
        assert!(!delete(&db, b, horror).await.unwrap(), "not the owner");
        assert!(delete(&db, a, horror).await.unwrap());
        // Every watchlist can be deleted, including the last one.
        assert!(delete(&db, a, fantasy).await.unwrap());
        assert!(for_user(&db, a).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn items_membership_and_ownership() {
        let (db, a, b, mid) = setup().await;
        let main = create(&db, a, "À voir").await.unwrap();
        let horror = create(&db, a, "Horreur").await.unwrap();
        assert!(set_item(&db, a, main, mid, true).await.unwrap());
        assert!(set_item(&db, a, horror, mid, true).await.unwrap());
        // Adding twice is a no-op.
        assert!(set_item(&db, a, horror, mid, true).await.unwrap());
        assert_eq!(items(&db, horror, None).await.unwrap().len(), 1);
        assert_eq!(
            items(&db, horror, Some(MediaType::Tv)).await.unwrap().len(),
            0
        );
        // Someone else's watchlist is off limits.
        assert!(!set_item(&db, b, horror, mid, false).await.unwrap());
        assert!(get(&db, b, horror).await.unwrap().is_none());

        let m = membership(&db, a, mid).await.unwrap();
        assert!(m.iter().all(|m| m.contains));
        assert_eq!(all_items(&db, a, 10).await.unwrap().len(), 1, "listed once");
        assert!(all_items(&db, b, 10).await.unwrap().is_empty());

        remove_everywhere(&db, a, mid).await.unwrap();
        assert!(membership(&db, a, mid)
            .await
            .unwrap()
            .iter()
            .all(|m| !m.contains));
    }
}
