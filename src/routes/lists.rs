// SPDX-License-Identifier: AGPL-3.0-only
//! Collections: curated lists (ranked or not, with notes), visible to the instance's
//! members and optionally edited together. Distinct from the private watchlists.

use askama::Template;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;

use crate::auth::session::{AuthUser, Session, SessionUser};
use crate::db::lists::{self as repo, Access, Card, List};
use crate::db::users;
use crate::domain::MediaType;
use crate::error::{AppError, AppResult};
use crate::routes::media::{load_title, media_id_for, parse_kind, sheet_title, SheetTitle};
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::web::{is_fragment_request, render, Ctx};

const MAX_NAME: usize = 100;
const MAX_DESC: usize = 2000;
const MAX_NOTE: usize = 1000;

fn clean(s: &str, max: usize) -> Option<String> {
    let s: String = s.trim().chars().take(max).collect();
    (!s.is_empty()).then_some(s)
}

#[derive(Template)]
#[template(path = "lists/index.html")]
struct IndexPage {
    ctx: Ctx,
    me: i64,
    cards: Vec<Card>,
}

/// The user's collections, plus the collaborative ones they can edit.
pub async fn index(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
) -> AppResult<Response> {
    let lists = repo::for_user(&state.db, user.id).await?;
    render(&IndexPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "profile"),
        me: user.id,
        cards: repo::with_covers(&state.db, lists).await?,
    })
}

/// "New collection" (`list` is None) or "Edit collection" form: a bottom sheet for
/// htmx, a full page without JS.
#[derive(Template)]
#[template(path = "lists/form.html")]
struct FormPage {
    ctx: Ctx,
    list: Option<List>,
    sheet: bool,
}

#[derive(Template)]
#[template(path = "lists/form.html", block = "content")]
struct FormSheet {
    ctx: Ctx,
    list: Option<List>,
    sheet: bool,
}

fn render_form(ctx: Ctx, list: Option<List>, headers: &HeaderMap) -> AppResult<Response> {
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
    render_form(
        Ctx::new(&s, &state.cfg.source_url, "profile"),
        None,
        &headers,
    )
}

pub async fn edit_form(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let (list, access) = load(&state, &user, id).await?;
    if !access.owner {
        return Err(AppError::Forbidden);
    }
    render_form(
        Ctx::new(&s, &state.cfg.source_url, "profile"),
        Some(list),
        &headers,
    )
}

#[derive(Deserialize)]
pub struct ListForm {
    name: String,
    #[serde(default)]
    description: String,
    ranked: Option<String>,
    collaborative: Option<String>,
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Form(f): Form<ListForm>,
) -> AppResult<Response> {
    let name =
        clean(&f.name, MAX_NAME).ok_or_else(|| AppError::BadRequest("name required".into()))?;
    let desc = clean(&f.description, MAX_DESC);
    let id = repo::create(
        &state.db,
        user.id,
        &name,
        desc.as_deref(),
        f.ranked.is_some(),
        f.collaborative.is_some(),
    )
    .await?;
    Ok(Redirect::to(&format!("/lists/{id}")).into_response())
}

async fn load(state: &AppState, user: &SessionUser, id: i64) -> AppResult<(List, Access)> {
    let list = repo::get(&state.db, id).await?.ok_or(AppError::NotFound)?;
    let access = repo::access(&state.db, &list, user.id).await?;
    if !access.view {
        return Err(AppError::NotFound);
    }
    Ok((list, access))
}

async fn load_editable(state: &AppState, user: &SessionUser, id: i64) -> AppResult<(List, Access)> {
    let (list, access) = load(state, user, id).await?;
    if !access.edit {
        return Err(AppError::Forbidden);
    }
    Ok((list, access))
}

#[derive(Template)]
#[template(path = "lists/show.html")]
struct ShowPage {
    ctx: Ctx,
    list: List,
    access: Access,
    covers: Vec<String>,
    items: Vec<repo::Item>,
    editors: Vec<repo::Editor>,
    history: Vec<repo::HistoryRow>,
}

