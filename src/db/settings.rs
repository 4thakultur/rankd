// SPDX-License-Identifier: AGPL-3.0-only
//! Admin-editable instance settings, cached in memory.

use sqlx::SqlitePool;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceSettings {
    pub enforce_2fa: bool,
    pub jellyfin_enabled: bool,
    pub jellyfin_auto_create: bool,
    pub jellyfin_admins_only: bool,
    /// Jellyfin user IDs allowed to sign in (empty = everyone).
    pub jellyfin_allowlist: Vec<String>,
    /// Hide username/password Jellyfin login (SSO-only servers).
    pub jellyfin_password_login: bool,
    /// Copy users' Jellyfin profile pictures at sign-in.
    pub jellyfin_avatar_sync: bool,
    /// Jellyfin administrators are Rankd administrators (applied at each Jellyfin sign-in).
    pub jellyfin_admin_sync: bool,
}

impl Default for InstanceSettings {
    fn default() -> Self {
        Self {
            enforce_2fa: false,
            jellyfin_enabled: true,
            jellyfin_auto_create: true,
            jellyfin_admins_only: false,
            jellyfin_allowlist: vec![],
            jellyfin_password_login: true,
            jellyfin_avatar_sync: true,
            jellyfin_admin_sync: true,
        }
    }
}

fn as_bool(v: &str) -> bool {
    v == "1" || v == "true"
}

pub async fn load(db: &SqlitePool) -> Result<InstanceSettings, sqlx::Error> {
    let rows = sqlx::query!(r#"SELECT key AS "key!", value FROM settings"#)
        .fetch_all(db)
        .await?;
    let mut s = InstanceSettings::default();
    for r in rows {
        match r.key.as_str() {
            "enforce_2fa" => s.enforce_2fa = as_bool(&r.value),
            "jellyfin_enabled" => s.jellyfin_enabled = as_bool(&r.value),
            "jellyfin_auto_create" => s.jellyfin_auto_create = as_bool(&r.value),
            "jellyfin_admins_only" => s.jellyfin_admins_only = as_bool(&r.value),
            "jellyfin_password_login" => s.jellyfin_password_login = as_bool(&r.value),
            "jellyfin_avatar_sync" => s.jellyfin_avatar_sync = as_bool(&r.value),
            "jellyfin_admin_sync" => s.jellyfin_admin_sync = as_bool(&r.value),
            "jellyfin_allowlist" => {
                s.jellyfin_allowlist = r
                    .value
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .collect()
            }
            _ => {}
        }
    }
    Ok(s)
}

pub async fn save(db: &SqlitePool, s: &InstanceSettings) -> Result<(), sqlx::Error> {
    let b = |v: bool| if v { "1".to_owned() } else { "0".to_owned() };
    let pairs = [
        ("enforce_2fa", b(s.enforce_2fa)),
        ("jellyfin_enabled", b(s.jellyfin_enabled)),
        ("jellyfin_auto_create", b(s.jellyfin_auto_create)),
        ("jellyfin_admins_only", b(s.jellyfin_admins_only)),
        ("jellyfin_password_login", b(s.jellyfin_password_login)),
        ("jellyfin_avatar_sync", b(s.jellyfin_avatar_sync)),
        ("jellyfin_admin_sync", b(s.jellyfin_admin_sync)),
        ("jellyfin_allowlist", s.jellyfin_allowlist.join(",")),
    ];
    let mut tx = db.begin().await?;
    for (k, v) in pairs {
        sqlx::query!(
            "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            k,
            v
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn round_trip() {
        let db = crate::db::test_pool().await;
        assert_eq!(load(&db).await.unwrap(), InstanceSettings::default());
        let s = InstanceSettings {
            enforce_2fa: true,
            jellyfin_admin_sync: false,
            jellyfin_allowlist: vec!["a".into(), "b".into()],
            ..Default::default()
        };
        save(&db, &s).await.unwrap();
        assert_eq!(load(&db).await.unwrap(), s);
    }
}
