// SPDX-License-Identifier: AGPL-3.0-only
//! Users, TOTP secrets, recovery codes and session listing.

use sqlx::SqlitePool;

use crate::util::now;

#[derive(Debug, Clone)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub password_hash: Option<String>,
    pub role: String,
    pub jellyfin_id: Option<String>,
    pub totp_secret_enc: Option<Vec<u8>>,
    pub totp_enabled: bool,
    pub totp_last_step: Option<i64>,
    pub profile_public: bool,
    pub disabled: bool,
}

/// Usernames: 3–32 chars, lowercase letters, digits, `_`, `-`, `.`.
pub fn valid_username(s: &str) -> bool {
    (3..=32).contains(&s.len())
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
}

pub fn normalize_username(s: &str) -> String {
    s.trim().to_lowercase()
}

macro_rules! select_user {
    ($where:literal, $($arg:expr),*) => {
        sqlx::query_as!(
            User,
            r#"SELECT id, username, display_name, password_hash, role, jellyfin_id, totp_secret_enc,
                      totp_enabled AS "totp_enabled: bool", totp_last_step,
                      profile_public AS "profile_public: bool", disabled AS "disabled: bool"
               FROM users WHERE "# + $where,
            $($arg),*
        )
    };
}

pub async fn by_username(db: &SqlitePool, username: &str) -> Result<Option<User>, sqlx::Error> {
    select_user!("username = ?", username)
        .fetch_optional(db)
        .await
}

pub async fn by_id(db: &SqlitePool, id: i64) -> Result<Option<User>, sqlx::Error> {
    select_user!("id = ?", id).fetch_optional(db).await
}

pub async fn by_jellyfin_id(db: &SqlitePool, jid: &str) -> Result<Option<User>, sqlx::Error> {
    select_user!("jellyfin_id = ?", jid)
        .fetch_optional(db)
        .await
}

pub async fn count_local_admins(db: &SqlitePool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT COUNT(*) FROM users WHERE role = 'admin' AND password_hash IS NOT NULL AND disabled = 0"
    )
    .fetch_one(db)
    .await
}

pub async fn count(db: &SqlitePool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!("SELECT COUNT(*) FROM users")
        .fetch_one(db)
        .await
}

pub struct NewUser<'a> {
    pub username: &'a str,
    pub display_name: &'a str,
    pub password_hash: Option<&'a str>,
    pub role: &'a str,
    pub jellyfin_id: Option<&'a str>,
}

pub async fn create(db: &SqlitePool, u: NewUser<'_>) -> Result<i64, sqlx::Error> {
    let now = now();
    let id = sqlx::query!(
        "INSERT INTO users (username, display_name, password_hash, role, jellyfin_id, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        u.username,
        u.display_name,
        u.password_hash,
        u.role,
        u.jellyfin_id,
        now,
        now
    )
    .execute(db)
    .await?
    .last_insert_rowid();
    Ok(id)
}

