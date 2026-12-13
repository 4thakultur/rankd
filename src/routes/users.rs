// SPDX-License-Identifier: AGPL-3.0-only
//! Profiles, diary, likes, following, members directory.

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;

use crate::auth::session::{AuthUser, Session, SessionUser};
use crate::db::{diary, lists, media as media_repo, social, users};
use crate::domain::MediaType;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::util::today;
use crate::web::{render, Ctx};

/// Header data shared by all profile sub-pages.
pub struct ProfileHeader {
    pub username: String,
    pub display_name: String,
    pub is_me: bool,
    pub following: bool,
    pub stats: social::ProfileStats,
    /// Active profile tab: `overview`, `diary` or `likes`.
    pub section: &'static str,
    /// Current year, for the "watched this year" line.
    pub year: i32,
    /// Profile picture version (for `/u/{username}/avatar?v=`), if the user has one.
    pub avatar_version: Option<String>,
}

impl ProfileHeader {
    pub fn initial(&self) -> String {
        self.display_name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
    }
}

/// Load a profile the viewer is allowed to see (own, or visible to members).
async fn load(
    state: &AppState,
    viewer: &SessionUser,
    username: &str,
    section: &'static str,
) -> AppResult<(users::User, ProfileHeader)> {
    let u = users::by_username(&state.db, username)
        .await?
        .filter(|u| !u.disabled)
        .ok_or(AppError::NotFound)?;
    let is_me = u.id == viewer.id;
    if !is_me && !u.profile_public && !viewer.is_admin() {
        return Err(AppError::NotFound);
    }
    let year = today().year();
    let header = ProfileHeader {
        username: u.username.clone(),
        display_name: u.display_name.clone(),
        is_me,
        following: !is_me && social::is_following(&state.db, viewer.id, u.id).await?,
        stats: social::profile_stats(&state.db, u.id, year).await?,
        section,
        year,
        avatar_version: crate::db::avatars::version(&state.db, u.id).await?,
    };
    Ok((u, header))
}

#[derive(Deserialize, Default)]
pub struct KindQuery {
    #[serde(default)]
    kind: String,
}

impl KindQuery {
    fn kind(&self) -> Option<MediaType> {
        self.kind.parse().ok()
    }
}

/// A user's profile picture. Same visibility as the profile; long-cached since the URL
/// carries the version.
pub async fn avatar(
    State(state): State<AppState>,
    AuthUser(viewer): AuthUser,
    Path(username): Path<String>,
) -> AppResult<Response> {
    let u = users::by_username(&state.db, &username)
        .await?
        .filter(|u| !u.disabled)
        .ok_or(AppError::NotFound)?;
    if u.id != viewer.id && !u.profile_public && !viewer.is_admin() {
        return Err(AppError::NotFound);
    }
    let a = crate::db::avatars::get(&state.db, u.id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, a.content_type),
            (
                axum::http::header::CACHE_CONTROL,
                "private, max-age=31536000, immutable".to_owned(),
            ),
        ],
        a.data,
    )
        .into_response())
}

#[derive(Template)]
#[template(path = "profile.html")]
struct ProfilePage {
    ctx: Ctx,
    p: ProfileHeader,
    recent: Vec<diary::DiaryRow>,
    has_more: bool,
    /// The profile owner's collections, shown as highlight bubbles.
    collections: Vec<CollectionHighlight>,
}

/// A collection bubble in the profile's highlight row.
struct CollectionHighlight {
    id: i64,
    name: String,
    cover: Option<String>,
}

