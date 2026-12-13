// SPDX-License-Identifier: AGPL-3.0-only
//! Security audit log.

use std::net::IpAddr;

use sqlx::SqlitePool;

use crate::util::now;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    LoginSuccess,
    LoginFailure,
    TotpFailure,
    TotpEnabled,
    TotpDisabled,
    RecoveryCodeUsed,
    RecoveryCodesRegenerated,
    Logout,
    SessionRevoked,
    PasswordChanged,
    AccountCreated,
    JellyfinLogin,
    JellyfinLinked,
    JellyfinUnlinked,
    AdminAction,
}

impl Event {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LoginSuccess => "login_success",
            Self::LoginFailure => "login_failure",
            Self::TotpFailure => "totp_failure",
            Self::TotpEnabled => "totp_enabled",
            Self::TotpDisabled => "totp_disabled",
            Self::RecoveryCodeUsed => "recovery_code_used",
            Self::RecoveryCodesRegenerated => "recovery_codes_regenerated",
            Self::Logout => "logout",
            Self::SessionRevoked => "session_revoked",
            Self::PasswordChanged => "password_changed",
            Self::AccountCreated => "account_created",
            Self::JellyfinLogin => "jellyfin_login",
            Self::JellyfinLinked => "jellyfin_linked",
            Self::JellyfinUnlinked => "jellyfin_unlinked",
            Self::AdminAction => "admin_action",
        }
    }
}

/// Record an event. Failures are logged, never propagated: auditing must not break a login.
pub async fn record(
    db: &SqlitePool,
    event: Event,
    user_id: Option<i64>,
    actor_id: Option<i64>,
    ip: Option<IpAddr>,
    detail: Option<&str>,
) {
    let at = now();
    let ev = event.as_str();
    let ip = ip.map(|i| i.to_string());
    if let Err(e) = sqlx::query!(
        "INSERT INTO audit_log (at, event, user_id, actor_id, ip, detail) VALUES (?, ?, ?, ?, ?, ?)",
        at,
        ev,
        user_id,
        actor_id,
        ip,
        detail
    )
    .execute(db)
    .await
    {
        tracing::error!(error = %e, event = ev, "failed to write audit log");
    }
    tracing::info!(event = ev, user_id, actor_id, "audit");
}

#[derive(Debug, Clone)]
pub struct AuditRow {
    pub at: i64,
    pub event: String,
    pub username: Option<String>,
    pub actor: Option<String>,
    pub ip: Option<String>,
    pub detail: Option<String>,
}

pub async fn recent(db: &SqlitePool, limit: i64) -> Result<Vec<AuditRow>, sqlx::Error> {
    sqlx::query_as!(
        AuditRow,
        r#"SELECT a.at, a.event, u.username AS "username?", ac.username AS "actor?", a.ip, a.detail
           FROM audit_log a
           LEFT JOIN users u ON u.id = a.user_id
           LEFT JOIN users ac ON ac.id = a.actor_id
           ORDER BY a.at DESC, a.id DESC LIMIT ?"#,
        limit
    )
    .fetch_all(db)
    .await
}
