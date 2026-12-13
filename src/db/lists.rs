// SPDX-License-Identifier: AGPL-3.0-only
//! Personal and collaborative lists (ranked or not), with per-item notes and history.

use sqlx::SqlitePool;

use crate::util::now;

#[derive(Debug, Clone)]
pub struct List {
    pub id: i64,
    pub owner_id: i64,
    pub owner_username: String,
    pub owner_display_name: String,
    pub owner_public: bool,
    pub name: String,
    pub description: Option<String>,
    pub ranked: bool,
    pub collaborative: bool,
    pub item_count: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    pub view: bool,
    pub edit: bool,
    pub owner: bool,
}

pub async fn get(db: &SqlitePool, id: i64) -> Result<Option<List>, sqlx::Error> {
    sqlx::query_as!(
        List,
        r#"SELECT l.id, l.owner_id, u.username AS owner_username, u.display_name AS owner_display_name,
                  u.profile_public AS "owner_public: bool",
                  l.name, l.description, l.ranked AS "ranked: bool", l.collaborative AS "collaborative: bool",
                  (SELECT COUNT(*) FROM list_items i WHERE i.list_id = l.id) AS "item_count!: i64"
           FROM lists l JOIN users u ON u.id = l.owner_id WHERE l.id = ?"#,
        id
    )
    .fetch_optional(db)
    .await
}

pub async fn access(db: &SqlitePool, list: &List, user_id: i64) -> Result<Access, sqlx::Error> {
    let owner = list.owner_id == user_id;
    let editor = list.collaborative
        && sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "n!: i64" FROM list_editors WHERE list_id = ? AND user_id = ?"#,
            list.id,
            user_id
        )
        .fetch_one(db)
        .await?
            > 0;
    Ok(Access {
        view: owner || editor || list.owner_public,
        edit: owner || editor,
        owner,
    })
}

/// Lists the user owns or can edit.
pub async fn for_user(db: &SqlitePool, user_id: i64) -> Result<Vec<List>, sqlx::Error> {
    sqlx::query_as!(
        List,
        r#"SELECT l.id, l.owner_id, u.username AS owner_username, u.display_name AS owner_display_name,
                  u.profile_public AS "owner_public: bool",
                  l.name, l.description, l.ranked AS "ranked: bool", l.collaborative AS "collaborative: bool",
                  (SELECT COUNT(*) FROM list_items i WHERE i.list_id = l.id) AS "item_count!: i64"
           FROM lists l JOIN users u ON u.id = l.owner_id
           WHERE l.owner_id = ?1
              OR (l.collaborative = 1 AND l.id IN (SELECT list_id FROM list_editors WHERE user_id = ?1))
           ORDER BY l.updated_at DESC"#,
        user_id
    )
    .fetch_all(db)
    .await
}

/// Collections owned by `owner`, most recently changed first.
pub async fn owned_by(db: &SqlitePool, owner: i64) -> Result<Vec<List>, sqlx::Error> {
    sqlx::query_as!(
        List,
        r#"SELECT l.id, l.owner_id, u.username AS owner_username, u.display_name AS owner_display_name,
                  u.profile_public AS "owner_public: bool",
                  l.name, l.description, l.ranked AS "ranked: bool", l.collaborative AS "collaborative: bool",
                  (SELECT COUNT(*) FROM list_items i WHERE i.list_id = l.id) AS "item_count!: i64"
           FROM lists l JOIN users u ON u.id = l.owner_id
           WHERE l.owner_id = ? ORDER BY l.updated_at DESC"#,
        owner
    )
    .fetch_all(db)
    .await
}

/// Posters shown on a collection's artwork.
const COVER_POSTERS: i64 = 4;

/// A collection with up to four poster paths for its artwork.
#[derive(Debug, Clone)]
pub struct Card {
    pub list: List,
    pub covers: Vec<String>,
}

