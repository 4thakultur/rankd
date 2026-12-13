// SPDX-License-Identifier: AGPL-3.0-only
//! Home: the Discover page. Trending titles, new releases, acclaimed and top-rated titles,
//! the best of each genre, and recommendations based on what the user loved.
//!
//! The page itself makes no external call: each row is loaded lazily by htmx from
//! `/discover/row`, so a slow or unreachable TMDB never blocks the shell.

use std::collections::HashSet;

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use futures_util::future::join_all;
use serde::Deserialize;

use crate::auth::session::{AuthUser, Session};
use crate::db::media as media_repo;
use crate::domain::media::Genre;
use crate::domain::MediaType;
use crate::error::{AppError, AppResult};
use crate::i18n::{t, tf};
use crate::providers::{Catalog, SearchResult};
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::web::{is_fragment_request, render, Ctx};

/// Rows of personal recommendations ("Because you loved X").
const FOR_YOU_ROWS: i64 = 2;
const ROW_LEN: usize = 20;
/// Infinite scroll stops after this many pages on "see all" grids.
const MAX_PAGES: u32 = 15;

/// One row of the Discover page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Catalog(Catalog),
    /// Personal recommendations, seeded from titles the user liked or rated highly.
    ForYou,
    /// Genre shortcuts.
    Genres,
}

impl Section {
    pub fn parse(slug: &str) -> Option<Self> {
        let num = |prefix: &str| {
            slug.strip_prefix(prefix)
                .and_then(|n| n.parse::<i64>().ok())
        };
        Some(match slug {
            "trending" => Self::Catalog(Catalog::Trending),
            "now" => Self::Catalog(Catalog::NowPlaying),
            "upcoming" => Self::Catalog(Catalog::Upcoming),
            "acclaimed" => Self::Catalog(Catalog::Acclaimed),
            "top" => Self::Catalog(Catalog::TopRated),
            "for-you" => Self::ForYou,
            "genres" => Self::Genres,
            _ => {
                if let Some(id) = num("genre-").filter(|id| *id > 0) {
                    Self::Catalog(Catalog::Genre(id))
                } else if let Some(id) = num("similar-").filter(|id| *id > 0) {
                    Self::Catalog(Catalog::Similar(id))
                } else {
                    return None;
                }
            }
        })
    }

    pub fn slug(self) -> String {
        match self {
            Self::Catalog(Catalog::Trending) => "trending".into(),
            Self::Catalog(Catalog::NowPlaying) => "now".into(),
            Self::Catalog(Catalog::Upcoming) => "upcoming".into(),
            Self::Catalog(Catalog::Acclaimed) => "acclaimed".into(),
            Self::Catalog(Catalog::TopRated) => "top".into(),
            Self::Catalog(Catalog::Genre(id)) => format!("genre-{id}"),
            Self::Catalog(Catalog::Similar(id)) => format!("similar-{id}"),
            Self::ForYou => "for-you".into(),
            Self::Genres => "genres".into(),
        }
    }
}

/// i18n keys for a catalog's title and subtitle. Genre and Similar titles are dynamic.
fn catalog_keys(kind: MediaType, c: Catalog) -> (&'static str, &'static str) {
    use MediaType::{Movie, Tv};
    match (c, kind) {
        (Catalog::Trending, _) => ("discover.trending", "discover.trending_sub"),
        (Catalog::NowPlaying, Movie) => ("discover.now_playing", "discover.now_playing_sub"),
        (Catalog::NowPlaying, Tv) => ("discover.on_the_air", "discover.on_the_air_sub"),
        (Catalog::Upcoming, Movie) => ("discover.upcoming", "discover.upcoming_sub"),
        (Catalog::Upcoming, Tv) => ("discover.new_shows", "discover.new_shows_sub"),
        (Catalog::Acclaimed, Movie) => ("discover.acclaimed_movie", "discover.acclaimed_sub"),
        (Catalog::Acclaimed, Tv) => ("discover.acclaimed_tv", "discover.acclaimed_sub"),
        (Catalog::TopRated, _) => ("discover.top_rated", "discover.top_rated_sub"),
        (Catalog::Genre(_), _) => ("discover.genre", "discover.genre_sub"),
        (Catalog::Similar(_), _) => ("discover.similar", "discover.similar_sub"),
    }
}

