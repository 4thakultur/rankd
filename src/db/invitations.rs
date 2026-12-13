// SPDX-License-Identifier: AGPL-3.0-only
//! Single-use invitation links created by admins.

use sqlx::SqlitePool;

use crate::util::now;

pub const INVITE_TTL: i64 = 7 * 24 * 3600;

#[derive(Debug, Clone)]
pub struct Invitation {
    pub id: i64,
    pub role: String,
}

pub async fn create(
    db: &SqlitePool,
    token_hash: &str,
    created_by: i64,
    role: &str,
) -> Result<(), sqlx::Error> {
    let now = now();
    let expires = now + INVITE_TTL;
    sqlx::query!(
        "INSERT INTO invitations (token_hash, created_by, role, created_at, expires_at) VALUES (?, ?, ?, ?, ?)",
        token_hash,
        created_by,
        role,
        now,
        expires
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn find_valid(
    db: &SqlitePool,
    token_hash: &str,
) -> Result<Option<Invitation>, sqlx::Error> {
    let now = now();
    sqlx::query_as!(
        Invitation,
        "SELECT id, role FROM invitations WHERE token_hash = ? AND used_at IS NULL AND expires_at > ?",
        token_hash,
        now
    )
    .fetch_optional(db)
    .await
}

/// Atomically mark an invitation used. Returns false if it was already consumed or expired
/// (single use, race-safe). Call before creating the account.
pub async fn claim(db: &SqlitePool, id: i64) -> Result<bool, sqlx::Error> {
    let now = now();
    let res = sqlx::query!(
        "UPDATE invitations SET used_at = ? WHERE id = ? AND used_at IS NULL AND expires_at > ?",
        now,
        id,
        now
    )
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Undo a claim when the account could not be created.
pub async fn release(db: &SqlitePool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE invitations SET used_at = NULL WHERE id = ? AND used_by IS NULL",
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Record which account a claimed invitation created.
pub async fn set_used_by(db: &SqlitePool, id: i64, user_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE invitations SET used_by = ? WHERE id = ?",
        user_id,
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct InvitationRow {
    pub id: i64,
    pub role: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub used_by: Option<String>,
}

pub async fn recent(db: &SqlitePool) -> Result<Vec<InvitationRow>, sqlx::Error> {
    sqlx::query_as!(
        InvitationRow,
        r#"SELECT i.id, i.role, i.created_at, i.expires_at, u.username AS "used_by?"
           FROM invitations i LEFT JOIN users u ON u.id = i.used_by
           ORDER BY i.created_at DESC LIMIT 20"#
    )
    .fetch_all(db)
    .await
}
