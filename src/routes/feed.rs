// SPDX-License-Identifier: AGPL-3.0-only
//! Activity feed of the user and the people they follow.

use askama::Template;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use serde::Deserialize;

use crate::auth::session::{AuthUser, Session};
use crate::db::{media as media_repo, social};
use crate::error::AppResult;
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::util::now;
use crate::web::{is_fragment_request, render, Ctx};

const PAGE: i64 = 30;

#[derive(Template)]
#[template(path = "feed.html")]
struct FeedPage {
    ctx: Ctx,
    feed: String,
    watchlist: Vec<media_repo::PosterItem>,
}

#[derive(Template)]
#[template(path = "partials/feed.html")]
struct FeedPartial {
    items: Vec<social::FeedItem>,
    next: Option<i64>,
}

#[derive(Deserialize, Default)]
pub struct FeedQuery {
    before: Option<i64>,
}

pub async fn feed(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Query(q): Query<FeedQuery>,
) -> AppResult<Response> {
    let before = q.before.unwrap_or_else(|| now() + 1);
    let items = social::feed(&state.db, user.id, PAGE, before).await?;
    let next = (items.len() as i64 == PAGE)
        .then(|| items.last().map(|i| i.at))
        .flatten();
    let feed = FeedPartial { items, next };
    if q.before.is_some() && is_fragment_request(&headers) {
        return render(&feed);
    }
    let watchlist = crate::db::watchlists::all_items(&state.db, user.id, 12).await?;
    render(&FeedPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "home"),
        feed: feed.render()?,
        watchlist,
    })
}