/// Rows of the Discover page, in display order.
pub fn home_sections(kind: MediaType) -> Vec<Section> {
    let genres: &[i64] = match kind {
        // Action, Comedy, Science Fiction, Thriller, Animation.
        MediaType::Movie => &[28, 35, 878, 53, 16],
        // Drama, Comedy, Sci-Fi & Fantasy, Crime, Animation.
        MediaType::Tv => &[18, 35, 10765, 80, 16],
    };
    let mut s = vec![Section::Catalog(Catalog::Trending), Section::ForYou];
    // "On the air" for shows is mostly soaps and daily shows: movies only.
    if kind == MediaType::Movie {
        s.push(Section::Catalog(Catalog::NowPlaying));
    }
    s.extend([
        Section::Catalog(Catalog::Upcoming),
        Section::Catalog(Catalog::Acclaimed),
        Section::Genres,
    ]);
    s.extend(genres.iter().map(|g| Section::Catalog(Catalog::Genre(*g))));
    s.push(Section::Catalog(Catalog::TopRated));
    s
}

fn parse_kind(s: Option<&str>) -> MediaType {
    s.and_then(|k| k.parse().ok()).unwrap_or(MediaType::Movie)
}

async fn genre_name(state: &AppState, kind: MediaType, id: i64) -> Option<String> {
    let genres = state.metadata.genres(kind).await.ok()?;
    genres.into_iter().find(|g| g.id == id).map(|g| g.name)
}

/// Human title and subtitle of a catalog list.
async fn catalog_title(state: &AppState, kind: MediaType, c: Catalog) -> (String, String) {
    let (title_key, sub_key) = catalog_keys(kind, c);
    let title = match c {
        Catalog::Genre(id) => genre_name(state, kind, id)
            .await
            .unwrap_or_else(|| t(title_key).to_owned()),
        Catalog::Similar(id) => match state.metadata.details(kind, id).await {
            Ok(d) => tf("discover.because", &[("title", &d.title)]),
            Err(_) => t(title_key).to_owned(),
        },
        _ => t(title_key).to_owned(),
    };
    (title, t(sub_key).to_owned())
}

// --- Home ------------------------------------------------------------------------------

pub struct Placeholder {
    pub slug: String,
    /// Rows near the top load right away; the others when scrolled into view.
    pub eager: bool,
    pub hero: bool,
}

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage {
    ctx: Ctx,
    kind: &'static str,
    rows: Vec<Placeholder>,
}

#[derive(Deserialize, Default)]
pub struct KindQuery {
    kind: Option<String>,
}

pub async fn home(
    State(state): State<AppState>,
    AuthUser(_user): AuthUser,
    s: Session,
    Query(q): Query<KindQuery>,
) -> AppResult<Response> {
    let kind = parse_kind(q.kind.as_deref());
    let rows = home_sections(kind)
        .into_iter()
        .enumerate()
        .map(|(i, sec)| Placeholder {
            slug: sec.slug(),
            eager: i < 3,
            hero: sec == Section::Catalog(Catalog::Trending),
        })
        .collect();
    render(&HomePage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "home"),
        kind: kind.as_str(),
        rows,
    })
}

// --- Rows (htmx fragments) -------------------------------------------------------------

#[derive(Template)]
#[template(path = "partials/discover_row.html")]
struct RowPartial {
    kind: &'static str,
    title: String,
    subtitle: String,
    see_all: Option<String>,
    hero: bool,
    items: Vec<SearchResult>,
    genres: Vec<Genre>,
    error: bool,
}

#[derive(Deserialize)]
pub struct RowQuery {
    kind: Option<String>,
    list: String,
}

