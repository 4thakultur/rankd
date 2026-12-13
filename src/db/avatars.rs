// SPDX-License-Identifier: AGPL-3.0-only
//! Users' profile pictures (synced from Jellyfin).

use sqlx::SqlitePool;

use crate::util::now;

pub struct Avatar {
    pub content_type: String,
    pub data: Vec<u8>,
}

/// Store (or replace) a user's picture. Returns true if it changed.
pub async fn set(
    db: &SqlitePool,
    user_id: i64,
    content_type: &str,
    data: &[u8],
) -> Result<bool, sqlx::Error> {
    use sha2::{Digest, Sha256};
    let version = hex::encode(&Sha256::digest(data)[..8]);
    if self::version(db, user_id).await?.as_deref() == Some(version.as_str()) {
        return Ok(false);
    }
    let now = now();
    sqlx::query!(
        "INSERT INTO user_avatars (user_id, content_type, data, version, updated_at)
         VALUES (?, ?, ?, ?, ?)
         ON CONFLICT (user_id) DO UPDATE SET content_type = excluded.content_type,
             data = excluded.data, version = excluded.version, updated_at = excluded.updated_at",
        user_id,
        content_type,
        data,
        version,
        now
    )
    .execute(db)
    .await?;
    Ok(true)
}

pub async fn delete(db: &SqlitePool, user_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query!("DELETE FROM user_avatars WHERE user_id = ?", user_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn get(db: &SqlitePool, user_id: i64) -> Result<Option<Avatar>, sqlx::Error> {
    sqlx::query_as!(
        Avatar,
        "SELECT content_type, data FROM user_avatars WHERE user_id = ?",
        user_id
    )
    .fetch_optional(db)
    .await
}

/// Cache-busting version of the user's picture, if they have one.
pub async fn version(db: &SqlitePool, user_id: i64) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT version FROM user_avatars WHERE user_id = ?",
        user_id
    )
    .fetch_optional(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn set_replace_delete() {
        let db = crate::db::test_pool().await;
        let uid = crate::db::users::create(
            &db,
            crate::db::users::NewUser {
                username: "alice",
                display_name: "Alice",
                password_hash: None,
                role: "user",
                jellyfin_id: Some("jf"),
            },
        )
        .await
        .unwrap();
        assert!(version(&db, uid).await.unwrap().is_none());
        assert!(set(&db, uid, "image/png", b"one").await.unwrap());
        let v1 = version(&db, uid).await.unwrap().unwrap();
        assert!(
            !set(&db, uid, "image/png", b"one").await.unwrap(),
            "unchanged"
        );
        assert!(set(&db, uid, "image/jpeg", b"two").await.unwrap());
        assert_ne!(version(&db, uid).await.unwrap().unwrap(), v1);
        assert_eq!(get(&db, uid).await.unwrap().unwrap().data, b"two");
        delete(&db, uid).await.unwrap();
        assert!(get(&db, uid).await.unwrap().is_none());
    }
}
