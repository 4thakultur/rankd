// SPDX-License-Identifier: AGPL-3.0-only
//! Account settings: profile & privacy, password, TOTP 2FA, recovery codes, sessions, export.

use askama::Template;
use axum::extract::{Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use serde::{Deserialize, Serialize};

use crate::auth::password;
use crate::auth::session::{AuthUser, Session, SessionUser};
use crate::auth::totp::{self, Check};
use crate::db::audit::{self, Event};
use crate::db::{diary, lists, media as media_repo, users, watchlists};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::util::now;
use crate::web::{render, Ctx};

// --- Profile & privacy ----------------------------------------------------------------

#[derive(Template)]
#[template(path = "settings/index.html")]
struct SettingsPage {
    ctx: Ctx,
    display_name: String,
    profile_public: bool,
    jellyfin_linked: bool,
    jellyfin_available: bool,
    saved: bool,
}

#[derive(Deserialize, Default)]
pub struct SavedQuery {
    saved: Option<String>,
}

pub async fn index(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Query(q): Query<SavedQuery>,
) -> AppResult<Response> {
    let u = users::by_id(&state.db, user.id)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let jellyfin_available =
        state.jellyfin.is_some() && state.settings.read().await.jellyfin_enabled;
    render(&SettingsPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "profile"),
        display_name: u.display_name,
        profile_public: u.profile_public,
        jellyfin_linked: u.jellyfin_id.is_some(),
        jellyfin_available,
        saved: q.saved.is_some(),
    })
}

#[derive(Deserialize)]
pub struct ProfileForm {
    display_name: String,
    profile_public: Option<String>,
}

pub async fn save_profile(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Form(f): Form<ProfileForm>,
) -> AppResult<Response> {
    let name: String = f.display_name.trim().chars().take(64).collect();
    let name = if name.is_empty() {
        user.username.clone()
    } else {
        name
    };
    users::set_profile(&state.db, user.id, &name, f.profile_public.is_some()).await?;
    Ok(Redirect::to("/settings?saved=1").into_response())
}

// --- Security -------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "settings/security.html")]
struct SecurityPage {
    ctx: Ctx,
    user: SessionUser,
    sessions: Vec<SessionRow>,
    enforced: bool,
    setup: bool,
    notice: Option<&'static str>,
    error: Option<&'static str>,
    remaining_codes: usize,
    /// Enrollment in progress: QR code (SVG) and the secret to type manually.
    enroll: Option<Enroll>,
    /// Freshly generated recovery codes, shown once.
    codes: Vec<String>,
}

struct Enroll {
    qr_svg: String,
    secret: String,
}

struct SessionRow {
    id_hash: String,
    device: String,
    ip: String,
    last_seen: String,
    current: bool,
}

#[derive(Deserialize, Default)]
pub struct SecurityQuery {
    enforced: Option<String>,
    setup: Option<String>,
    notice: Option<String>,
}

fn describe_agent(ua: Option<&str>) -> String {
    let ua = ua.unwrap_or_default();
    let os = if ua.contains("iPhone") {
        "iPhone"
    } else if ua.contains("iPad") {
        "iPad"
    } else if ua.contains("Android") {
        "Android"
    } else if ua.contains("Mac OS") {
        "Mac"
    } else if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("Linux") {
        "Linux"
    } else {
        "?"
    };
    let browser = if ua.contains("Firefox") {
        "Firefox"
    } else if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("Chrome") || ua.contains("CriOS") {
        "Chrome"
    } else if ua.contains("Safari") {
        "Safari"
    } else {
        ""
    };
    format!("{browser} · {os}")
        .trim_start_matches(" · ")
        .to_owned()
}

/// What the security page should show besides the account state.
#[derive(Default)]
struct View {
    enforced: bool,
    setup: bool,
    notice: Option<&'static str>,
    error: Option<&'static str>,
    enroll: Option<Enroll>,
    codes: Vec<String>,
}

fn notice(key: &'static str) -> View {
    View {
        notice: Some(key),
        ..Default::default()
    }
}

fn error(key: &'static str) -> View {
    View {
        error: Some(key),
        ..Default::default()
    }
}

