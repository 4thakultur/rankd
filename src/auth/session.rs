// SPDX-License-Identifier: AGPL-3.0-only
//! Server-side sessions stored in the database, with a 30-day sliding expiry.
//!
//! Signed-in sessions are database rows; the cookie holds a random token and only its SHA-256
//! is stored. Anonymous visitors get a cookie too (it carries the CSRF token and the Jellyfin
//! `DeviceId`), but no row: both values are derived from the cookie with a server-side key, so
//! bots and scanners can't grow the database.

use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::header::{COOKIE, SET_COOKIE, USER_AGENT};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::crypto::{random_token, sha256_hex};
use crate::error::AppError;
use crate::state::AppState;
use crate::util::now;

/// Cookie names. With `Secure` cookies the `__Host-` prefix also pins them to this exact host
/// (no `Domain`, `Path=/`), so a sibling subdomain can't plant or overwrite them.
pub fn cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-rankd_session"
    } else {
        "rankd_session"
    }
}

pub fn preauth_cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-rankd_preauth"
    } else {
        "rankd_preauth"
    }
}

pub const AUTH_TTL: i64 = 30 * 24 * 3600;
const ANON_TTL: i64 = 24 * 3600;
/// Don't write `last_seen_at` more often than this.
const TOUCH_EVERY: i64 = 300;
pub const PREAUTH_TTL: i64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    Admin,
    User,
}

#[derive(Debug, Clone)]
pub struct SessionUser {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub role: Role,
    pub totp_enabled: bool,
    pub has_password: bool,
    /// Profile picture version, for the tab bar (`/u/{username}/avatar?v=`).
    pub avatar_version: Option<String>,
}

impl SessionUser {
    pub fn is_admin(&self) -> bool {
        self.role == Role::Admin
    }
}

/// The current request's session, inserted by [`session_layer`].
#[derive(Debug, Clone)]
pub struct Session {
    pub id_hash: String,
    pub user: Option<SessionUser>,
    pub csrf_token: String,
    pub device_id: String,
    pub ip: Option<IpAddr>,
    pub user_agent: Option<String>,
    /// Pre-auth token cookie value (between password and second factor).
    pub preauth_token: Option<String>,
    /// When this session was created (unix seconds), i.e. when the user signed in.
    pub created_at: i64,
}

/// Put this in a response's extensions to replace the session cookie (login, logout).
#[derive(Debug, Clone)]
pub struct SetSessionCookie(pub Option<String>);

/// Put this in a response's extensions to set or clear the pre-auth cookie.
#[derive(Debug, Clone)]
pub struct SetPreauthCookie(pub Option<String>);

pub fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_owned())
}

fn cookie_header(name: &str, value: &str, max_age: i64, secure: bool) -> Option<HeaderValue> {
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
    ))
    .ok()
}

pub async fn session_layer(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    let ip = crate::auth::client_ip::resolve(peer, req.headers(), &state.cfg.trusted_proxies);
    let user_agent = req
        .headers()
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.chars().take(255).collect::<String>());
    let secure = state.cfg.cookie_secure;
    let token = read_cookie(req.headers(), cookie_name(secure));
    let preauth_token = read_cookie(req.headers(), preauth_cookie_name(secure));

    let (mut session, new_cookie) = match token {
        Some(t) => match load(&state, &t).await {
            Ok(Some((s, needs_touch))) => {
                let mut refresh = None;
                if needs_touch {
                    if let Err(e) = touch(&state, &s.id_hash, ip).await {
                        tracing::warn!(error = %e, "failed to touch session");
                    }
                    refresh = Some((t, AUTH_TTL));
                }
                (s, refresh)
            }
            // Unknown, expired or revoked token: keep using it as an anonymous session.
            Ok(None) => (anonymous(&state, &t), None),
            Err(e) => return AppError::from(e).into_response(),
        },
        None => {
            let t = random_token(32);
            (anonymous(&state, &t), Some((t, ANON_TTL)))
        }
    };
    session.ip = ip;
    session.user_agent = user_agent;
    session.preauth_token = preauth_token;

    req.extensions_mut().insert(session);
    let mut res = next.run(req).await;

    let replaced = res.extensions_mut().remove::<SetSessionCookie>();
    let cookie = match replaced {
        Some(SetSessionCookie(Some(tok))) => {
            cookie_header(cookie_name(secure), &tok, AUTH_TTL, secure)
        }
        Some(SetSessionCookie(None)) => cookie_header(cookie_name(secure), "", 0, secure),
        None => {
            new_cookie.and_then(|(tok, ttl)| cookie_header(cookie_name(secure), &tok, ttl, secure))
        }
    };
    if let Some(c) = cookie {
        res.headers_mut().append(SET_COOKIE, c);
    }
    if let Some(SetPreauthCookie(v)) = res.extensions_mut().remove::<SetPreauthCookie>() {
        let c = match v {
            Some(tok) => cookie_header(preauth_cookie_name(secure), &tok, PREAUTH_TTL, secure),
            None => cookie_header(preauth_cookie_name(secure), "", 0, secure),
        };
        if let Some(c) = c {
            res.headers_mut().append(SET_COOKIE, c);
        }
    }
    res
}

