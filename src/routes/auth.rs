// SPDX-License-Identifier: AGPL-3.0-only
//! First-run setup, local login, second factor, sign-up, logout.

use askama::Template;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;

use crate::auth::password;
use crate::auth::session::{self, Session, SetPreauthCookie, PREAUTH_TTL};
use crate::auth::totp::{self, Check};
use crate::crypto::{random_token, sha256_hex};
use crate::db::audit::{self, Event};
use crate::db::{invitations, users};
use crate::error::{AppError, AppResult};
use crate::i18n::t;
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::util::now;
use crate::web::{render, Ctx};

// --- Templates ------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "auth/setup.html")]
struct SetupPage {
    ctx: Ctx,
    error: Option<&'static str>,
    username: String,
    token: String,
}

#[derive(Template)]
#[template(path = "auth/login.html")]
struct LoginPage {
    ctx: Ctx,
    error: Option<String>,
    username: String,
    allow_signup: bool,
    jellyfin: bool,
    jellyfin_password: bool,
    notice: Option<&'static str>,
}

#[derive(Template)]
#[template(path = "auth/two_factor.html")]
struct TwoFactorPage {
    ctx: Ctx,
    error: Option<&'static str>,
    recovery: bool,
}

#[derive(Template)]
#[template(path = "auth/signup.html")]
struct SignupPage {
    ctx: Ctx,
    error: Option<&'static str>,
    username: String,
    invite: String,
}

fn ctx(state: &AppState, s: &Session) -> Ctx {
    Ctx::new(s, &state.cfg.source_url, "")
}

fn rate_keys(s: &Session, account: &str) -> (String, String) {
    (
        format!("ip:{}", s.ip.map(|i| i.to_string()).unwrap_or_default()),
        format!("acct:{account}"),
    )
}

fn retry_secs(d: std::time::Duration) -> u64 {
    d.as_secs().max(1)
}

// --- Setup ----------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct SetupQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
pub struct SetupForm {
    #[serde(default)]
    token: String,
    username: String,
    display_name: String,
    password: String,
    password_confirm: String,
}

pub async fn setup_form(
    State(state): State<AppState>,
    s: Session,
    Query(q): Query<SetupQuery>,
) -> AppResult<Response> {
    if users::count(&state.db).await? > 0 {
        return Ok(Redirect::to("/login").into_response());
    }
    render(&SetupPage {
        ctx: ctx(&state, &s),
        error: None,
        username: String::new(),
        token: q.token.unwrap_or_default().chars().take(64).collect(),
    })
}

pub async fn setup_submit(
    State(state): State<AppState>,
    s: Session,
    Form(f): Form<SetupForm>,
) -> AppResult<Response> {
    if users::count(&state.db).await? > 0 {
        return Ok(Redirect::to("/login").into_response());
    }
    // Whoever reaches a fresh instance first must not become its admin: require the
    // one-time code printed in the server logs.
    let ip_key = format!("setup:{}", s.ip.map(|i| i.to_string()).unwrap_or_default());
    if let Err(wait) = state.limiter.check(&[&ip_key]) {
        return Err(AppError::RateLimited(retry_secs(wait)));
    }
    let token_ok = state
        .setup_token()
        .is_some_and(|t| crate::crypto::ct_eq(f.token.trim(), &t));
    let username = users::normalize_username(&f.username);
    let error = if token_ok {
        validate_new_account(&username, &f.password, &f.password_confirm)
    } else {
        state.limiter.record_failure(&[&ip_key]);
        Some("setup.error.token")
    };
    if error.is_some() {
        return render(&SetupPage {
            ctx: ctx(&state, &s),
            error,
            username,
            token: if token_ok { f.token } else { String::new() },
        });
    }
    let hash = password::hash_async(&f.password).await?;
    let display = display_name_or(&f.display_name, &username);
    let Some(id) = users::create_first_admin(&state.db, &username, &display, &hash).await? else {
        // Someone else completed setup concurrently.
        return Ok(Redirect::to("/login").into_response());
    };
    if let Ok(mut t) = state.setup_token.lock() {
        *t = None;
    }
    audit::record(
        &state.db,
        Event::AccountCreated,
        Some(id),
        Some(id),
        s.ip,
        Some("initial admin"),
    )
    .await;
    let cookie = session::login(&state, &s, id).await?;
    audit::record(&state.db, Event::LoginSuccess, Some(id), None, s.ip, None).await;
    Ok((
        cookie_ext(cookie),
        Redirect::to("/settings/security?setup=1"),
    )
        .into_response())
}

