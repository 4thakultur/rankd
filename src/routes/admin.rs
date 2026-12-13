// SPDX-License-Identifier: AGPL-3.0-only
//! Administration: users, invitations, instance settings, backups, audit log.

use askama::Template;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;

use crate::auth::session::{AdminUser, Session, SessionUser};
use crate::crypto::{random_token, sha256_hex};
use crate::db::audit::{self, AuditRow, Event};
use crate::db::{invitations, settings as settings_repo, users};
use crate::error::{AppError, AppResult};
use crate::jobs::backup;
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::web::{render, Ctx};

pub struct BackupRow {
    pub name: String,
    pub date: String,
    pub size: String,
    pub label: String,
}

#[derive(Template)]
#[template(path = "admin/index.html")]
struct AdminPage {
    ctx: Ctx,
    me: SessionUser,
    users: Vec<users::UserSummary>,
    invitations: Vec<invitations::InvitationRow>,
    invite_url: Option<String>,
    settings: settings_repo::InstanceSettings,
    allowlist: String,
    jellyfin_configured: bool,
    backups: Vec<BackupRow>,
    backup_dir: String,
    audit: Vec<AuditRow>,
    notice: Option<&'static str>,
    error: Option<&'static str>,
    mdblist_used: i64,
    mdblist_limit: u32,
}

fn human_size(b: u64) -> String {
    match b {
        0..1024 => format!("{b} o"),
        1024..1_048_576 => format!("{:.1} Ko", b as f64 / 1024.0),
        _ => format!("{:.1} Mo", b as f64 / 1_048_576.0),
    }
}

pub fn ts_label(ts: &i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(*ts)
        .ok()
        .and_then(|t| {
            t.format(time::macros::format_description!(
                "[year]-[month]-[day] [hour]:[minute] UTC"
            ))
            .ok()
        })
        .unwrap_or_default()
}

async fn page(
    state: &AppState,
    s: &Session,
    me: SessionUser,
    invite_url: Option<String>,
    notice: Option<&'static str>,
    error: Option<&'static str>,
) -> AppResult<Response> {
    let settings = state.settings.read().await.clone();
    let backups = backup::list(&state.cfg.backup_dir)
        .map_err(|e| AppError::Internal(e.to_string()))?
        .into_iter()
        .map(|b| BackupRow {
            date: b
                .taken_at
                .format(time::macros::format_description!(
                    "[year]-[month]-[day] [hour]:[minute] UTC"
                ))
                .unwrap_or_default(),
            size: human_size(b.size),
            label: b.label.unwrap_or_default(),
            name: b.name,
        })
        .collect();
    let day = crate::util::format_date(crate::util::today());
    render(&AdminPage {
        ctx: Ctx::new(s, &state.cfg.source_url, "profile"),
        me,
        users: users::all(&state.db).await?,
        invitations: invitations::recent(&state.db).await?,
        invite_url,
        allowlist: settings.jellyfin_allowlist.join(", "),
        settings,
        jellyfin_configured: state.jellyfin.is_some(),
        backups,
        backup_dir: state.cfg.backup_dir.display().to_string(),
        audit: audit::recent(&state.db, 100).await?,
        notice,
        error,
        mdblist_used: crate::db::media::quota_used(&state.db, "mdblist", &day).await?,
        mdblist_limit: state.cfg.mdblist_daily_limit,
    })
}

pub async fn index(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    s: Session,
) -> AppResult<Response> {
    page(&state, &s, me, None, None, None).await
}

#[derive(Deserialize)]
pub struct SettingsForm {
    enforce_2fa: Option<String>,
    jellyfin_enabled: Option<String>,
    jellyfin_auto_create: Option<String>,
    jellyfin_admins_only: Option<String>,
    jellyfin_password_login: Option<String>,
    jellyfin_avatar_sync: Option<String>,
    jellyfin_admin_sync: Option<String>,
    #[serde(default)]
    jellyfin_allowlist: String,
}

pub async fn save_settings(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    s: Session,
    Form(f): Form<SettingsForm>,
) -> AppResult<Response> {
    let new = settings_repo::InstanceSettings {
        enforce_2fa: f.enforce_2fa.is_some(),
        jellyfin_enabled: f.jellyfin_enabled.is_some(),
        jellyfin_auto_create: f.jellyfin_auto_create.is_some(),
        jellyfin_admins_only: f.jellyfin_admins_only.is_some(),
        jellyfin_password_login: f.jellyfin_password_login.is_some(),
        jellyfin_avatar_sync: f.jellyfin_avatar_sync.is_some(),
        jellyfin_admin_sync: f.jellyfin_admin_sync.is_some(),
        jellyfin_allowlist: f
            .jellyfin_allowlist
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect(),
    };
    settings_repo::save(&state.db, &new).await?;
    *state.settings.write().await = new;
    audit::record(
        &state.db,
        Event::AdminAction,
        None,
        Some(me.id),
        s.ip,
        Some("settings updated"),
    )
    .await;
    page(&state, &s, me, None, Some("admin.notice.saved"), None).await
}