async fn security_page(
    state: &AppState,
    s: &Session,
    user: SessionUser,
    v: View,
) -> AppResult<Response> {
    // Reload to reflect changes made by this request.
    let fresh = users::by_id(&state.db, user.id)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let user = SessionUser {
        totp_enabled: fresh.totp_enabled,
        has_password: fresh.password_hash.is_some(),
        ..user
    };
    let sessions = users::sessions_of(&state.db, user.id)
        .await?
        .into_iter()
        .map(|r| SessionRow {
            current: r.id_hash == s.id_hash,
            device: describe_agent(r.user_agent.as_deref()),
            ip: r.ip.unwrap_or_default(),
            last_seen: crate::util::ago(r.last_seen_at),
            id_hash: r.id_hash,
        })
        .collect();
    let remaining_codes = users::unused_recovery_codes(&state.db, user.id)
        .await?
        .len();
    render(&SecurityPage {
        ctx: Ctx::new(s, &state.cfg.source_url, "profile"),
        user,
        sessions,
        enforced: v.enforced,
        setup: v.setup,
        notice: v.notice,
        error: v.error,
        remaining_codes,
        enroll: v.enroll,
        codes: v.codes,
    })
}

pub async fn security(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Query(q): Query<SecurityQuery>,
) -> AppResult<Response> {
    let notice = match q.notice.as_deref() {
        Some("password") => Some("settings.notice.password_changed"),
        Some("revoked") => Some("settings.notice.session_revoked"),
        Some("totp_disabled") => Some("settings.notice.totp_disabled"),
        _ => None,
    };
    let v = View {
        enforced: q.enforced.is_some(),
        setup: q.setup.is_some(),
        notice,
        ..Default::default()
    };
    security_page(&state, &s, user, v).await
}

/// Without a current password to confirm, setting one needs a sign-in this recent (seconds).
const FRESH_LOGIN: i64 = 10 * 60;

#[derive(Deserialize)]
pub struct PasswordForm {
    #[serde(default)]
    current: String,
    /// TOTP code, required to set a first password on a Jellyfin account with Rankd 2FA.
    #[serde(default)]
    code: String,
    new: String,
    confirm: String,
}

pub async fn change_password(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Form(f): Form<PasswordForm>,
) -> AppResult<Response> {
    let u = users::by_id(&state.db, user.id)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let key = format!("pw:{}", user.id);
    if let Err(wait) = state.limiter.check(&[&key]) {
        return Err(AppError::RateLimited(wait.as_secs().max(1)));
    }
    // Accounts with a password must confirm it. Jellyfin-only accounts may set a first one, but
    // only after re-authenticating (TOTP code, or a fresh sign-in), so a stolen session cookie
    // can't be turned into a permanent password.
    let (current_ok, failure) = match u.password_hash.as_deref() {
        Some(h) => (
            password::verify_async(&f.current, h).await,
            "settings.error.current_password",
        ),
        None if u.totp_enabled => (
            crate::routes::auth::verify_totp(&state, &u, &f.code).await?,
            "auth.error.code_invalid",
        ),
        None => (
            now() - s.created_at <= FRESH_LOGIN,
            "settings.error.reauth_required",
        ),
    };
    let error = if !current_ok {
        state.limiter.record_failure(&[&key]);
        Some(failure)
    } else if f.new.chars().count() < password::MIN_PASSWORD_LEN {
        Some("auth.error.password_short")
    } else if f.new != f.confirm {
        Some("auth.error.password_mismatch")
    } else {
        None
    };
    if error.is_some() {
        return security_page(
            &state,
            &s,
            user,
            View {
                error,
                ..Default::default()
            },
        )
        .await;
    }
    users::set_password(&state.db, user.id, &password::hash_async(&f.new).await?).await?;
    users::revoke_other_sessions(&state.db, user.id, &s.id_hash).await?;
    audit::record(
        &state.db,
        Event::PasswordChanged,
        Some(user.id),
        Some(user.id),
        s.ip,
        None,
    )
    .await;
    Ok(Redirect::to("/settings/security?notice=password").into_response())
}