async fn load(state: &AppState, token: &str) -> Result<Option<(Session, bool)>, sqlx::Error> {
    let id_hash = sha256_hex(token);
    let now = now();
    let row = sqlx::query!(
        r#"SELECT s.csrf_token, s.device_id, s.last_seen_at, s.created_at, s.user_id,
                  u.username AS "username?", u.display_name AS "display_name?", u.role AS "role?",
                  u.totp_enabled AS "totp_enabled?", u.disabled AS "disabled?",
                  u.password_hash IS NOT NULL AS "has_password?: bool",
                  a.version AS "avatar_version?"
           FROM sessions s LEFT JOIN users u ON u.id = s.user_id
           LEFT JOIN user_avatars a ON a.user_id = s.user_id
           WHERE s.id_hash = ? AND s.expires_at > ?"#,
        id_hash,
        now
    )
    .fetch_optional(&state.db)
    .await?;
    let Some(r) = row else { return Ok(None) };
    let user = match (r.user_id, r.username, r.display_name, r.role) {
        (id, Some(username), Some(display_name), Some(role)) if r.disabled != Some(1) => {
            Some(SessionUser {
                id,
                username,
                display_name,
                role: if role == "admin" {
                    Role::Admin
                } else {
                    Role::User
                },
                totp_enabled: r.totp_enabled == Some(1),
                has_password: r.has_password.unwrap_or(false),
                avatar_version: r.avatar_version,
            })
        }
        // Rows always belong to a user; a disabled or missing one ends the session.
        _ => return Ok(None),
    };
    let needs_touch = now - r.last_seen_at > TOUCH_EVERY;
    Ok(Some((
        Session {
            id_hash,
            user,
            csrf_token: r.csrf_token,
            device_id: r.device_id,
            ip: None,
            user_agent: None,
            preauth_token: None,
            created_at: r.created_at,
        },
        needs_touch,
    )))
}

async fn touch(state: &AppState, id_hash: &str, ip: Option<IpAddr>) -> Result<(), sqlx::Error> {
    let now = now();
    let expires = now + AUTH_TTL;
    let ip = ip.map(|i| i.to_string());
    sqlx::query!(
        "UPDATE sessions SET last_seen_at = ?, expires_at = ?, ip = COALESCE(?, ip) WHERE id_hash = ?",
        now,
        expires,
        ip,
        id_hash
    )
    .execute(&state.db)
    .await?;
    Ok(())
}

/// The anonymous session for a cookie token: nothing is stored, everything is derived.
fn anonymous(state: &AppState, token: &str) -> Session {
    Session {
        id_hash: sha256_hex(token),
        user: None,
        csrf_token: state.crypto.derive("csrf", token),
        device_id: state.crypto.derive("device-id", token),
        ip: None,
        user_agent: None,
        preauth_token: None,
        created_at: now(),
    }
}