/// Poster paths of the first titles (in list order), for a collection's artwork.
pub async fn covers(db: &SqlitePool, list_id: i64) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT m.poster_path AS "p!" FROM list_items i JOIN media m ON m.id = i.media_id
               WHERE i.list_id = ? AND m.poster_path IS NOT NULL
               ORDER BY i.position, i.id LIMIT ?"#,
        list_id,
        COVER_POSTERS
    )
    .fetch_all(db)
    .await
}

/// Attach artwork to each collection.
pub async fn with_covers(db: &SqlitePool, lists: Vec<List>) -> Result<Vec<Card>, sqlx::Error> {
    let mut out = Vec::with_capacity(lists.len());
    for list in lists {
        let covers = covers(db, list.id).await?;
        out.push(Card { list, covers });
    }
    Ok(out)
}

/// A collection the user can edit, and whether a given title is in it (title page sheet).
#[derive(Debug, Clone)]
pub struct Pick {
    pub id: i64,
    pub name: String,
    pub item_count: i64,
    pub contains: bool,
    pub cover: Option<String>,
}

pub async fn picks(db: &SqlitePool, user_id: i64, media_id: i64) -> Result<Vec<Pick>, sqlx::Error> {
    sqlx::query_as!(
        Pick,
        r#"SELECT l.id AS "id!: i64", l.name,
                  (SELECT COUNT(*) FROM list_items i WHERE i.list_id = l.id) AS "item_count!: i64",
                  EXISTS (SELECT 1 FROM list_items i WHERE i.list_id = l.id AND i.media_id = ?2) AS "contains!: bool",
                  (SELECT m.poster_path FROM list_items i JOIN media m ON m.id = i.media_id
                     WHERE i.list_id = l.id AND m.poster_path IS NOT NULL
                     ORDER BY i.position, i.id LIMIT 1) AS "cover?: String"
           FROM lists l
           WHERE l.owner_id = ?1
              OR (l.collaborative = 1 AND l.id IN (SELECT list_id FROM list_editors WHERE user_id = ?1))
           ORDER BY l.updated_at DESC"#,
        user_id,
        media_id
    )
    .fetch_all(db)
    .await
}

/// Remove a title from a collection by media id.
pub async fn remove_media(
    db: &SqlitePool,
    list_id: i64,
    media_id: i64,
    user_id: i64,
) -> Result<(), sqlx::Error> {
    let removed = sqlx::query!(
        "DELETE FROM list_items WHERE list_id = ? AND media_id = ?",
        list_id,
        media_id
    )
    .execute(db)
    .await?
    .rows_affected();
    if removed > 0 {
        history(db, list_id, user_id, "remove", Some(media_id)).await?;
    }
    Ok(())
}

pub async fn create(
    db: &SqlitePool,
    owner: i64,
    name: &str,
    description: Option<&str>,
    ranked: bool,
    collaborative: bool,
) -> Result<i64, sqlx::Error> {
    let now = now();
    Ok(sqlx::query!(
        "INSERT INTO lists (owner_id, name, description, ranked, collaborative, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        owner,
        name,
        description,
        ranked,
        collaborative,
        now,
        now
    )
    .execute(db)
    .await?
    .last_insert_rowid())
}