fn qr_svg(data: &str) -> AppResult<String> {
    use qrcode::render::svg;
    let code =
        qrcode::QrCode::new(data.as_bytes()).map_err(|e| AppError::Internal(e.to_string()))?;
    let svg = code
        .render::<svg::Color<'_>>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build();
    // Drop the XML prolog so it can be inlined in HTML.
    Ok(match svg.find("<svg") {
        Some(i) => svg[i..].to_owned(),
        None => svg,
    })
}

pub async fn totp_start(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
) -> AppResult<Response> {
    if user.totp_enabled {
        return Ok(Redirect::to("/settings/security").into_response());
    }
    let secret = totp::new_secret();
    users::set_pending_totp(
        &state.db,
        user.id,
        &state.crypto.encrypt(secret.as_bytes())?,
    )
    .await?;
    let url = totp::provisioning_url(&secret, &user.username)?;
    let enroll = Enroll {
        qr_svg: qr_svg(&url)?,
        secret,
    };
    security_page(
        &state,
        &s,
        user,
        View {
            enroll: Some(enroll),
            ..Default::default()
        },
    )
    .await
}

#[derive(Deserialize)]
pub struct CodeForm {
    code: String,
    #[serde(default)]
    password: String,
}

async fn issue_recovery_codes(state: &AppState, user_id: i64) -> AppResult<Vec<String>> {
    let codes = totp::new_recovery_codes();
    let hashes = password::hash_many_async(codes.clone()).await?;
    users::replace_recovery_codes(&state.db, user_id, &hashes).await?;
    Ok(codes)
}

pub async fn totp_confirm(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Form(f): Form<CodeForm>,
) -> AppResult<Response> {
    let u = users::by_id(&state.db, user.id)
        .await?
        .ok_or(AppError::Unauthorized)?;
    if u.totp_enabled {
        return Ok(Redirect::to("/settings/security").into_response());
    }
    let Some(enc) = &u.totp_secret_enc else {
        return Ok(Redirect::to("/settings/security").into_response());
    };
    let key = format!("2fa:{}", user.id);
    if let Err(wait) = state.limiter.check(&[&key]) {
        return Err(AppError::RateLimited(wait.as_secs().max(1)));
    }
    let secret = String::from_utf8(state.crypto.decrypt(enc)?)
        .map_err(|_| AppError::Internal("bad secret".into()))?;
    match totp::check(&secret, &f.code, now() as u64, None)? {
        Check::Valid(step) => {
            let step = i64::try_from(step).map_err(|_| AppError::Internal("step".into()))?;
            users::enable_totp(&state.db, user.id, step).await?;
            let codes = issue_recovery_codes(&state, user.id).await?;
            audit::record(
                &state.db,
                Event::TotpEnabled,
                Some(user.id),
                Some(user.id),
                s.ip,
                None,
            )
            .await;
            security_page(
                &state,
                &s,
                user,
                View {
                    codes,
                    ..notice("settings.notice.totp_enabled")
                },
            )
            .await
        }
        _ => {
            state.limiter.record_failure(&[&key]);
            let url = totp::provisioning_url(&secret, &user.username)?;
            let enroll = Enroll {
                qr_svg: qr_svg(&url)?,
                secret,
            };
            security_page(
                &state,
                &s,
                user,
                View {
                    enroll: Some(enroll),
                    ..error("auth.error.code_invalid")
                },
            )
            .await
        }
    }
}

/// Re-authentication for sensitive 2FA changes: a current TOTP code, or the password.
async fn reauth(state: &AppState, user_id: i64, f: &CodeForm) -> AppResult<bool> {
    let key = format!("2fa:{user_id}");
    if let Err(wait) = state.limiter.check(&[&key]) {
        return Err(AppError::RateLimited(wait.as_secs().max(1)));
    }
    let u = users::by_id(&state.db, user_id)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let ok = if !f.code.trim().is_empty() {
        crate::routes::auth::verify_totp(state, &u, &f.code).await?
    } else {
        match u.password_hash.as_deref() {
            Some(h) => password::verify_async(&f.password, h).await,
            None => false,
        }
    };
    if !ok {
        state.limiter.record_failure(&[&key]);
    }
    Ok(ok)
}

