// SPDX-License-Identifier: AGPL-3.0-only
//! Jellyfin sign-in: username/password, and Quick Connect (works with Jellyfin 2FA plugins and SSO).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use askama::Template;
use axum::extract::State;
use axum::http::{HeaderName, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;

use crate::auth::session::{self, Session, SetPreauthCookie, PREAUTH_TTL};
use crate::crypto::{random_token, sha256_hex};
use crate::db::audit::{self, Event};
use crate::db::settings::InstanceSettings;
use crate::db::users;
use crate::error::{AppError, AppResult};
use crate::providers::jellyfin::{
    AvatarSync, Jellyfin, JellyfinError, JellyfinIdentity, QuickConnectState,
};
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::web::{render, Ctx};

const QC_TIMEOUT: Duration = Duration::from_secs(300);

/// Quick Connect secrets stay server-side, keyed by session.
#[derive(Default)]
pub struct QuickConnectStore {
    pending: Mutex<HashMap<String, (String, Instant)>>,
}

impl QuickConnectStore {
    fn put(&self, session: &str, secret: String) {
        if let Ok(mut m) = self.pending.lock() {
            m.retain(|_, (_, t)| t.elapsed() < QC_TIMEOUT);
            m.insert(session.to_owned(), (secret, Instant::now()));
        }
    }

    fn get(&self, session: &str) -> Option<String> {
        let m = self.pending.lock().ok()?;
        m.get(session)
            .filter(|(_, t)| t.elapsed() < QC_TIMEOUT)
            .map(|(s, _)| s.clone())
    }

    fn remove(&self, session: &str) {
        if let Ok(mut m) = self.pending.lock() {
            m.remove(session);
        }
    }
}

#[derive(Template)]
#[template(path = "auth/quick_connect.html")]
struct QuickConnectPage {
    ctx: Ctx,
    code: Option<String>,
    /// Why we're here (e.g. the server requires a second factor).
    reason: Option<&'static str>,
    error: Option<&'static str>,
    linking: bool,
}

#[derive(Template)]
#[template(path = "partials/quick_connect_status.html")]
struct QuickConnectStatus {
    error: Option<&'static str>,
}

fn client(state: &AppState) -> AppResult<&Jellyfin> {
    state.jellyfin.as_deref().ok_or(AppError::NotFound)
}

async fn ensure_enabled(state: &AppState) -> AppResult<()> {
    if state.jellyfin.is_none() || !state.settings.read().await.jellyfin_enabled {
        return Err(AppError::NotFound);
    }
    Ok(())
}

fn error_key(e: &JellyfinError) -> &'static str {
    match e {
        JellyfinError::Unreachable => "jellyfin.error.unreachable",
        JellyfinError::InvalidCredentials => "auth.error.invalid",
        JellyfinError::TwoFactorRequired => "jellyfin.reason.two_factor",
        JellyfinError::QuickConnectDisabled => "jellyfin.error.qc_disabled",
        JellyfinError::Expired => "jellyfin.error.qc_expired",
        JellyfinError::Unexpected(_) => "jellyfin.error.unexpected",
    }
}

#[derive(Deserialize)]
pub struct PasswordForm {
    username: String,
    password: String,
}