fn validate_new_account(username: &str, password: &str, confirm: &str) -> Option<&'static str> {
    if !users::valid_username(username) {
        Some("auth.error.username_invalid")
    } else if password.chars().count() < password::MIN_PASSWORD_LEN {
        Some("auth.error.password_short")
    } else if password != confirm {
        Some("auth.error.password_mismatch")
    } else {
        None
    }
}

fn display_name_or(display: &str, username: &str) -> String {
    let d: String = display.trim().chars().take(64).collect();
    if d.is_empty() {
        username.to_owned()
    } else {
        d
    }
}

/// Wrap a session cookie change so it can be returned as a response part.
pub fn cookie_ext(c: session::SetSessionCookie) -> axum::Extension<session::SetSessionCookie> {
    axum::Extension(c)
}

// --- Login ----------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct LoginQuery {
    notice: Option<String>,
}

pub async fn login_page(
    state: &AppState,
    s: &Session,
    error: Option<String>,
    username: String,
    notice: Option<&'static str>,
) -> AppResult<Response> {
    let settings = state.settings.read().await.clone();
    let jellyfin = state.jellyfin.is_some() && settings.jellyfin_enabled;
    render(&LoginPage {
        ctx: ctx(state, s),
        error,
        username,
        allow_signup: state.cfg.allow_signup,
        jellyfin,
        jellyfin_password: jellyfin && settings.jellyfin_password_login,
        notice,
    })
}

pub async fn login_form(
    State(state): State<AppState>,
    s: Session,
    Query(q): Query<LoginQuery>,
) -> AppResult<Response> {
    if s.user.is_some() {
        return Ok(Redirect::to("/").into_response());
    }
    if users::count(&state.db).await? == 0 {
        return Ok(Redirect::to("/setup").into_response());
    }
    let notice = match q.notice.as_deref() {
        Some("signed_out") => Some("auth.notice.signed_out"),
        Some("expired") => Some("auth.notice.preauth_expired"),
        _ => None,
    };
    login_page(&state, &s, None, String::new(), notice).await
}

#[derive(Deserialize)]
pub struct LoginForm {
    username: String,
    password: String,
}

pub async fn login_submit(
    State(state): State<AppState>,
    s: Session,
    Form(f): Form<LoginForm>,
) -> AppResult<Response> {
    let username = users::normalize_username(&f.username);
    let (ip_key, acct_key) = rate_keys(&s, &username);
    if let Err(wait) = state.limiter.check(&[&ip_key, &acct_key]) {
        return Err(AppError::RateLimited(retry_secs(wait)));
    }

    let user = users::by_username(&state.db, &username).await?;
    let ok = match &user {
        Some(u) if !u.disabled => match &u.password_hash {
            Some(h) => password::verify_async(&f.password, h).await,
            None => {
                password::dummy_verify_async(&f.password).await;
                false
            }
        },
        _ => {
            password::dummy_verify_async(&f.password).await;
            false
        }
    };
    let Some(user) = user.filter(|_| ok) else {
        state.limiter.record_failure(&[&ip_key, &acct_key]);
        audit::record(
            &state.db,
            Event::LoginFailure,
            None,
            None,
            s.ip,
            Some(&format!("username={username}")),
        )
        .await;
        // Generic message: never reveal whether the account exists.
        return login_page(
            &state,
            &s,
            Some(t("auth.error.invalid").to_owned()),
            username,
            None,
        )
        .await;
    };

    if user.totp_enabled {
        // Password OK, second factor pending: short-lived pre-auth token, no session yet.
        let token = random_token(32);
        users::create_preauth(&state.db, &sha256_hex(&token), user.id, PREAUTH_TTL).await?;
        return Ok((
            axum::Extension(SetPreauthCookie(Some(token))),
            Redirect::to("/login/2fa"),
        )
            .into_response());
    }

    state.limiter.record_success(&[&acct_key]);
    let cookie = session::login(&state, &s, user.id).await?;
    audit::record(
        &state.db,
        Event::LoginSuccess,
        Some(user.id),
        None,
        s.ip,
        Some("password"),
    )
    .await;
    Ok((cookie_ext(cookie), Redirect::to("/")).into_response())
}