pub async fn totp_disable(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Form(f): Form<CodeForm>,
) -> AppResult<Response> {
    if !reauth(&state, user.id, &f).await? {
        return security_page(&state, &s, user, error("auth.error.code_invalid")).await;
    }
    users::disable_totp(&state.db, user.id).await?;
    audit::record(
        &state.db,
        Event::TotpDisabled,
        Some(user.id),
        Some(user.id),
        s.ip,
        None,
    )
    .await;
    Ok(Redirect::to("/settings/security?notice=totp_disabled").into_response())
}

pub async fn recovery_regenerate(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Form(f): Form<CodeForm>,
) -> AppResult<Response> {
    if !user.totp_enabled {
        return Ok(Redirect::to("/settings/security").into_response());
    }
    if !reauth(&state, user.id, &f).await? {
        return security_page(&state, &s, user, error("auth.error.code_invalid")).await;
    }
    let codes = issue_recovery_codes(&state, user.id).await?;
    audit::record(
        &state.db,
        Event::RecoveryCodesRegenerated,
        Some(user.id),
        Some(user.id),
        s.ip,
        None,
    )
    .await;
    security_page(
        &state,
        &s,
        user,
        View {
            codes,
            ..notice("settings.notice.codes_regenerated")
        },
    )
    .await
}

#[derive(Deserialize)]
pub struct RevokeForm {
    id: String,
}

pub async fn revoke_session(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Form(f): Form<RevokeForm>,
) -> AppResult<Response> {
    if users::revoke_session(&state.db, user.id, &f.id).await? {
        audit::record(
            &state.db,
            Event::SessionRevoked,
            Some(user.id),
            Some(user.id),
            s.ip,
            None,
        )
        .await;
    }
    if f.id == s.id_hash {
        return Ok(Redirect::to("/login").into_response());
    }
    Ok(Redirect::to("/settings/security?notice=revoked").into_response())
}

pub async fn revoke_others(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
) -> AppResult<Response> {
    let n = users::revoke_other_sessions(&state.db, user.id, &s.id_hash).await?;
    audit::record(
        &state.db,
        Event::SessionRevoked,
        Some(user.id),
        Some(user.id),
        s.ip,
        Some(&format!("{n} sessions")),
    )
    .await;
    Ok(Redirect::to("/settings/security?notice=revoked").into_response())
}

// --- Export (Rankd format, not a Letterboxd export) -----------------------------------

#[derive(Serialize)]
struct Export {
    format: &'static str,
    version: u32,
    exported_at: i64,
    user: ExportUser,
    diary: Vec<ExportEntry>,
    ratings: Vec<ExportRating>,
    watchlists: Vec<ExportWatchlist>,
    likes: Vec<ExportTitle>,
    lists: Vec<ExportList>,
}

#[derive(Serialize)]
struct ExportUser {
    username: String,
    display_name: String,
}

#[derive(Serialize)]
struct ExportTitle {
    media_type: String,
    tmdb_id: i64,
    title: String,
    year: Option<i64>,
}

#[derive(Serialize)]
struct ExportEntry {
    #[serde(flatten)]
    title: ExportTitle,
    watched_on: String,
    /// Half stars, 1..=10.
    rating: Option<i64>,
    liked: bool,
    rewatch: bool,
    tags: Vec<String>,
    review: Option<String>,
    spoiler: bool,
}

#[derive(Serialize)]
struct ExportRating {
    #[serde(flatten)]
    title: ExportTitle,
    rating: i64,
}

#[derive(Serialize)]
struct ExportWatchlist {
    name: String,
    items: Vec<ExportTitle>,
}

#[derive(Serialize)]
struct ExportList {
    name: String,
    description: Option<String>,
    ranked: bool,
    items: Vec<ExportListItem>,
}

#[derive(Serialize)]
struct ExportListItem {
    #[serde(flatten)]
    title: ExportTitle,
    position: i64,
    note: Option<String>,
}