pub async fn password_login(
    State(state): State<AppState>,
    s: Session,
    Form(f): Form<PasswordForm>,
) -> AppResult<Response> {
    ensure_enabled(&state).await?;
    if !state.settings.read().await.jellyfin_password_login {
        return Err(AppError::NotFound);
    }
    let ip_key = format!("ip:{}", s.ip.map(|i| i.to_string()).unwrap_or_default());
    let acct_key = format!("jf:{}", f.username.trim().to_lowercase());
    if let Err(wait) = state.limiter.check(&[&ip_key, &acct_key]) {
        return Err(AppError::RateLimited(wait.as_secs().max(1)));
    }
    match client(&state)?
        .authenticate_by_name(&s.device_id, f.username.trim(), &f.password)
        .await
    {
        Ok(identity) => {
            state.limiter.record_success(&[&acct_key]);
            complete(&state, &s, identity).await
        }
        Err(JellyfinError::TwoFactorRequired) => {
            // Never implement the plugin's challenge: hand over to Quick Connect, where Jellyfin
            // handles the second factor itself.
            start_quick_connect(&state, &s, Some("jellyfin.reason.two_factor")).await
        }
        Err(e) => {
            if matches!(e, JellyfinError::InvalidCredentials) {
                state.limiter.record_failure(&[&ip_key, &acct_key]);
                audit::record(
                    &state.db,
                    Event::LoginFailure,
                    None,
                    None,
                    s.ip,
                    Some("jellyfin password"),
                )
                .await;
            } else {
                tracing::warn!(error = %e, "Jellyfin login failed");
            }
            let msg = crate::i18n::t(error_key(&e)).to_owned();
            crate::routes::auth::login_page(&state, &s, Some(msg), String::new(), None).await
        }
    }
}

pub async fn quick_connect_start(State(state): State<AppState>, s: Session) -> AppResult<Response> {
    ensure_enabled(&state).await?;
    let ip_key = format!("qc:{}", s.ip.map(|i| i.to_string()).unwrap_or_default());
    if let Err(wait) = state.limiter.check(&[&ip_key]) {
        return Err(AppError::RateLimited(wait.as_secs().max(1)));
    }
    // Each initiation counts toward the limit; success clears it.
    state.limiter.record_failure(&[&ip_key]);
    start_quick_connect(&state, &s, None).await
}

async fn start_quick_connect(
    state: &AppState,
    s: &Session,
    reason: Option<&'static str>,
) -> AppResult<Response> {
    let linking = s.user.is_some();
    let ctx = Ctx::new(
        s,
        &state.cfg.source_url,
        if linking { "profile" } else { "" },
    );
    match client(state)?.quick_connect_initiate(&s.device_id).await {
        Ok(qc) => {
            state.quick_connect.put(&s.id_hash, qc.secret);
            render(&QuickConnectPage {
                ctx,
                code: Some(qc.code),
                reason,
                error: None,
                linking,
            })
        }
        Err(e) => {
            tracing::warn!(error = %e, "Quick Connect initiation failed");
            render(&QuickConnectPage {
                ctx,
                code: None,
                reason,
                error: Some(error_key(&e)),
                linking,
            })
        }
    }
}

/// Polled by htmx every few seconds. Status 286 tells htmx to stop polling.
pub async fn quick_connect_poll(State(state): State<AppState>, s: Session) -> AppResult<Response> {
    ensure_enabled(&state).await?;
    let stop = |error: &'static str| -> AppResult<Response> {
        let body = QuickConnectStatus { error: Some(error) }.render()?;
        Ok((
            StatusCode::from_u16(286).unwrap_or(StatusCode::OK),
            axum::response::Html(body),
        )
            .into_response())
    };
    let Some(secret) = state.quick_connect.get(&s.id_hash) else {
        return stop("jellyfin.error.qc_expired");
    };
    let jf = client(&state)?;
    match jf.quick_connect_status(&s.device_id, &secret).await {
        Ok(QuickConnectState::Pending) => render(&QuickConnectStatus { error: None }),
        Ok(QuickConnectState::Approved) => {
            state.quick_connect.remove(&s.id_hash);
            let identity = match jf.quick_connect_authenticate(&s.device_id, &secret).await {
                Ok(i) => i,
                Err(e) => return stop(error_key(&e)),
            };
            let res = complete(&state, &s, identity).await?;
            // Turn the redirect into a full-page htmx navigation, keeping cookies set by `complete`.
            let to = res
                .headers()
                .get(axum::http::header::LOCATION)
                .cloned()
                .unwrap_or_else(|| axum::http::HeaderValue::from_static("/"));
            let (mut parts, _) = res.into_parts();
            parts.status = StatusCode::OK;
            parts.headers.remove(axum::http::header::LOCATION);
            parts
                .headers
                .insert(HeaderName::from_static("hx-redirect"), to);
            Ok(Response::from_parts(parts, axum::body::Body::empty()))
        }
        Err(e) => {
            state.quick_connect.remove(&s.id_hash);
            stop(error_key(&e))
        }
    }
}