pub async fn row(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    headers: HeaderMap,
    Query(q): Query<RowQuery>,
) -> AppResult<Response> {
    let kind = parse_kind(q.kind.as_deref());
    let section = Section::parse(&q.list).ok_or(AppError::NotFound)?;
    if !is_fragment_request(&headers) {
        // Rows only make sense inside the Discover page.
        return Ok(match section {
            Section::Catalog(_) => {
                Redirect::to(&format!("/discover/{kind}/{}", section.slug())).into_response()
            }
            _ => Redirect::to(&format!("/?kind={kind}")).into_response(),
        });
    }
    let row = |title: String, subtitle: String| RowPartial {
        kind: kind.as_str(),
        title,
        subtitle,
        see_all: None,
        hero: false,
        items: vec![],
        genres: vec![],
        error: false,
    };
    match section {
        Section::Genres => {
            let mut r = row(t("discover.genres").to_owned(), String::new());
            match state.metadata.genres(kind).await {
                Ok(g) => r.genres = g,
                Err(e) => {
                    tracing::warn!(error = %e, "genre list failed");
                    r.error = true;
                }
            }
            render(&r)
        }
        Section::ForYou => {
            let seeds =
                media_repo::recommendation_seeds(&state.db, user.id, kind, FOR_YOU_ROWS).await?;
            if seeds.is_empty() {
                return Ok(Html("").into_response());
            }
            let known: HashSet<i64> = media_repo::known_tmdb_ids(&state.db, user.id, kind)
                .await?
                .into_iter()
                .collect();
            let lists = join_all(seeds.iter().map(|seed| {
                state
                    .metadata
                    .catalog(kind, Catalog::Similar(seed.tmdb_id), 1)
            }))
            .await;
            let mut html = String::new();
            let mut shown = HashSet::new();
            for (seed, list) in seeds.iter().zip(lists) {
                let items: Vec<_> = match list {
                    Ok(items) => items
                        .into_iter()
                        .filter(|i| !known.contains(&i.tmdb_id) && shown.insert(i.tmdb_id))
                        .take(ROW_LEN)
                        .collect(),
                    Err(e) => {
                        tracing::warn!(error = %e, "recommendations failed");
                        continue;
                    }
                };
                if items.is_empty() {
                    continue;
                }
                let mut r = row(
                    tf("discover.because", &[("title", &seed.title)]),
                    t("discover.for_you_sub").to_owned(),
                );
                r.see_all = Some(format!(
                    "/discover/{kind}/{}",
                    Section::Catalog(Catalog::Similar(seed.tmdb_id)).slug()
                ));
                r.items = items;
                html.push_str(&r.render()?);
            }
            Ok(Html(html).into_response())
        }
        Section::Catalog(c) => {
            let (list, (title, subtitle)) = tokio::join!(
                state.metadata.catalog(kind, c, 1),
                catalog_title(&state, kind, c)
            );
            let mut r = row(title, subtitle);
            r.hero = c == Catalog::Trending;
            r.see_all = Some(format!("/discover/{kind}/{}", section.slug()));
            match list {
                Ok(items) if items.is_empty() => return Ok(Html("").into_response()),
                Ok(mut items) => {
                    items.truncate(if r.hero { 10 } else { ROW_LEN });
                    r.items = items;
                }
                Err(e) => {
                    tracing::warn!(error = %e, list = %q.list, "discover row failed");
                    r.error = true;
                    r.see_all = None;
                }
            }
            render(&r)
        }
    }
}

// --- "See all" grids -------------------------------------------------------------------

#[derive(Template)]
#[template(path = "discover_grid.html")]
struct GridPage {
    ctx: Ctx,
    kind: &'static str,
    title: String,
    subtitle: String,
    items: String,
}

#[derive(Template)]
#[template(path = "partials/discover_grid_items.html")]
struct GridItems {
    items: Vec<SearchResult>,
    error: bool,
    next: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct PageQuery {
    #[serde(default)]
    page: u32,
}

pub async fn grid(
    State(state): State<AppState>,
    AuthUser(_user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, slug)): Path<(String, String)>,
    Query(q): Query<PageQuery>,
) -> AppResult<Response> {
    let kind: MediaType = kind.parse().map_err(|_| AppError::NotFound)?;
    let Some(Section::Catalog(c)) = Section::parse(&slug) else {
        return Err(AppError::NotFound);
    };
    let page = q.page.clamp(1, MAX_PAGES);
    let (items, error) = match state.metadata.catalog(kind, c, page).await {
        Ok(items) => (items, false),
        Err(e) => {
            tracing::warn!(error = %e, slug, "discover grid failed");
            (vec![], true)
        }
    };
    let next = (!items.is_empty() && page < MAX_PAGES)
        .then(|| format!("/discover/{kind}/{slug}?page={}", page + 1));
    let partial = GridItems { items, error, next };
    if page > 1 && is_fragment_request(&headers) {
        return render(&partial);
    }
    let (title, subtitle) = catalog_title(&state, kind, c).await;
    render(&GridPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "home"),
        kind: kind.as_str(),
        title,
        subtitle,
        items: partial.render()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_round_trip() {
        for kind in [MediaType::Movie, MediaType::Tv] {
            for s in home_sections(kind) {
                assert_eq!(Section::parse(&s.slug()), Some(s));
            }
        }
        let similar = Section::Catalog(Catalog::Similar(949));
        assert_eq!(Section::parse(&similar.slug()), Some(similar));
        assert_eq!(Section::parse("genre-0"), None);
        assert_eq!(Section::parse("genre-x"), None);
        assert_eq!(Section::parse("../etc"), None);
    }

    #[test]
    fn trending_comes_first() {
        let s = home_sections(MediaType::Tv);
        assert_eq!(s[0], Section::Catalog(Catalog::Trending));
        assert!(s.contains(&Section::ForYou));
    }
}