// --- Second factor --------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct TwoFactorQuery {
    recovery: Option<String>,
}

async fn preauth_user(state: &AppState, s: &Session) -> AppResult<Option<users::User>> {
    let Some(tok) = &s.preauth_token else {
        return Ok(None);
    };
    let Some(uid) = users::preauth_user(&state.db, &sha256_hex(tok)).await? else {
        return Ok(None);
    };
    Ok(users::by_id(&state.db, uid).await?.filter(|u| !u.disabled))
}

pub async fn two_factor_form(
    State(state): State<AppState>,
    s: Session,
    Query(q): Query<TwoFactorQuery>,
) -> AppResult<Response> {
    if preauth_user(&state, &s).await?.is_none() {
        return Ok(Redirect::to("/login?notice=expired").into_response());
    }
    render(&TwoFactorPage {
        ctx: ctx(&state, &s),
        error: None,
        recovery: q.recovery.is_some(),
    })
}

#[derive(Deserialize)]
pub struct TwoFactorForm {
    code: String,
    #[serde(default)]
    recovery: Option<String>,
}

pub async fn two_factor_submit(
    State(state): State<AppState>,
    s: Session,
    Form(f): Form<TwoFactorForm>,
) -> AppResult<Response> {
    let Some(user) = preauth_user(&state, &s).await? else {
        return Ok(Redirect::to("/login?notice=expired").into_response());
    };
    let use_recovery = f.recovery.is_some();
    let (ip_key, _) = rate_keys(&s, "");
    let acct_key = format!("2fa:{}", user.id);
    if let Err(wait) = state.limiter.check(&[&ip_key, &acct_key]) {
        return Err(AppError::RateLimited(retry_secs(wait)));
    }

    let verified = if use_recovery {
        verify_recovery_code(&state, user.id, &f.code).await?
    } else {
        verify_totp(&state, &user, &f.code).await?
    };
    if !verified {
        state.limiter.record_failure(&[&ip_key, &acct_key]);
        audit::record(
            &state.db,
            Event::TotpFailure,
            Some(user.id),
            None,
            s.ip,
            None,
        )
        .await;
        return render(&TwoFactorPage {
            ctx: ctx(&state, &s),
            error: Some("auth.error.code_invalid"),
            recovery: use_recovery,
        });
    }
    state.limiter.record_success(&[&acct_key]);
    if use_recovery {
        audit::record(
            &state.db,
            Event::RecoveryCodeUsed,
            Some(user.id),
            None,
            s.ip,
            None,
        )
        .await;
    }
    if let Some(tok) = &s.preauth_token {
        users::delete_preauth(&state.db, &sha256_hex(tok)).await?;
    }
    let cookie = session::login(&state, &s, user.id).await?;
    audit::record(
        &state.db,
        Event::LoginSuccess,
        Some(user.id),
        None,
        s.ip,
        Some("password+totp"),
    )
    .await;
    Ok((
        cookie_ext(cookie),
        axum::Extension(SetPreauthCookie(None)),
        Redirect::to("/"),
    )
        .into_response())
}

/// Check a TOTP code against the user's secret, consuming its step (replay protection).
pub async fn verify_totp(state: &AppState, user: &users::User, code: &str) -> AppResult<bool> {
    let Some(enc) = &user.totp_secret_enc else {
        return Ok(false);
    };
    let secret = String::from_utf8(state.crypto.decrypt(enc)?)
        .map_err(|_| AppError::Internal("bad totp secret".into()))?;
    let last = user.totp_last_step.and_then(|s| u64::try_from(s).ok());
    match totp::check(&secret, code, now() as u64, last)? {
        Check::Valid(step) => {
            let step =
                i64::try_from(step).map_err(|_| AppError::Internal("step overflow".into()))?;
            Ok(users::consume_totp_step(&state.db, user.id, step).await?)
        }
        Check::Invalid | Check::Replayed => Ok(false),
    }
}

async fn verify_recovery_code(state: &AppState, user_id: i64, input: &str) -> AppResult<bool> {
    let code = totp::normalize_recovery_code(input);
    // Recovery codes are fixed-format: don't spend 10 Argon2 checks on anything else.
    if code.len() != 11 {
        return Ok(false);
    }
    let codes = users::unused_recovery_codes(&state.db, user_id).await?;
    let hashes = codes.iter().map(|rc| rc.code_hash.clone()).collect();
    match password::find_match_async(&code, hashes).await {
        Some(i) => Ok(users::use_recovery_code(&state.db, codes[i].id).await?),
        None => Ok(false),
    }
}