/// Create a signed-in session row. Returns the cookie token.
async fn create(
    state: &AppState,
    user_id: i64,
    device_id: &str,
    user_agent: Option<&str>,
    ip: Option<IpAddr>,
) -> Result<String, sqlx::Error> {
    let token = random_token(32);
    let id_hash = sha256_hex(&token);
    let csrf_token = random_token(32);
    let now = now();
    let expires = now + AUTH_TTL;
    let ip_s = ip.map(|i| i.to_string());
    sqlx::query!(
        "INSERT INTO sessions (id_hash, user_id, csrf_token, device_id, user_agent, ip, created_at, last_seen_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id_hash,
        user_id,
        csrf_token,
        device_id,
        user_agent,
        ip_s,
        now,
        now,
        expires
    )
    .execute(&state.db)
    .await?;
    Ok(token)
}

/// True if the request carries a valid signed-in session cookie. For stateless routes
/// (outside the session layer) that must not serve anonymous visitors.
pub async fn is_signed_in(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(token) = read_cookie(headers, cookie_name(state.cfg.cookie_secure)) else {
        return false;
    };
    matches!(load(state, &token).await, Ok(Some(_)))
}

/// The CSRF token for a session cookie value (used by tests and tooling).
pub async fn csrf_for_token(state: &AppState, token: &str) -> Result<String, sqlx::Error> {
    Ok(match load(state, token).await? {
        Some((s, _)) => s.csrf_token,
        None => anonymous(state, token).csrf_token,
    })
}

/// Replace the current (anonymous) session with a fresh authenticated one.
/// The session ID is regenerated; the browser's `DeviceId` is kept.
pub async fn login(
    state: &AppState,
    current: &Session,
    user_id: i64,
) -> Result<SetSessionCookie, sqlx::Error> {
    sqlx::query!("DELETE FROM sessions WHERE id_hash = ?", current.id_hash)
        .execute(&state.db)
        .await?;
    let token = create(
        state,
        user_id,
        &current.device_id,
        current.user_agent.as_deref(),
        current.ip,
    )
    .await?;
    Ok(SetSessionCookie(Some(token)))
}

pub async fn logout(state: &AppState, current: &Session) -> Result<SetSessionCookie, sqlx::Error> {
    sqlx::query!("DELETE FROM sessions WHERE id_hash = ?", current.id_hash)
        .execute(&state.db)
        .await?;
    Ok(SetSessionCookie(None))
}

pub async fn purge_expired(db: &sqlx::SqlitePool) -> Result<u64, sqlx::Error> {
    let now = now();
    let a = sqlx::query!("DELETE FROM sessions WHERE expires_at <= ?", now)
        .execute(db)
        .await?
        .rows_affected();
    let b = sqlx::query!("DELETE FROM preauth_tokens WHERE expires_at <= ?", now)
        .execute(db)
        .await?
        .rows_affected();
    Ok(a + b)
}

impl<S: Send + Sync> FromRequestParts<S> for Session {
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Session>()
            .cloned()
            .ok_or_else(|| AppError::Internal("session layer missing".into()))
    }
}

/// A signed-in user. Rejects anonymous requests with a redirect to the login page.
#[derive(Debug, Clone)]
pub struct AuthUser(pub SessionUser);

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let session = Session::from_request_parts(parts, state).await?;
        let user = session.user.ok_or(AppError::Unauthorized)?;
        // Enforced 2FA: accounts without Rankd TOTP (local or Jellyfin-linked) may only reach
        // the security settings until they enroll.
        if !user.totp_enabled
            && state.settings.read().await.enforce_2fa
            && !parts.uri.path().starts_with("/settings/security")
            && parts.uri.path() != "/logout"
        {
            return Err(AppError::Redirect("/settings/security?enforced=1".into()));
        }
        Ok(AuthUser(user))
    }
}

/// A signed-in administrator.
#[derive(Debug, Clone)]
pub struct AdminUser(pub SessionUser);

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = AppError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(user) = AuthUser::from_request_parts(parts, state).await?;
        if !user.is_admin() {
            return Err(AppError::Forbidden);
        }
        Ok(AdminUser(user))
    }
}