#[derive(Deserialize)]
pub struct InviteForm {
    #[serde(default)]
    role: String,
}

pub async fn create_invitation(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    s: Session,
    Form(f): Form<InviteForm>,
) -> AppResult<Response> {
    let role = if f.role == "admin" { "admin" } else { "user" };
    let token = random_token(24);
    invitations::create(&state.db, &sha256_hex(&token), me.id, role).await?;
    audit::record(
        &state.db,
        Event::AdminAction,
        None,
        Some(me.id),
        s.ip,
        Some(&format!("invitation created ({role})")),
    )
    .await;
    let url = state
        .cfg
        .public_url
        .join(&format!("signup?invite={token}"))
        .map(|u| u.to_string())
        .unwrap_or_default();
    page(&state, &s, me, Some(url), None, None).await
}

pub async fn reset_2fa(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    s: Session,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    users::by_id(&state.db, id)
        .await?
        .ok_or(AppError::NotFound)?;
    users::disable_totp(&state.db, id).await?;
    audit::record(
        &state.db,
        Event::TotpDisabled,
        Some(id),
        Some(me.id),
        s.ip,
        Some("reset by admin"),
    )
    .await;
    page(&state, &s, me, None, Some("admin.notice.2fa_reset"), None).await
}

#[derive(Deserialize)]
pub struct RoleForm {
    role: String,
}

/// Would this change leave the instance without an enabled local admin?
async fn would_orphan(state: &AppState, target: &users::User) -> AppResult<bool> {
    let is_local_admin =
        target.role == "admin" && target.password_hash.is_some() && !target.disabled;
    Ok(is_local_admin && users::count_local_admins(&state.db).await? <= 1)
}

pub async fn set_role(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    s: Session,
    Path(id): Path<i64>,
    Form(f): Form<RoleForm>,
) -> AppResult<Response> {
    let target = users::by_id(&state.db, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let role = if f.role == "admin" { "admin" } else { "user" };
    if role == "user" && would_orphan(&state, &target).await? {
        return page(&state, &s, me, None, None, Some("admin.error.last_admin")).await;
    }
    users::set_role(&state.db, id, role).await?;
    audit::record(
        &state.db,
        Event::AdminAction,
        Some(id),
        Some(me.id),
        s.ip,
        Some(&format!("role set to {role}")),
    )
    .await;
    Ok(Redirect::to("/admin").into_response())
}

pub async fn toggle_disabled(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    s: Session,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let target = users::by_id(&state.db, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let disable = !target.disabled;
    if disable && (id == me.id || would_orphan(&state, &target).await?) {
        return page(&state, &s, me, None, None, Some("admin.error.last_admin")).await;
    }
    users::set_disabled(&state.db, id, disable).await?;
    let what = if disable {
        "account disabled"
    } else {
        "account enabled"
    };
    audit::record(
        &state.db,
        Event::AdminAction,
        Some(id),
        Some(me.id),
        s.ip,
        Some(what),
    )
    .await;
    Ok(Redirect::to("/admin").into_response())
}

pub async fn backup_now(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    s: Session,
) -> AppResult<Response> {
    match backup::backup_now(&state.db, &state.cfg.backup_dir, Some("manual")).await {
        Ok(_) => {
            audit::record(
                &state.db,
                Event::AdminAction,
                None,
                Some(me.id),
                s.ip,
                Some("manual backup"),
            )
            .await;
            page(&state, &s, me, None, Some("admin.notice.backup_done"), None).await
        }
        Err(e) => {
            tracing::error!(error = %e, "manual backup failed");
            page(
                &state,
                &s,
                me,
                None,
                None,
                Some("admin.error.backup_failed"),
            )
            .await
        }
    }
}

pub async fn download_backup(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    s: Session,
    Path(name): Path<String>,
) -> AppResult<Response> {
    if !backup::valid_name(&name) {
        return Err(AppError::NotFound);
    }
    let path = state.cfg.backup_dir.join(&name);
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| AppError::NotFound)?;
    audit::record(
        &state.db,
        Event::AdminAction,
        None,
        Some(me.id),
        s.ip,
        Some(&format!("backup downloaded: {name}")),
    )
    .await;
    let stream = tokio_util::io::ReaderStream::new(file);
    Ok((
        [
            (header::CONTENT_TYPE, "application/zstd".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}