/// Store a pending (not yet confirmed) TOTP secret.
pub async fn set_pending_totp(
    db: &SqlitePool,
    user_id: i64,
    secret_enc: &[u8],
) -> Result<(), sqlx::Error> {
    let now = now();
    sqlx::query!(
        "UPDATE users SET totp_secret_enc = ?, totp_enabled = 0, totp_last_step = NULL, updated_at = ? WHERE id = ?",
        secret_enc,
        now,
        user_id
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn enable_totp(db: &SqlitePool, user_id: i64, step: i64) -> Result<(), sqlx::Error> {
    let now = now();
    sqlx::query!(
        "UPDATE users SET totp_enabled = 1, totp_last_step = ?, updated_at = ? WHERE id = ?",
        step,
        now,
        user_id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Record the last accepted step. Only moves forward, so concurrent requests can't replay.
/// Returns false if another request already consumed this (or a later) step.
pub async fn consume_totp_step(
    db: &SqlitePool,
    user_id: i64,
    step: i64,
) -> Result<bool, sqlx::Error> {
    let res = sqlx::query!(
        "UPDATE users SET totp_last_step = ? WHERE id = ? AND (totp_last_step IS NULL OR totp_last_step < ?)",
        step,
        user_id,
        step
    )
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}

pub async fn disable_totp(db: &SqlitePool, user_id: i64) -> Result<(), sqlx::Error> {
    let now = now();
    let mut tx = db.begin().await?;
    sqlx::query!(
        "UPDATE users SET totp_secret_enc = NULL, totp_enabled = 0, totp_last_step = NULL, updated_at = ? WHERE id = ?",
        now,
        user_id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM recovery_codes WHERE user_id = ?", user_id)
        .execute(&mut *tx)
        .await?;
    // A sign-in halfway through the old second factor must start over.
    sqlx::query!("DELETE FROM preauth_tokens WHERE user_id = ?", user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

pub async fn replace_recovery_codes(
    db: &SqlitePool,
    user_id: i64,
    hashes: &[String],
) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    sqlx::query!("DELETE FROM recovery_codes WHERE user_id = ?", user_id)
        .execute(&mut *tx)
        .await?;
    for h in hashes {
        sqlx::query!(
            "INSERT INTO recovery_codes (user_id, code_hash) VALUES (?, ?)",
            user_id,
            h
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

pub struct RecoveryCode {
    pub id: i64,
    pub code_hash: String,
}

pub async fn unused_recovery_codes(
    db: &SqlitePool,
    user_id: i64,
) -> Result<Vec<RecoveryCode>, sqlx::Error> {
    sqlx::query_as!(
        RecoveryCode,
        "SELECT id, code_hash FROM recovery_codes WHERE user_id = ? AND used_at IS NULL",
        user_id
    )
    .fetch_all(db)
    .await
}

/// Mark a recovery code used. Returns false if it was already used (race).
pub async fn use_recovery_code(db: &SqlitePool, id: i64) -> Result<bool, sqlx::Error> {
    let now = now();
    let res = sqlx::query!(
        "UPDATE recovery_codes SET used_at = ? WHERE id = ? AND used_at IS NULL",
        now,
        id
    )
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Set the password and drop pending second-factor sign-ins made with the old one.
pub async fn set_password(db: &SqlitePool, user_id: i64, hash: &str) -> Result<(), sqlx::Error> {
    let now = now();
    let mut tx = db.begin().await?;
    sqlx::query!(
        "UPDATE users SET password_hash = ?, updated_at = ? WHERE id = ?",
        hash,
        now,
        user_id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM preauth_tokens WHERE user_id = ?", user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

pub async fn set_profile(
    db: &SqlitePool,
    user_id: i64,
    display_name: &str,
    public: bool,
) -> Result<(), sqlx::Error> {
    let now = now();
    sqlx::query!(
        "UPDATE users SET display_name = ?, profile_public = ?, updated_at = ? WHERE id = ?",
        display_name,
        public,
        now,
        user_id
    )
    .execute(db)
    .await?;
    Ok(())
}

// --- Pre-auth tokens (password OK, second factor pending) -----------------------------

pub async fn create_preauth(
    db: &SqlitePool,
    token_hash: &str,
    user_id: i64,
    ttl: i64,
) -> Result<(), sqlx::Error> {
    let expires = now() + ttl;
    sqlx::query!(
        "INSERT INTO preauth_tokens (token_hash, user_id, expires_at) VALUES (?, ?, ?)",
        token_hash,
        user_id,
        expires
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn preauth_user(db: &SqlitePool, token_hash: &str) -> Result<Option<i64>, sqlx::Error> {
    let now = now();
    sqlx::query_scalar!(
        "SELECT user_id FROM preauth_tokens WHERE token_hash = ? AND expires_at > ?",
        token_hash,
        now
    )
    .fetch_optional(db)
    .await
}

pub async fn delete_preauth(db: &SqlitePool, token_hash: &str) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "DELETE FROM preauth_tokens WHERE token_hash = ?",
        token_hash
    )
    .execute(db)
    .await?;
    Ok(())
}

// --- Sessions ----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub id_hash: String,
    pub user_agent: Option<String>,
    pub ip: Option<String>,
    pub created_at: i64,
    pub last_seen_at: i64,
}

pub async fn sessions_of(db: &SqlitePool, user_id: i64) -> Result<Vec<SessionInfo>, sqlx::Error> {
    let now = now();
    sqlx::query_as!(
        SessionInfo,
        r#"SELECT id_hash AS "id_hash!", user_agent, ip, created_at, last_seen_at FROM sessions
         WHERE user_id = ? AND expires_at > ? ORDER BY last_seen_at DESC"#,
        user_id,
        now
    )
    .fetch_all(db)
    .await
}

pub async fn revoke_session(
    db: &SqlitePool,
    user_id: i64,
    id_hash: &str,
) -> Result<bool, sqlx::Error> {
    let res = sqlx::query!(
        "DELETE FROM sessions WHERE user_id = ? AND id_hash = ?",
        user_id,
        id_hash
    )
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}

pub async fn revoke_other_sessions(
    db: &SqlitePool,
    user_id: i64,
    keep: &str,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query!(
        "DELETE FROM sessions WHERE user_id = ? AND id_hash != ?",
        user_id,
        keep
    )
    .execute(db)
    .await?
    .rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames() {
        assert!(valid_username("alice"));
        assert!(valid_username("a.b-c_1"));
        assert!(!valid_username("al"));
        assert!(!valid_username("Alice"));
        assert!(!valid_username("al ice"));
        assert!(!valid_username(&"a".repeat(33)));
    }

    #[tokio::test]
    async fn totp_step_only_moves_forward() {
        let db = crate::db::test_pool().await;
        let id = create(
            &db,
            NewUser {
                username: "bob",
                display_name: "Bob",
                password_hash: Some("x"),
                role: "user",
                jellyfin_id: None,
            },
        )
        .await
        .unwrap();
        assert!(consume_totp_step(&db, id, 100).await.unwrap());
        assert!(!consume_totp_step(&db, id, 100).await.unwrap());
        assert!(!consume_totp_step(&db, id, 99).await.unwrap());
        assert!(consume_totp_step(&db, id, 101).await.unwrap());
    }
}

/// Create the first admin only if no user exists yet (atomic). Returns `None` if setup was already done.
pub async fn create_first_admin(
    db: &SqlitePool,
    username: &str,
    display_name: &str,
    password_hash: &str,
) -> Result<Option<i64>, sqlx::Error> {
    let now = now();
    let res = sqlx::query!(
        "INSERT INTO users (username, display_name, password_hash, role, created_at, updated_at)
         SELECT ?, ?, ?, 'admin', ?, ? WHERE NOT EXISTS (SELECT 1 FROM users)",
        username,
        display_name,
        password_hash,
        now,
        now
    )
    .execute(db)
    .await?;
    Ok((res.rows_affected() == 1).then(|| res.last_insert_rowid()))
}

pub async fn set_role(db: &SqlitePool, user_id: i64, role: &str) -> Result<(), sqlx::Error> {
    let now = now();
    sqlx::query!(
        "UPDATE users SET role = ?, updated_at = ? WHERE id = ?",
        role,
        now,
        user_id
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn set_disabled(
    db: &SqlitePool,
    user_id: i64,
    disabled: bool,
) -> Result<(), sqlx::Error> {
    let now = now();
    let mut tx = db.begin().await?;
    sqlx::query!(
        "UPDATE users SET disabled = ?, updated_at = ? WHERE id = ?",
        disabled,
        now,
        user_id
    )
    .execute(&mut *tx)
    .await?;
    if disabled {
        sqlx::query!("DELETE FROM sessions WHERE user_id = ?", user_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

pub async fn set_jellyfin_id(
    db: &SqlitePool,
    user_id: i64,
    jellyfin_id: Option<&str>,
) -> Result<(), sqlx::Error> {
    let now = now();
    sqlx::query!(
        "UPDATE users SET jellyfin_id = ?, updated_at = ? WHERE id = ?",
        jellyfin_id,
        now,
        user_id
    )
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct UserSummary {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub totp_enabled: bool,
    pub has_password: bool,
    pub jellyfin_linked: bool,
    pub disabled: bool,
    pub profile_public: bool,
    pub avatar_version: Option<String>,
}

impl UserSummary {
    pub fn initial(&self) -> String {
        self.display_name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
    }
}

pub async fn all(db: &SqlitePool) -> Result<Vec<UserSummary>, sqlx::Error> {
    sqlx::query_as!(
        UserSummary,
        r#"SELECT u.id, u.username, u.display_name, u.role, u.totp_enabled AS "totp_enabled: bool",
                  u.password_hash IS NOT NULL AS "has_password!: bool",
                  u.jellyfin_id IS NOT NULL AS "jellyfin_linked!: bool",
                  u.disabled AS "disabled: bool", u.profile_public AS "profile_public: bool",
                  a.version AS "avatar_version?"
           FROM users u LEFT JOIN user_avatars a ON a.user_id = u.id
           ORDER BY u.username"#
    )
    .fetch_all(db)
    .await
}