pub async fn show(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let (list, access) = load(&state, &user, id).await?;
    render(&ShowPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "profile"),
        items: repo::items(&state.db, id).await?,
        covers: repo::covers(&state.db, id).await?,
        editors: repo::editors(&state.db, id).await?,
        history: if list.collaborative {
            repo::recent_history(&state.db, id).await?
        } else {
            vec![]
        },
        list,
        access,
    })
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
    Form(f): Form<ListForm>,
) -> AppResult<Response> {
    let (_, access) = load(&state, &user, id).await?;
    if !access.owner {
        return Err(AppError::Forbidden);
    }
    let name =
        clean(&f.name, MAX_NAME).ok_or_else(|| AppError::BadRequest("name required".into()))?;
    let desc = clean(&f.description, MAX_DESC);
    repo::update(
        &state.db,
        id,
        &name,
        desc.as_deref(),
        f.ranked.is_some(),
        f.collaborative.is_some(),
    )
    .await?;
    Ok(Redirect::to(&format!("/lists/{id}")).into_response())
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let (_, access) = load(&state, &user, id).await?;
    if !access.owner {
        return Err(AppError::Forbidden);
    }
    repo::delete(&state.db, id).await?;
    Ok(Redirect::to("/lists").into_response())
}

#[derive(Deserialize)]
pub struct AddItemForm {
    kind: String,
    tmdb_id: i64,
    #[serde(default)]
    back: String,
}

pub async fn add_item(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
    Form(f): Form<AddItemForm>,
) -> AppResult<Response> {
    load_editable(&state, &user, id).await?;
    let kind: MediaType = f.kind.parse().map_err(|_| AppError::NotFound)?;
    let media_id = match crate::db::media::by_tmdb(&state.db, kind, f.tmdb_id).await? {
        Some(m) => m.id,
        None => load_title(&state, kind, f.tmdb_id).await?.0,
    };
    repo::add_item(&state.db, id, media_id, user.id).await?;
    let back = crate::util::local_redirect(&f.back, &format!("/lists/{id}"));
    Ok(Redirect::to(&back).into_response())
}

pub async fn remove_item(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, item_id)): Path<(i64, i64)>,
) -> AppResult<Response> {
    load_editable(&state, &user, id).await?;
    repo::remove_item(&state.db, id, item_id, user.id).await?;
    Ok(Redirect::to(&format!("/lists/{id}")).into_response())
}

#[derive(Deserialize)]
pub struct NoteForm {
    #[serde(default)]
    note: String,
}

pub async fn note_item(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, item_id)): Path<(i64, i64)>,
    Form(f): Form<NoteForm>,
) -> AppResult<Response> {
    load_editable(&state, &user, id).await?;
    repo::set_note(
        &state.db,
        id,
        item_id,
        clean(&f.note, MAX_NOTE).as_deref(),
        user.id,
    )
    .await?;
    Ok(Redirect::to(&format!("/lists/{id}")).into_response())
}

#[derive(Deserialize)]
pub struct MoveForm {
    dir: String,
}

pub async fn move_item(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, item_id)): Path<(i64, i64)>,
    Form(f): Form<MoveForm>,
) -> AppResult<Response> {
    load_editable(&state, &user, id).await?;
    let delta = if f.dir == "up" { -1 } else { 1 };
    repo::move_item(&state.db, id, item_id, delta, user.id).await?;
    Ok(Redirect::to(&format!("/lists/{id}")).into_response())
}

#[derive(Deserialize)]
pub struct EditorForm {
    username: String,
}