pub async fn profile(
    State(state): State<AppState>,
    AuthUser(viewer): AuthUser,
    s: Session,
    Path(username): Path<String>,
) -> AppResult<Response> {
    const GRID: i64 = 30;
    let (u, p) = load(&state, &viewer, &username, "overview").await?;
    let tab = if p.is_me { "profile" } else { "home" };
    let mut recent = diary::for_user(&state.db, u.id, None, GRID + 1, 0).await?;
    let has_more = recent.len() as i64 > GRID;
    recent.truncate(GRID as usize);
    let owned = lists::owned_by(&state.db, u.id).await?;
    let collections = lists::with_covers(&state.db, owned)
        .await?
        .into_iter()
        .map(|c| CollectionHighlight {
            id: c.list.id,
            name: c.list.name,
            cover: c.covers.into_iter().next(),
        })
        .collect();
    render(&ProfilePage {
        ctx: Ctx::new(&s, &state.cfg.source_url, tab),
        recent,
        has_more,
        collections,
        p,
    })
}

#[derive(Template)]
#[template(path = "diary.html")]
struct DiaryPage {
    ctx: Ctx,
    p: ProfileHeader,
    entries: Vec<diary::DiaryRow>,
    kind: String,
    page: i64,
    has_more: bool,
}

#[derive(Deserialize, Default)]
pub struct DiaryQuery {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    page: i64,
}

pub async fn diary(
    State(state): State<AppState>,
    AuthUser(viewer): AuthUser,
    s: Session,
    Path(username): Path<String>,
    Query(q): Query<DiaryQuery>,
) -> AppResult<Response> {
    const PER_PAGE: i64 = 50;
    let (u, p) = load(&state, &viewer, &username, "diary").await?;
    let page = q.page.max(0);
    let kind = q.kind.parse::<MediaType>().ok();
    let mut entries = diary::for_user(&state.db, u.id, kind, PER_PAGE + 1, page * PER_PAGE).await?;
    let has_more = entries.len() as i64 > PER_PAGE;
    entries.truncate(PER_PAGE as usize);
    render(&DiaryPage {
        ctx: Ctx::new(
            &s,
            &state.cfg.source_url,
            if p.is_me { "profile" } else { "home" },
        ),
        p,
        entries,
        kind: kind.map(|k| k.as_str().to_owned()).unwrap_or_default(),
        page,
        has_more,
    })
}

#[derive(Template)]
#[template(path = "poster_grid_page.html")]
struct GridPage {
    ctx: Ctx,
    p: ProfileHeader,
    items: Vec<media_repo::PosterItem>,
    kind: String,
    section: &'static str,
    title_key: &'static str,
    empty_key: &'static str,
}

pub async fn likes(
    State(state): State<AppState>,
    AuthUser(viewer): AuthUser,
    s: Session,
    Path(username): Path<String>,
    Query(q): Query<KindQuery>,
) -> AppResult<Response> {
    let (u, p) = load(&state, &viewer, &username, "likes").await?;
    render(&GridPage {
        ctx: Ctx::new(
            &s,
            &state.cfg.source_url,
            if p.is_me { "profile" } else { "home" },
        ),
        items: media_repo::liked(&state.db, u.id, q.kind()).await?,
        kind: q.kind,
        p,
        section: "likes",
        title_key: "profile.likes",
        empty_key: "profile.likes_empty",
    })
}

#[derive(Deserialize)]
pub struct FollowForm {
    on: String,
}

pub async fn follow(
    State(state): State<AppState>,
    AuthUser(viewer): AuthUser,
    Path(username): Path<String>,
    Form(f): Form<FollowForm>,
) -> AppResult<Response> {
    let (u, _) = load(&state, &viewer, &username, "overview").await?;
    social::set_following(&state.db, viewer.id, u.id, f.on == "1").await?;
    Ok(Redirect::to(&format!("/u/{}", u.username)).into_response())
}

#[derive(Template)]
#[template(path = "members.html")]
struct MembersPage {
    ctx: Ctx,
    members: Vec<social::Member>,
}

pub async fn members(
    State(state): State<AppState>,
    AuthUser(viewer): AuthUser,
    s: Session,
) -> AppResult<Response> {
    render(&MembersPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "home"),
        members: social::members(&state.db, viewer.id).await?,
    })
}