/// Sign in (or link) the Rankd account bound to this Jellyfin identity.
async fn complete(
    state: &AppState,
    s: &Session,
    identity: JellyfinIdentity,
) -> AppResult<Response> {
    let settings = state.settings.read().await.clone();

    // Linking from the settings page.
    if let Some(me) = &s.user {
        if let Some(other) = users::by_jellyfin_id(&state.db, &identity.id).await? {
            if other.id != me.id {
                return Ok(Redirect::to("/settings?jellyfin=taken").into_response());
            }
        }
        users::set_jellyfin_id(&state.db, me.id, Some(&identity.id)).await?;
        sync_avatar(state, &settings, me.id, &identity.avatar).await;
        if let Some(u) = users::by_id(&state.db, me.id).await? {
            sync_role(state, &settings, s, &u, &identity).await?;
        }
        audit::record(
            &state.db,
            Event::JellyfinLinked,
            Some(me.id),
            Some(me.id),
            s.ip,
            None,
        )
        .await;
        return Ok(Redirect::to("/settings?saved=1").into_response());
    }

    if settings.jellyfin_admins_only && !identity.is_admin {
        return deny(state, s, "jellyfin.error.not_allowed").await;
    }
    if !settings.jellyfin_allowlist.is_empty()
        && !settings.jellyfin_allowlist.contains(&identity.id)
    {
        return deny(state, s, "jellyfin.error.not_allowed").await;
    }

    let user = match users::by_jellyfin_id(&state.db, &identity.id).await? {
        Some(u) if u.disabled => return deny(state, s, "auth.error.invalid").await,
        Some(u) => u,
        None if settings.jellyfin_auto_create => {
            let username = free_username(state, &identity.name).await?;
            let id = users::create(
                &state.db,
                users::NewUser {
                    username: &username,
                    display_name: identity.name.trim(),
                    password_hash: None,
                    role: if settings.jellyfin_admin_sync && identity.is_admin {
                        "admin"
                    } else {
                        "user"
                    },
                    jellyfin_id: Some(&identity.id),
                },
            )
            .await?;
            audit::record(
                &state.db,
                Event::AccountCreated,
                Some(id),
                None,
                s.ip,
                Some("jellyfin"),
            )
            .await;
            users::by_id(&state.db, id)
                .await?
                .ok_or(AppError::Internal("user vanished".into()))?
        }
        None => return deny(state, s, "jellyfin.error.no_account").await,
    };

    sync_avatar(state, &settings, user.id, &identity.avatar).await;
    sync_role(state, &settings, s, &user, &identity).await?;

    // Rankd's own TOTP on top of Jellyfin (defense in depth).
    if user.totp_enabled {
        let token = random_token(32);
        users::create_preauth(&state.db, &sha256_hex(&token), user.id, PREAUTH_TTL).await?;
        return Ok((
            axum::Extension(SetPreauthCookie(Some(token))),
            Redirect::to("/login/2fa"),
        )
            .into_response());
    }
    let cookie = session::login(state, s, user.id).await?;
    audit::record(
        &state.db,
        Event::JellyfinLogin,
        Some(user.id),
        None,
        s.ip,
        None,
    )
    .await;
    Ok((axum::Extension(cookie), Redirect::to("/")).into_response())
}

/// The role a Jellyfin sign-in implies, if it differs from the current one.
///
/// Jellyfin admins are promoted. Former Jellyfin admins are demoted only if the account has
/// no local password: a local account's role is managed in Rankd, so this can never demote
/// the local admin that must always exist.
pub fn synced_role(
    sync: bool,
    current_role: &str,
    has_password: bool,
    jellyfin_admin: bool,
) -> Option<&'static str> {
    if !sync {
        return None;
    }
    match (current_role == "admin", jellyfin_admin) {
        (false, true) => Some("admin"),
        (true, false) if !has_password => Some("user"),
        _ => None,
    }
}