pub async fn add_editor(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
    Form(f): Form<EditorForm>,
) -> AppResult<Response> {
    let (list, access) = load(&state, &user, id).await?;
    if !access.owner || !list.collaborative {
        return Err(AppError::Forbidden);
    }
    let name = users::normalize_username(&f.username);
    if let Some(u) = users::by_username(&state.db, &name)
        .await?
        .filter(|u| !u.disabled && u.id != user.id)
    {
        repo::add_editor(&state.db, id, u.id).await?;
    }
    Ok(Redirect::to(&format!("/lists/{id}")).into_response())
}

pub async fn remove_editor(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, uid)): Path<(i64, i64)>,
) -> AppResult<Response> {
    let (_, access) = load(&state, &user, id).await?;
    // The owner removes anyone; editors can remove themselves.
    if !access.owner && uid != user.id {
        return Err(AppError::Forbidden);
    }
    repo::remove_editor(&state.db, id, uid).await?;
    let to = if access.owner {
        format!("/lists/{id}")
    } else {
        "/lists".into()
    };
    Ok(Redirect::to(&to).into_response())
}

// --- Title page sheet: add the title to collections -------------------------------------

struct PickData {
    t: SheetTitle,
    picks: Vec<repo::Pick>,
    sheet: bool,
}

#[derive(Template)]
#[template(path = "title_collections.html")]
struct PickPage {
    ctx: Ctx,
    d: PickData,
}

#[derive(Template)]
#[template(path = "title_collections.html", block = "content")]
struct PickSheet {
    ctx: Ctx,
    d: PickData,
}

async fn render_picks(
    state: &AppState,
    s: &Session,
    headers: &HeaderMap,
    user: &SessionUser,
    kind: MediaType,
    tmdb_id: i64,
    media_id: i64,
) -> AppResult<Response> {
    let sheet = is_fragment_request(headers);
    let d = PickData {
        t: sheet_title(state, kind, tmdb_id).await?,
        picks: repo::picks(&state.db, user.id, media_id).await?,
        sheet,
    };
    let ctx = Ctx::new(s, &state.cfg.source_url, "search");
    if sheet {
        render(&PickSheet { ctx, d })
    } else {
        render(&PickPage { ctx, d })
    }
}

pub async fn title_sheet(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, tmdb_id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let media_id = media_id_for(&state, kind, tmdb_id).await?;
    render_picks(&state, &s, &headers, &user, kind, tmdb_id, media_id).await
}

#[derive(Deserialize)]
pub struct PickForm {
    on: String,
}

/// Add the title to, or remove it from, a collection the user can edit.
pub async fn title_toggle(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, tmdb_id, id)): Path<(String, i64, i64)>,
    Form(f): Form<PickForm>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    load_editable(&state, &user, id).await?;
    let media_id = media_id_for(&state, kind, tmdb_id).await?;
    if f.on == "1" {
        repo::add_item(&state.db, id, media_id, user.id).await?;
    } else {
        repo::remove_media(&state.db, id, media_id, user.id).await?;
    }
    if !is_fragment_request(&headers) {
        return Ok(
            Redirect::to(&format!("/title/{}/{tmdb_id}/collections", kind.as_str()))
                .into_response(),
        );
    }
    render_picks(&state, &s, &headers, &user, kind, tmdb_id, media_id).await
}

#[derive(Deserialize)]
pub struct QuickCreateForm {
    name: String,
}

/// Create a collection from the title page and put the title in it.
pub async fn title_create(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, tmdb_id)): Path<(String, i64)>,
    Form(f): Form<QuickCreateForm>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let name =
        clean(&f.name, MAX_NAME).ok_or_else(|| AppError::BadRequest("name required".into()))?;
    let media_id = media_id_for(&state, kind, tmdb_id).await?;
    let id = repo::create(&state.db, user.id, &name, None, false, false).await?;
    repo::add_item(&state.db, id, media_id, user.id).await?;
    if !is_fragment_request(&headers) {
        return Ok(
            Redirect::to(&format!("/title/{}/{tmdb_id}/collections", kind.as_str()))
                .into_response(),
        );
    }
    render_picks(&state, &s, &headers, &user, kind, tmdb_id, media_id).await
}