// --- Logout ---------------------------------------------------------------------------

pub async fn logout(State(state): State<AppState>, s: Session) -> AppResult<Response> {
    let uid = s.user.as_ref().map(|u| u.id);
    let cookie = session::logout(&state, &s).await?;
    if uid.is_some() {
        audit::record(&state.db, Event::Logout, uid, None, s.ip, None).await;
    }
    Ok((cookie_ext(cookie), Redirect::to("/login?notice=signed_out")).into_response())
}

// --- Sign-up (open or by invitation) --------------------------------------------------

#[derive(Deserialize, Default)]
pub struct SignupQuery {
    invite: Option<String>,
}

async fn signup_allowed(state: &AppState, invite: &str) -> AppResult<bool> {
    if state.cfg.allow_signup {
        return Ok(true);
    }
    if invite.is_empty() {
        return Ok(false);
    }
    Ok(invitations::find_valid(&state.db, &sha256_hex(invite))
        .await?
        .is_some())
}

pub async fn signup_form(
    State(state): State<AppState>,
    s: Session,
    Query(q): Query<SignupQuery>,
) -> AppResult<Response> {
    let invite = q.invite.unwrap_or_default();
    if !signup_allowed(&state, &invite).await? {
        return Err(AppError::NotFound);
    }
    render(&SignupPage {
        ctx: ctx(&state, &s),
        error: None,
        username: String::new(),
        invite,
    })
}

#[derive(Deserialize)]
pub struct SignupForm {
    username: String,
    display_name: String,
    password: String,
    password_confirm: String,
    #[serde(default)]
    invite: String,
}

pub async fn signup_submit(
    State(state): State<AppState>,
    s: Session,
    Form(f): Form<SignupForm>,
) -> AppResult<Response> {
    let ip_key = format!("signup:{}", s.ip.map(|i| i.to_string()).unwrap_or_default());
    if let Err(wait) = state.limiter.check(&[&ip_key]) {
        return Err(AppError::RateLimited(retry_secs(wait)));
    }
    if !signup_allowed(&state, &f.invite).await? {
        state.limiter.record_failure(&[&ip_key]);
        return Err(AppError::NotFound);
    }
    let username = users::normalize_username(&f.username);
    let mut error = validate_new_account(&username, &f.password, &f.password_confirm);
    if error.is_none() && users::by_username(&state.db, &username).await?.is_some() {
        error = Some("auth.error.username_taken");
    }
    if error.is_some() {
        // Count attempts so sign-up can't be used to enumerate usernames at speed.
        state.limiter.record_failure(&[&ip_key]);
        return render(&SignupPage {
            ctx: ctx(&state, &s),
            error,
            username,
            invite: f.invite,
        });
    }
    let hash = password::hash_async(&f.password).await?;
    let display = display_name_or(&f.display_name, &username);
    // Claim the invitation *before* creating the account, so two concurrent sign-ups can't
    // both use a single-use link.
    let invite = if f.invite.is_empty() {
        None
    } else {
        match invitations::find_valid(&state.db, &sha256_hex(&f.invite)).await? {
            Some(inv) if invitations::claim(&state.db, inv.id).await? => Some(inv),
            _ if state.cfg.allow_signup => None,
            _ => return Err(AppError::NotFound),
        }
    };
    let role = invite
        .as_ref()
        .map_or("user", |i| i.role.as_str())
        .to_owned();
    let created = users::create(
        &state.db,
        users::NewUser {
            username: &username,
            display_name: &display,
            password_hash: Some(&hash),
            role: &role,
            jellyfin_id: None,
        },
    )
    .await;
    let id = match created {
        Ok(id) => id,
        Err(e) => {
            // E.g. the username was taken concurrently: give the invitation back.
            if let Some(inv) = &invite {
                invitations::release(&state.db, inv.id).await?;
            }
            return Err(e.into());
        }
    };
    if let Some(inv) = &invite {
        invitations::set_used_by(&state.db, inv.id, id).await?;
    }
    audit::record(
        &state.db,
        Event::AccountCreated,
        Some(id),
        None,
        s.ip,
        Some("signup"),
    )
    .await;
    let cookie = session::login(&state, &s, id).await?;
    Ok((cookie_ext(cookie), Redirect::to("/")).into_response())
}