async fn sync_role(
    state: &AppState,
    settings: &InstanceSettings,
    s: &Session,
    user: &users::User,
    identity: &JellyfinIdentity,
) -> AppResult<()> {
    let Some(role) = synced_role(
        settings.jellyfin_admin_sync,
        &user.role,
        user.password_hash.is_some(),
        identity.is_admin,
    ) else {
        return Ok(());
    };
    users::set_role(&state.db, user.id, role).await?;
    audit::record(
        &state.db,
        Event::AdminAction,
        Some(user.id),
        None,
        s.ip,
        Some(&format!("role set to {role} (Jellyfin admin status)")),
    )
    .await;
    Ok(())
}

/// Copy the Jellyfin profile picture (if the admin allows it). Never fails the sign-in.
async fn sync_avatar(
    state: &AppState,
    settings: &InstanceSettings,
    user_id: i64,
    avatar: &AvatarSync,
) {
    if !settings.jellyfin_avatar_sync {
        return;
    }
    let res = match avatar {
        AvatarSync::Image { content_type, data } => {
            crate::db::avatars::set(&state.db, user_id, content_type, data)
                .await
                .map(|_| ())
        }
        // Removed on Jellyfin: remove it here too.
        AvatarSync::None => crate::db::avatars::delete(&state.db, user_id).await,
        AvatarSync::Unavailable => Ok(()),
    };
    if let Err(e) = res {
        tracing::warn!(error = %e, "cannot store profile picture");
    }
}

async fn deny(state: &AppState, s: &Session, key: &'static str) -> AppResult<Response> {
    audit::record(
        &state.db,
        Event::LoginFailure,
        None,
        None,
        s.ip,
        Some("jellyfin denied"),
    )
    .await;
    crate::routes::auth::login_page(
        state,
        s,
        Some(crate::i18n::t(key).to_owned()),
        String::new(),
        None,
    )
    .await
}

/// Derive a valid, unused Rankd username from a Jellyfin name.
async fn free_username(state: &AppState, name: &str) -> AppResult<String> {
    let mut base: String = name
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(24)
        .collect();
    while base.len() < 3 {
        base.push('_');
    }
    if users::by_username(&state.db, &base).await?.is_none() {
        return Ok(base);
    }
    for n in 2..1000 {
        let candidate = format!("{base}{n}");
        if users::by_username(&state.db, &candidate).await?.is_none() {
            return Ok(candidate);
        }
    }
    Ok(format!("{base}{}", random_token(4).to_lowercase()))
}

pub async fn unlink(
    State(state): State<AppState>,
    crate::auth::session::AuthUser(user): crate::auth::session::AuthUser,
    s: Session,
) -> AppResult<Response> {
    // Without a local password the account would become unreachable.
    if !user.has_password {
        return Ok(Redirect::to("/settings?jellyfin=need_password").into_response());
    }
    users::set_jellyfin_id(&state.db, user.id, None).await?;
    // The picture came from Jellyfin: it goes with the link.
    crate::db::avatars::delete(&state.db, user.id).await?;
    audit::record(
        &state.db,
        Event::JellyfinUnlinked,
        Some(user.id),
        Some(user.id),
        s.ip,
        None,
    )
    .await;
    Ok(Redirect::to("/settings?saved=1").into_response())
}

#[cfg(test)]
mod tests {
    use super::synced_role;

    #[test]
    fn role_sync_rules() {
        // Off: never touches roles.
        assert_eq!(synced_role(false, "user", false, true), None);
        // Jellyfin admins are promoted, local password or not.
        assert_eq!(synced_role(true, "user", false, true), Some("admin"));
        assert_eq!(synced_role(true, "user", true, true), Some("admin"));
        // Former Jellyfin admins lose it, unless the account is local.
        assert_eq!(synced_role(true, "admin", false, false), Some("user"));
        assert_eq!(synced_role(true, "admin", true, false), None);
        // Already in sync.
        assert_eq!(synced_role(true, "admin", false, true), None);
        assert_eq!(synced_role(true, "user", false, false), None);
    }
}
