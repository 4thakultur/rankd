// SPDX-License-Identifier: AGPL-3.0-only
//! Media requests through Seerr, for users signed in with (or linked to) Jellyfin.
//!
//! The title page lazy-loads the request card, so Seerr never slows the page down.

use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};

use crate::auth::session::{AuthUser, Session};
use crate::db::users;
use crate::domain::MediaType;
use crate::error::{AppError, AppResult};
use crate::providers::{RequestError, RequestOutcome, RequestProvider, RequestStatus};
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::web::{is_htmx, render};

#[derive(Template)]
#[template(path = "partials/request.html")]
struct RequestCard {
    kind: &'static str,
    tmdb_id: i64,
    csrf: String,
    /// i18n key of the status line.
    status_key: &'static str,
    /// CSS modifier of the status icon: `ok`, `wait`, `off`.
    tone: &'static str,
    /// i18n key of the request button, when the title can be requested.
    action_key: Option<&'static str>,
    /// Result of the request the user just made: (i18n key, is an error).
    notice: Option<(&'static str, bool)>,
}

/// The request provider and the user's Jellyfin ID, if this user can make requests.
pub async fn requester(
    state: &AppState,
    user_id: i64,
) -> AppResult<Option<(Arc<dyn RequestProvider>, String)>> {
    let Some(provider) = state.requests.clone() else {
        return Ok(None);
    };
    Ok(users::by_id(&state.db, user_id)
        .await?
        .and_then(|u| u.jellyfin_id)
        .map(|jid| (provider, jid)))
}

fn view(
    status: Result<RequestStatus, &RequestError>,
) -> (&'static str, &'static str, Option<&'static str>) {
    match status {
        Ok(RequestStatus::NotRequested) => ("request.status.none", "off", Some("request.ask")),
        Ok(RequestStatus::Pending) => ("request.status.pending", "wait", None),
        Ok(RequestStatus::Processing) => ("request.status.processing", "wait", None),
        Ok(RequestStatus::PartiallyAvailable) => {
            ("request.status.partial", "ok", Some("request.ask_missing"))
        }
        Ok(RequestStatus::Available) => ("request.status.available", "ok", None),
        Ok(RequestStatus::Blocklisted) | Err(RequestError::Blocklisted) => {
            ("request.status.blocklisted", "off", None)
        }
        Err(RequestError::UnknownUser) => ("request.error.no_account", "off", None),
        Err(RequestError::Unreachable) => ("request.error.unreachable", "off", None),
        Err(e) => {
            tracing::warn!(error = %e, "Seerr status failed");
            ("request.error.generic", "off", None)
        }
    }
}

fn card(
    s: &Session,
    kind: MediaType,
    tmdb_id: i64,
    status: Result<RequestStatus, &RequestError>,
    notice: Option<(&'static str, bool)>,
) -> RequestCard {
    let (status_key, tone, action_key) = view(status);
    RequestCard {
        kind: kind.as_str(),
        tmdb_id,
        csrf: s.csrf_token.clone(),
        status_key,
        tone,
        action_key,
        notice,
    }
}

fn parse_kind(kind: &str) -> AppResult<MediaType> {
    kind.parse().map_err(|_| AppError::NotFound)
}

pub async fn status(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Path((kind, tmdb_id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let Some((provider, jid)) = requester(&state, user.id).await? else {
        return Err(AppError::NotFound);
    };
    let status = provider.status(&jid, kind, tmdb_id).await;
    render(&card(&s, kind, tmdb_id, status.as_ref().copied(), None))
}

pub async fn request(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, tmdb_id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let Some((provider, jid)) = requester(&state, user.id).await? else {
        return Err(AppError::NotFound);
    };
    let outcome = provider.request(&jid, kind, tmdb_id).await;
    let notice = match &outcome {
        Ok(RequestOutcome::Submitted { approved: true }) => ("request.sent_approved", false),
        Ok(RequestOutcome::Submitted { approved: false }) => ("request.sent", false),
        Ok(RequestOutcome::AlreadyRequested) => ("request.already", false),
        Ok(RequestOutcome::NothingLeft) => ("request.nothing_left", false),
        Err(RequestError::NoPermission) => ("request.error.permission", true),
        Err(RequestError::QuotaExceeded) => ("request.error.quota", true),
        Err(RequestError::Blocklisted) => ("request.status.blocklisted", true),
        Err(RequestError::UnknownUser) => ("request.error.no_account", true),
        Err(RequestError::Unreachable) => ("request.error.unreachable", true),
        Err(e) => {
            tracing::warn!(error = %e, "Seerr request failed");
            ("request.error.generic", true)
        }
    };
    if let Ok(o) = &outcome {
        tracing::info!(
            user = user.id,
            kind = kind.as_str(),
            tmdb_id,
            ?o,
            "title requested on Seerr"
        );
    }
    if !is_htmx(&headers) {
        return Ok(Redirect::to(&format!("/title/{}/{tmdb_id}", kind.as_str())).into_response());
    }
    // Show where the title stands now; fall back to what the request implies.
    let status = match provider.status(&jid, kind, tmdb_id).await {
        Ok(st) => Ok(st),
        Err(_) => match outcome {
            Ok(RequestOutcome::Submitted { approved: true }) => Ok(RequestStatus::Processing),
            Ok(_) => Ok(RequestStatus::Pending),
            Err(e) => Err(e),
        },
    };
    render(&card(
        &s,
        kind,
        tmdb_id,
        status.as_ref().copied(),
        Some(notice),
    ))
}
