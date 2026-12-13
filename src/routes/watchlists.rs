// SPDX-License-Identifier: AGPL-3.0-only
//! The Watchlists tab: the user's own watchlists (none until they create one).

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;

use crate::auth::session::{AuthUser, Session};
use crate::db::media::{self as media_repo, PosterItem};
use crate::db::watchlists::{self as repo, Watchlist, WatchlistCard, MAX_NAME};
use crate::domain::MediaType;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::web::{is_fragment_request, render, Ctx};

/// Trimmed, length-capped watchlist name, or None if empty.
pub fn clean_name(s: &str) -> Option<String> {
    let s: String = s.trim().chars().take(MAX_NAME).collect();
    (!s.is_empty()).then_some(s)
}

#[derive(Template)]
#[template(path = "watchlists/index.html")]
struct IndexPage {
    ctx: Ctx,
    cards: Vec<WatchlistCard>,
}

pub async fn index(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
) -> AppResult<Response> {
    render(&IndexPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "watchlists"),
        cards: repo::cards(&state.db, user.id).await?,
    })
}

#[derive(Deserialize)]
pub struct NameForm {
    name: String,
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Form(f): Form<NameForm>,
) -> AppResult<Response> {
    let name = clean_name(&f.name).ok_or_else(|| AppError::BadRequest("name required".into()))?;
    let id = repo::create(&state.db, user.id, &name).await?;
    Ok(Redirect::to(&format!("/watchlists/{id}")).into_response())
}

/// "New watchlist" (`list` is None) or "Edit watchlist" form: a bottom sheet for htmx,
/// a full page without JS.
#[derive(Template)]
#[template(path = "watchlists/form.html")]
struct FormPage {
    ctx: Ctx,
    list: Option<Watchlist>,
    sheet: bool,
}

#[derive(Template)]
#[template(path = "watchlists/form.html", block = "content")]
struct FormSheet {
    ctx: Ctx,
    list: Option<Watchlist>,
    sheet: bool,
}

fn render_form(ctx: Ctx, list: Option<Watchlist>, headers: &HeaderMap) -> AppResult<Response> {
    if is_fragment_request(headers) {
        render(&FormSheet {
            ctx,
            list,
            sheet: true,
        })
    } else {
        render(&FormPage {
            ctx,
            list,
            sheet: false,
        })
    }
}

pub async fn new_form(
    State(state): State<AppState>,
    AuthUser(_user): AuthUser,
    s: Session,
    headers: HeaderMap,
) -> AppResult<Response> {
    let ctx = Ctx::new(&s, &state.cfg.source_url, "watchlists");
    render_form(ctx, None, &headers)
}

pub async fn edit_form(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let list = repo::get(&state.db, user.id, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let ctx = Ctx::new(&s, &state.cfg.source_url, "watchlists");
    render_form(ctx, Some(list), &headers)
}

#[derive(Template)]
#[template(path = "watchlists/show.html")]
struct ShowPage {
    ctx: Ctx,
    list: Watchlist,
    covers: Vec<String>,
    items: Vec<PosterItem>,
    kind: String,
}

#[derive(Deserialize, Default)]
pub struct KindQuery {
    #[serde(default)]
    kind: String,
}

pub async fn show(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Path(id): Path<i64>,
    Query(q): Query<KindQuery>,
) -> AppResult<Response> {
    let list = repo::get(&state.db, user.id, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let kind = q.kind.parse::<MediaType>().ok();
    render(&ShowPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "watchlists"),
        items: repo::items(&state.db, list.id, kind).await?,
        covers: repo::covers(&state.db, list.id).await?,
        list,
        kind: kind.map(|k| k.as_str().to_owned()).unwrap_or_default(),
    })
}

pub async fn rename(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
    Form(f): Form<NameForm>,
) -> AppResult<Response> {
    let name = clean_name(&f.name).ok_or_else(|| AppError::BadRequest("name required".into()))?;
    if !repo::rename(&state.db, user.id, id, &name).await? {
        return Err(AppError::NotFound);
    }
    Ok(Redirect::to(&format!("/watchlists/{id}")).into_response())
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    if !repo::delete(&state.db, user.id, id).await? {
        return Err(AppError::NotFound);
    }
    Ok(Redirect::to("/watchlists").into_response())
}

/// Remove a title from a watchlist. htmx removes the poster in place.
pub async fn remove_item(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    headers: HeaderMap,
    Path((id, kind, tmdb_id)): Path<(i64, String, i64)>,
) -> AppResult<Response> {
    let kind: MediaType = kind.parse().map_err(|_| AppError::NotFound)?;
    let media = media_repo::by_tmdb(&state.db, kind, tmdb_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !repo::set_item(&state.db, user.id, id, media.id, false).await? {
        return Err(AppError::NotFound);
    }
    if is_fragment_request(&headers) {
        return Ok(Html("").into_response());
    }
    Ok(Redirect::to(&format!("/watchlists/{id}")).into_response())
}