pub async fn update(
    db: &SqlitePool,
    id: i64,
    name: &str,
    description: Option<&str>,
    ranked: bool,
    collaborative: bool,
) -> Result<(), sqlx::Error> {
    let now = now();
    sqlx::query!(
        "UPDATE lists SET name = ?, description = ?, ranked = ?, collaborative = ?, updated_at = ? WHERE id = ?",
        name,
        description,
        ranked,
        collaborative,
        now,
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn delete(db: &SqlitePool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query!("DELETE FROM lists WHERE id = ?", id)
        .execute(db)
        .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Item {
    pub id: i64,
    pub position: i64,
    pub note: Option<String>,
    pub media_id: i64,
    pub media_type: String,
    pub tmdb_id: i64,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub runtime_minutes: Option<i64>,
    pub genres: String,
    pub added_by: Option<String>,
}

pub async fn items(db: &SqlitePool, list_id: i64) -> Result<Vec<Item>, sqlx::Error> {
    sqlx::query_as!(
        Item,
        r#"SELECT i.id, i.position, i.note, m.id AS media_id, m.media_type, m.tmdb_id, m.title, m.year,
                  m.poster_path, m.runtime_minutes, m.genres, u.display_name AS "added_by?"
           FROM list_items i JOIN media m ON m.id = i.media_id
           LEFT JOIN users u ON u.id = i.added_by
           WHERE i.list_id = ? ORDER BY i.position, i.id"#,
        list_id
    )
    .fetch_all(db)
    .await
}

async fn history(
    db: &SqlitePool,
    list_id: i64,
    user_id: i64,
    action: &str,
    media_id: Option<i64>,
) -> Result<(), sqlx::Error> {
    let now = now();
    sqlx::query!(
        "INSERT INTO list_history (list_id, user_id, action, media_id, at) VALUES (?, ?, ?, ?, ?)",
        list_id,
        user_id,
        action,
        media_id,
        now
    )
    .execute(db)
    .await?;
    sqlx::query!("UPDATE lists SET updated_at = ? WHERE id = ?", now, list_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Append a title. Returns false if it was already in the list.
pub async fn add_item(
    db: &SqlitePool,
    list_id: i64,
    media_id: i64,
    user_id: i64,
) -> Result<bool, sqlx::Error> {
    let now = now();
    let res = sqlx::query!(
        "INSERT INTO list_items (list_id, media_id, position, added_by, added_at)
         VALUES (?1, ?2, COALESCE((SELECT MAX(position) FROM list_items WHERE list_id = ?1), 0) + 1, ?3, ?4)
         ON CONFLICT (list_id, media_id) DO NOTHING",
        list_id,
        media_id,
        user_id,
        now
    )
    .execute(db)
    .await?;
    let added = res.rows_affected() == 1;
    if added {
        history(db, list_id, user_id, "add", Some(media_id)).await?;
        sqlx::query!(
            "INSERT INTO activity (user_id, kind, media_id, list_id, at) VALUES (?, 'list_add', ?, ?, ?)",
            user_id,
            media_id,
            list_id,
            now
        )
        .execute(db)
        .await?;
    }
    Ok(added)
}

pub async fn remove_item(
    db: &SqlitePool,
    list_id: i64,
    item_id: i64,
    user_id: i64,
) -> Result<(), sqlx::Error> {
    let media_id = sqlx::query_scalar!(
        "DELETE FROM list_items WHERE id = ? AND list_id = ? RETURNING media_id",
        item_id,
        list_id
    )
    .fetch_optional(db)
    .await?;
    if let Some(mid) = media_id {
        history(db, list_id, user_id, "remove", Some(mid)).await?;
    }
    Ok(())
}

pub async fn set_note(
    db: &SqlitePool,
    list_id: i64,
    item_id: i64,
    note: Option<&str>,
    user_id: i64,
) -> Result<(), sqlx::Error> {
    let media_id = sqlx::query_scalar!(
        "UPDATE list_items SET note = ? WHERE id = ? AND list_id = ? RETURNING media_id",
        note,
        item_id,
        list_id
    )
    .fetch_optional(db)
    .await?;
    if let Some(mid) = media_id {
        history(db, list_id, user_id, "note", Some(mid)).await?;
    }
    Ok(())
}

/// Move an item up (-1) or down (+1) by swapping positions with its neighbour.
pub async fn move_item(
    db: &SqlitePool,
    list_id: i64,
    item_id: i64,
    delta: i64,
    user_id: i64,
) -> Result<(), sqlx::Error> {
    let all = items(db, list_id).await?;
    let Some(idx) = all.iter().position(|i| i.id == item_id) else {
        return Ok(());
    };
    let Some(other) = idx
        .checked_add_signed(delta as isize)
        .and_then(|j| all.get(j))
    else {
        return Ok(());
    };
    let me = &all[idx];
    let mut tx = db.begin().await?;
    // Renumber densely so positions stay unique even after deletions.
    for (n, it) in all.iter().enumerate() {
        let pos = if it.id == me.id {
            idx as i64 + delta + 1
        } else if it.id == other.id {
            idx as i64 + 1
        } else {
            n as i64 + 1
        };
        sqlx::query!(
            "UPDATE list_items SET position = ? WHERE id = ?",
            pos,
            it.id
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    history(db, list_id, user_id, "move", Some(me.media_id)).await
}

#[derive(Debug, Clone)]
pub struct Editor {
    pub id: i64,
    pub username: String,
    pub display_name: String,
}

pub async fn editors(db: &SqlitePool, list_id: i64) -> Result<Vec<Editor>, sqlx::Error> {
    sqlx::query_as!(
        Editor,
        "SELECT u.id, u.username, u.display_name FROM list_editors e JOIN users u ON u.id = e.user_id
         WHERE e.list_id = ? ORDER BY u.display_name",
        list_id
    )
    .fetch_all(db)
    .await
}

pub async fn add_editor(db: &SqlitePool, list_id: i64, user_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "INSERT INTO list_editors (list_id, user_id) VALUES (?, ?) ON CONFLICT DO NOTHING",
        list_id,
        user_id
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn remove_editor(db: &SqlitePool, list_id: i64, user_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "DELETE FROM list_editors WHERE list_id = ? AND user_id = ?",
        list_id,
        user_id
    )
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct HistoryRow {
    pub at: i64,
    pub action: String,
    pub who: Option<String>,
    pub title: Option<String>,
}

impl HistoryRow {
    pub fn ago(&self) -> String {
        crate::util::ago(self.at)
    }

    pub fn action_key(&self) -> &'static str {
        match self.action.as_str() {
            "add" => "lists.history.add",
            "remove" => "lists.history.remove",
            "note" => "lists.history.note",
            _ => "lists.history.move",
        }
    }
}

pub async fn recent_history(db: &SqlitePool, list_id: i64) -> Result<Vec<HistoryRow>, sqlx::Error> {
    sqlx::query_as!(
        HistoryRow,
        r#"SELECT h.at, h.action, u.display_name AS "who?", m.title AS "title?"
           FROM list_history h LEFT JOIN users u ON u.id = h.user_id LEFT JOIN media m ON m.id = h.media_id
           WHERE h.list_id = ? ORDER BY h.at DESC, h.id DESC LIMIT 30"#,
        list_id
    )
    .fetch_all(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::users::{create as create_user, NewUser};

    #[tokio::test]
    async fn add_move_and_access() {
        let db = crate::db::test_pool().await;
        let mk = |n: &'static str| NewUser {
            username: n,
            display_name: n,
            password_hash: None,
            role: "user",
            jellyfin_id: None,
        };
        let a = create_user(&db, mk("ann")).await.unwrap();
        let b = create_user(&db, mk("ben")).await.unwrap();
        let mut mids = vec![];
        for i in 1..=3 {
            let id = sqlx::query_scalar!(
                r#"INSERT INTO media (media_type, tmdb_id, title, fetched_at) VALUES ('movie', ?, 'T', 0) RETURNING id AS "id!""#,
                i
            )
            .fetch_one(&db)
            .await
            .unwrap();
            mids.push(id);
        }
        let l = create(&db, a, "Top", None, true, true).await.unwrap();
        for m in &mids {
            assert!(add_item(&db, l, *m, a).await.unwrap());
        }
        assert!(!add_item(&db, l, mids[0], a).await.unwrap());
        let its = items(&db, l).await.unwrap();
        move_item(&db, l, its[2].id, -1, a).await.unwrap();
        let order: Vec<i64> = items(&db, l)
            .await
            .unwrap()
            .iter()
            .map(|i| i.media_id)
            .collect();
        assert_eq!(order, vec![mids[0], mids[2], mids[1]]);

        let list = get(&db, l).await.unwrap().unwrap();
        assert!(!access(&db, &list, b).await.unwrap().edit);
        add_editor(&db, l, b).await.unwrap();
        assert!(access(&db, &list, b).await.unwrap().edit);
        assert!(!access(&db, &list, b).await.unwrap().owner);
        assert_eq!(recent_history(&db, l).await.unwrap().len(), 4);
    }
}