async fn build_export(state: &AppState, user: &SessionUser) -> AppResult<Export> {
    let diary_rows = diary::for_user(&state.db, user.id, None, i64::MAX, 0).await?;
    let ratings = sqlx::query!(
        r#"SELECT m.media_type, m.tmdb_id, m.title, m.year, um.rating AS "rating!"
           FROM user_media um JOIN media m ON m.id = um.media_id
           WHERE um.user_id = ? AND um.rating IS NOT NULL ORDER BY m.media_type, m.title"#,
        user.id
    )
    .fetch_all(&state.db)
    .await?;
    let t = |media_type: String, tmdb_id: i64, title: String, year: Option<i64>| ExportTitle {
        media_type,
        tmdb_id,
        title,
        year,
    };
    let mut out_lists = vec![];
    for l in lists::owned_by(&state.db, user.id).await? {
        let items = lists::items(&state.db, l.id)
            .await?
            .into_iter()
            .map(|i| ExportListItem {
                title: t(i.media_type, i.tmdb_id, i.title, i.year),
                position: i.position,
                note: i.note,
            })
            .collect();
        out_lists.push(ExportList {
            name: l.name,
            description: l.description,
            ranked: l.ranked,
            items,
        });
    }
    let posters = |v: Vec<media_repo::PosterItem>| -> Vec<ExportTitle> {
        v.into_iter()
            .map(|p| t(p.media_type, p.tmdb_id, p.title, p.year))
            .collect()
    };
    let mut out_watchlists = vec![];
    for w in watchlists::for_user(&state.db, user.id).await? {
        out_watchlists.push(ExportWatchlist {
            name: w.name,
            items: posters(watchlists::items(&state.db, w.id, None).await?),
        });
    }
    Ok(Export {
        format: "rankd",
        version: 1,
        exported_at: now(),
        user: ExportUser {
            username: user.username.clone(),
            display_name: user.display_name.clone(),
        },
        diary: diary_rows
            .into_iter()
            .map(|d| ExportEntry {
                tags: d.tag_list().into_iter().map(str::to_owned).collect(),
                title: t(d.media_type, d.tmdb_id, d.title, d.year),
                watched_on: d.watched_on,
                rating: d.rating,
                liked: d.liked,
                rewatch: d.rewatch,
                review: d.review,
                spoiler: d.spoiler,
            })
            .collect(),
        ratings: ratings
            .into_iter()
            .map(|r| ExportRating {
                title: t(r.media_type, r.tmdb_id, r.title, r.year),
                rating: r.rating,
            })
            .collect(),
        watchlists: out_watchlists,
        likes: posters(media_repo::liked(&state.db, user.id, None).await?),
        lists: out_lists,
    })
}

fn download(body: Vec<u8>, content_type: &'static str, filename: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
        ],
        body,
    )
        .into_response()
}

pub async fn export_json(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Response> {
    let export = build_export(&state, &user).await?;
    let body = serde_json::to_vec_pretty(&export).map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(download(
        body,
        "application/json",
        format!("rankd-{}.json", user.username),
    ))
}

fn csv_field(s: &str) -> String {
    // Neutralize spreadsheet formula injection (OWASP list) and quote everything.
    let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{s}")
    } else {
        s.to_owned()
    };
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Diary as CSV (one row per watch).
pub async fn export_csv(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Response> {
    let rows = diary::for_user(&state.db, user.id, None, i64::MAX, 0).await?;
    let mut out = String::from("media_type,tmdb_id,title,year,watched_on,rating_half_stars,liked,rewatch,tags,review,spoiler\n");
    for d in rows {
        let line = [
            csv_field(&d.media_type),
            d.tmdb_id.to_string(),
            csv_field(&d.title),
            d.year.map(|y| y.to_string()).unwrap_or_default(),
            csv_field(&d.watched_on),
            d.rating.map(|r| r.to_string()).unwrap_or_default(),
            u8::from(d.liked).to_string(),
            u8::from(d.rewatch).to_string(),
            csv_field(d.tags.as_deref().unwrap_or_default()),
            csv_field(d.review.as_deref().unwrap_or_default()),
            u8::from(d.spoiler).to_string(),
        ]
        .join(",");
        out.push_str(&line);
        out.push('\n');
    }
    Ok(download(
        out.into_bytes(),
        "text/csv; charset=utf-8",
        format!("rankd-{}-diary.csv", user.username),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_escaping() {
        assert_eq!(csv_field("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_field("=cmd"), "\"'=cmd\"");
        assert_eq!(csv_field("\t=cmd"), "\"'\t=cmd\"");
    }

    #[test]
    fn agents() {
        let ua = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
        assert_eq!(describe_agent(Some(ua)), "Safari · iPhone");
    }
}
