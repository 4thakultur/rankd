// SPDX-License-Identifier: AGPL-3.0-only
//! Search, title detail page and per-title actions (rate, like, watchlists, diary).

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;

use crate::auth::session::{AuthUser, Session};
use crate::db::{diary, media as repo, watchlists};
use crate::domain::media::Availability;
use crate::domain::{MediaType, Rating};
use crate::error::{AppError, AppResult};
use crate::providers::{ExternalRatings, MediaDetails, PersonResult, SearchHits, SearchScope};
use crate::ratings::{self, Outcome};
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::util::{format_date, human_date, parse_date, today};
use crate::web::{is_fragment_request, render, Ctx};

pub(crate) fn parse_kind(kind: &str) -> AppResult<MediaType> {
    kind.parse().map_err(|_| AppError::NotFound)
}

/// Fetch details from the provider and keep the local copy fresh. Returns (media_id, details).
pub async fn load_title(
    state: &AppState,
    kind: MediaType,
    tmdb_id: i64,
) -> AppResult<(i64, MediaDetails)> {
    let details = state
        .metadata
        .details(kind, tmdb_id)
        .await
        .map_err(|e| match e {
            crate::providers::ProviderError::NotFound => AppError::NotFound,
            other => AppError::Provider(other),
        })?;
    let id = repo::upsert(&state.db, &details).await?;
    Ok((id, details))
}

// --- Search ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct SearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    kind: String,
}

#[derive(Template)]
#[template(path = "search.html")]
struct SearchPage {
    ctx: Ctx,
    q: String,
    kind: String,
    results: SearchHits,
    error: bool,
}

#[derive(Template)]
#[template(path = "partials/search_results.html")]
struct SearchResults {
    q: String,
    kind: String,
    results: SearchHits,
    error: bool,
}

/// "Réalisation · Heat, Collateral, Ali".
pub fn person_subtitle(p: &PersonResult) -> String {
    let dept = p.known_for_department.as_deref().map(|d| match d {
        "Acting" => crate::i18n::t("search.dept.acting").to_owned(),
        "Directing" => crate::i18n::t("search.dept.directing").to_owned(),
        "Writing" => crate::i18n::t("search.dept.writing").to_owned(),
        "Production" => crate::i18n::t("search.dept.production").to_owned(),
        other => other.to_owned(),
    });
    let titles = (!p.known_for.is_empty()).then(|| p.known_for.join(", "));
    [dept, titles]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

pub async fn search(
    State(state): State<AppState>,
    AuthUser(_user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Query(q): Query<SearchQuery>,
) -> AppResult<Response> {
    let scope = match q.kind.as_str() {
        "person" => SearchScope::People,
        k => k
            .parse::<MediaType>()
            .map_or(SearchScope::All, SearchScope::Media),
    };
    let query: String = q.q.trim().chars().take(100).collect();
    let (results, error) = if query.is_empty() {
        (SearchHits::default(), false)
    } else {
        match state.metadata.search(&query, scope, 1).await {
            Ok(r) => (r, false),
            Err(e) => {
                tracing::warn!(error = %e, "search failed");
                (SearchHits::default(), true)
            }
        }
    };
    let kind_s = match scope {
        SearchScope::All => String::new(),
        SearchScope::Media(k) => k.as_str().to_owned(),
        SearchScope::People => "person".to_owned(),
    };
    if is_fragment_request(&headers) && headers.get("hx-target").is_some_and(|v| v == "results") {
        return render(&SearchResults {
            q: query,
            kind: kind_s,
            results,
            error,
        });
    }
    render(&SearchPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "search"),
        q: query,
        kind: kind_s,
        results,
        error,
    })
}

// --- Title page -----------------------------------------------------------------------

#[derive(Template)]
#[template(path = "title.html")]
struct TitlePage {
    ctx: Ctx,
    d: MediaDetails,
    kind: &'static str,
    actions: String,
    avg: Option<i64>,
    rating_count: i64,
    histogram: Vec<(i64, u8)>,
    entries: Vec<diary::DiaryRow>,
    reviews: Vec<diary::ReviewRow>,
    ratings_enabled: bool,
    /// Jellyfin user with Seerr configured: show the request card.
    requests_enabled: bool,
    region: String,
}

impl TitlePage {
    fn avg_label(&self) -> String {
        self.avg
            .map(|a| format!("{},{}", a / 10, a % 10))
            .unwrap_or_default()
    }

    fn runtime_label(&self) -> String {
        self.d
            .runtime_minutes
            .map(runtime_label)
            .unwrap_or_default()
    }

    fn genres_label(&self) -> String {
        self.d
            .genres
            .iter()
            .map(|g| g.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn date_label(d: &Option<String>) -> String {
        d.as_deref()
            .and_then(parse_date)
            .map(human_date)
            .unwrap_or_default()
    }

    fn status_key(&self) -> &'static str {
        status_key(self.d.status.as_deref())
    }
}

pub fn status_key(status: Option<&str>) -> &'static str {
    match status {
        Some("Returning Series") => "title.status.returning",
        Some("Ended") => "title.status.ended",
        Some("Canceled") => "title.status.canceled",
        Some("In Production") => "title.status.in_production",
        Some("Planned") => "title.status.planned",
        Some("Released") => "title.status.released",
        Some("Post Production") => "title.status.post_production",
        _ => "title.status.unknown",
    }
}

pub fn runtime_label(m: i64) -> String {
    if m >= 60 {
        format!("{} h {:02}", m / 60, m % 60)
    } else {
        format!("{m} min")
    }
}

/// The two main buttons of a title page (rate, add to a watchlist). Re-rendered out of
/// band whenever a sheet changes the user's state.
#[derive(Template)]
#[template(path = "partials/actions.html")]
pub struct ActionsPartial {
    kind: &'static str,
    tmdb_id: i64,
    state: repo::UserMedia,
    /// Names of the user's watchlists that contain the title.
    in_watchlists: Vec<String>,
    /// Not out yet: can't be rated.
    upcoming: bool,
    oob: bool,
}

impl ActionsPartial {
    fn stars(&self) -> String {
        self.state
            .rating()
            .map(|r| r.to_string())
            .unwrap_or_default()
    }

    fn watchlist_label(&self) -> String {
        match self.in_watchlists.as_slice() {
            [] => crate::i18n::t("title.watchlist").to_owned(),
            [one] => one.clone(),
            many => crate::i18n::tf("title.in_watchlists", &[("n", &many.len().to_string())]),
        }
    }
}

async fn actions(
    state: &AppState,
    user_id: i64,
    media_id: i64,
    kind: MediaType,
    tmdb_id: i64,
    oob: bool,
) -> AppResult<ActionsPartial> {
    Ok(ActionsPartial {
        kind: kind.as_str(),
        tmdb_id,
        state: repo::user_state(&state.db, user_id, media_id).await?,
        in_watchlists: watchlists::membership(&state.db, user_id, media_id)
            .await?
            .into_iter()
            .filter(|m| m.contains)
            .map(|m| m.list.name)
            .collect(),
        upcoming: !repo::availability(&state.db, media_id).await?.is_released(),
        oob,
    })
}

/// "Sortie prévue le 10 mars 2027" for a title that isn't out yet, `None` once it is.
fn upcoming_label(a: Availability) -> Option<String> {
    match a {
        Availability::Released => None,
        Availability::Upcoming(Some(d)) => Some(crate::i18n::tf(
            "title.upcoming_on",
            &[("date", &human_date(d))],
        )),
        Availability::Upcoming(None) => Some(crate::i18n::t("title.upcoming").to_owned()),
    }
}

/// Ratings and diary entries are only for titles that are out.
async fn ensure_released(state: &AppState, media_id: i64) -> AppResult<()> {
    if repo::availability(&state.db, media_id).await?.is_released() {
        Ok(())
    } else {
        Err(AppError::BadRequest("title not released yet".into()))
    }
}

pub async fn title(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Path((kind, tmdb_id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let (media_id, d) = load_title(&state, kind, tmdb_id).await?;
    let (avg, rating_count) = repo::instance_average(&state.db, media_id).await?;
    let hist = repo::rating_histogram(&state.db, media_id).await?;
    let max = hist.iter().copied().max().unwrap_or(0).max(1);
    // Bar heights in 10% steps (CSS classes, since inline styles are blocked by the CSP).
    let histogram = hist
        .iter()
        .map(|&n| (n, u8::try_from((n * 10 + max - 1) / max).unwrap_or(10)))
        .collect();
    render(&TitlePage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "search"),
        kind: kind.as_str(),
        actions: actions(&state, user.id, media_id, kind, tmdb_id, false)
            .await?
            .render()?,
        avg,
        rating_count,
        histogram,
        entries: diary::for_user_and_media(&state.db, user.id, media_id).await?,
        reviews: diary::reviews_for_media(&state.db, media_id, user.id).await?,
        ratings_enabled: state.ratings.is_some(),
        requests_enabled: crate::routes::requests::requester(&state, user.id)
            .await?
            .is_some(),
        region: state.cfg.tmdb_region.clone(),
        d,
    })
}

#[derive(Template)]
#[template(path = "partials/external_ratings.html")]
struct ExternalRatingsPartial {
    outcome: Outcome,
    imdb_id: Option<String>,
}

impl ExternalRatingsPartial {
    fn ratings(&self) -> Option<&ExternalRatings> {
        match &self.outcome {
            Outcome::Available(r) => Some(r),
            _ => None,
        }
    }

    fn imdb_label(&self) -> String {
        self.ratings()
            .and_then(|r| r.imdb)
            .map(|v| format!("{},{}", v / 10, v % 10))
            .unwrap_or_default()
    }

    fn has_any(&self) -> bool {
        self.ratings().is_some_and(|r| {
            r.imdb.is_some() || r.tomatometer.is_some() || r.popcornmeter.is_some()
        })
    }
}

/// Loaded lazily by the title page (`hx-trigger="load"`), so MDBList never slows the page down.
pub async fn external_ratings(
    State(state): State<AppState>,
    AuthUser(_u): AuthUser,
    Path((kind, tmdb_id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let Some(m) = repo::by_tmdb(&state.db, kind, tmdb_id).await? else {
        return Err(AppError::NotFound);
    };
    let outcome = ratings::for_media(&state, m.id, kind, tmdb_id).await?;
    let imdb_id: Option<String> =
        sqlx::query_scalar!("SELECT imdb_id FROM media WHERE id = ?", m.id)
            .fetch_one(&state.db)
            .await?;
    render(&ExternalRatingsPartial { outcome, imdb_id })
}

// --- Actions --------------------------------------------------------------------------

pub(crate) async fn media_id_for(
    state: &AppState,
    kind: MediaType,
    tmdb_id: i64,
) -> AppResult<i64> {
    match repo::by_tmdb(&state.db, kind, tmdb_id).await? {
        Some(m) => Ok(m.id),
        None => Ok(load_title(state, kind, tmdb_id).await?.0),
    }
}

/// Which bottom sheet an action was sent from, so the response can re-render it.
#[derive(Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SheetKind {
    #[default]
    None,
    Rate,
    Watchlists,
}

/// Respond with the refreshed sheet (plus the main buttons, out of band) for htmx, or
/// redirect back to the page the form came from.
#[allow(clippy::too_many_arguments)]
async fn after_action(
    state: &AppState,
    s: &Session,
    headers: &HeaderMap,
    user_id: i64,
    kind: MediaType,
    tmdb_id: i64,
    media_id: i64,
    sheet: SheetKind,
) -> AppResult<Response> {
    let base = format!("/title/{}/{tmdb_id}", kind.as_str());
    if !is_fragment_request(headers) {
        let to = match sheet {
            SheetKind::None => base,
            SheetKind::Rate => format!("{base}/rate"),
            SheetKind::Watchlists => format!("{base}/watchlists"),
        };
        return Ok(Redirect::to(&to).into_response());
    }
    match sheet {
        SheetKind::None => render(&actions(state, user_id, media_id, kind, tmdb_id, false).await?),
        SheetKind::Rate => {
            let d = rate_data(state, user_id, media_id, kind, tmdb_id, true).await?;
            render(&RateSheet {
                ctx: Ctx::new(s, &state.cfg.source_url, "search"),
                d,
            })
        }
        SheetKind::Watchlists => {
            let d = watchlist_data(state, user_id, media_id, kind, tmdb_id, true).await?;
            render(&WatchlistSheet {
                ctx: Ctx::new(s, &state.cfg.source_url, "search"),
                d,
            })
        }
    }
}

/// Shared header of the title sheets.
pub(crate) struct SheetTitle {
    pub kind: &'static str,
    pub tmdb_id: i64,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
}

pub(crate) async fn sheet_title(
    state: &AppState,
    kind: MediaType,
    tmdb_id: i64,
) -> AppResult<SheetTitle> {
    let m = repo::by_tmdb(&state.db, kind, tmdb_id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(SheetTitle {
        kind: kind.as_str(),
        tmdb_id,
        title: m.title,
        year: m.year,
        poster_path: m.poster_path,
    })
}

// --- Rate sheet ------------------------------------------------------------------------

struct RateData {
    t: SheetTitle,
    rating: u8,
    liked: bool,
    /// Set when the title isn't out yet: rating and logging are disabled.
    upcoming: Option<String>,
    sheet: bool,
    /// Refreshed main buttons, swapped out of band after an action.
    oob: Option<String>,
}

impl RateData {
    fn rating_label(&self) -> String {
        Rating::new(i64::from(self.rating))
            .map(|r| r.label())
            .unwrap_or_default()
    }
}

#[derive(Template)]
#[template(path = "rate.html")]
struct RatePage {
    ctx: Ctx,
    d: RateData,
}

#[derive(Template)]
#[template(path = "rate.html", block = "content")]
struct RateSheet {
    ctx: Ctx,
    d: RateData,
}

async fn rate_data(
    state: &AppState,
    user_id: i64,
    media_id: i64,
    kind: MediaType,
    tmdb_id: i64,
    with_oob: bool,
) -> AppResult<RateData> {
    let t = sheet_title(state, kind, tmdb_id).await?;
    let st = repo::user_state(&state.db, user_id, media_id).await?;
    let oob = if with_oob {
        Some(
            actions(state, user_id, media_id, kind, tmdb_id, true)
                .await?
                .render()?,
        )
    } else {
        None
    };
    Ok(RateData {
        t,
        rating: st.rating().map_or(0, Rating::half_stars),
        liked: st.liked,
        upcoming: upcoming_label(repo::availability(&state.db, media_id).await?),
        sheet: with_oob,
        oob,
    })
}

pub async fn rate_sheet(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, tmdb_id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let media_id = media_id_for(&state, kind, tmdb_id).await?;
    let sheet = is_fragment_request(&headers);
    let mut d = rate_data(&state, user.id, media_id, kind, tmdb_id, false).await?;
    d.sheet = sheet;
    let ctx = Ctx::new(&s, &state.cfg.source_url, "search");
    if sheet {
        render(&RateSheet { ctx, d })
    } else {
        render(&RatePage { ctx, d })
    }
}

// --- Watchlist sheet -------------------------------------------------------------------

struct WatchlistData {
    t: SheetTitle,
    lists: Vec<watchlists::Membership>,
    sheet: bool,
    oob: Option<String>,
}

#[derive(Template)]
#[template(path = "title_watchlists.html")]
struct WatchlistPage {
    ctx: Ctx,
    d: WatchlistData,
}

#[derive(Template)]
#[template(path = "title_watchlists.html", block = "content")]
struct WatchlistSheet {
    ctx: Ctx,
    d: WatchlistData,
}

async fn watchlist_data(
    state: &AppState,
    user_id: i64,
    media_id: i64,
    kind: MediaType,
    tmdb_id: i64,
    with_oob: bool,
) -> AppResult<WatchlistData> {
    let t = sheet_title(state, kind, tmdb_id).await?;
    let oob = if with_oob {
        Some(
            actions(state, user_id, media_id, kind, tmdb_id, true)
                .await?
                .render()?,
        )
    } else {
        None
    };
    Ok(WatchlistData {
        t,
        lists: watchlists::membership(&state.db, user_id, media_id).await?,
        sheet: with_oob,
        oob,
    })
}

pub async fn watchlist_sheet(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, tmdb_id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let media_id = media_id_for(&state, kind, tmdb_id).await?;
    let sheet = is_fragment_request(&headers);
    let mut d = watchlist_data(&state, user.id, media_id, kind, tmdb_id, false).await?;
    d.sheet = sheet;
    let ctx = Ctx::new(&s, &state.cfg.source_url, "search");
    if sheet {
        render(&WatchlistSheet { ctx, d })
    } else {
        render(&WatchlistPage { ctx, d })
    }
}

pub async fn watchlist_toggle(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, tmdb_id, id)): Path<(String, i64, i64)>,
    Form(f): Form<ToggleForm>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let media_id = media_id_for(&state, kind, tmdb_id).await?;
    if !watchlists::set_item(&state.db, user.id, id, media_id, f.on()).await? {
        return Err(AppError::NotFound);
    }
    after_action(
        &state,
        &s,
        &headers,
        user.id,
        kind,
        tmdb_id,
        media_id,
        SheetKind::Watchlists,
    )
    .await
}

#[derive(Deserialize)]
pub struct NewWatchlistForm {
    name: String,
}

/// Create a watchlist from the title page and put the title in it.
pub async fn watchlist_create(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, tmdb_id)): Path<(String, i64)>,
    Form(f): Form<NewWatchlistForm>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let name = crate::routes::watchlists::clean_name(&f.name)
        .ok_or_else(|| AppError::BadRequest("name required".into()))?;
    let media_id = media_id_for(&state, kind, tmdb_id).await?;
    let id = watchlists::create(&state.db, user.id, &name).await?;
    watchlists::set_item(&state.db, user.id, id, media_id, true).await?;
    after_action(
        &state,
        &s,
        &headers,
        user.id,
        kind,
        tmdb_id,
        media_id,
        SheetKind::Watchlists,
    )
    .await
}

// --- Rate / like ------------------------------------------------------------

#[derive(Deserialize)]
pub struct RateForm {
    /// 0 clears the rating, 1..=10 half stars.
    rating: i64,
    #[serde(default)]
    sheet: SheetKind,
}

pub async fn rate(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, tmdb_id)): Path<(String, i64)>,
    Form(f): Form<RateForm>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let rating = match f.rating {
        0 => None,
        v => Some(Rating::new(v).map_err(|e| AppError::BadRequest(e.to_string()))?),
    };
    let media_id = media_id_for(&state, kind, tmdb_id).await?;
    // Clearing an old rating stays possible; giving a new one needs the title to be out.
    if rating.is_some() {
        ensure_released(&state, media_id).await?;
    }
    repo::set_rating(&state.db, user.id, media_id, rating).await?;
    after_action(
        &state, &s, &headers, user.id, kind, tmdb_id, media_id, f.sheet,
    )
    .await
}

#[derive(Deserialize)]
pub struct ToggleForm {
    on: String,
    #[serde(default)]
    sheet: SheetKind,
}

impl ToggleForm {
    fn on(&self) -> bool {
        self.on == "1" || self.on == "true"
    }
}

macro_rules! toggle_handler {
    ($name:ident, $setter:path) => {
        pub async fn $name(
            State(state): State<AppState>,
            AuthUser(user): AuthUser,
            s: Session,
            headers: HeaderMap,
            Path((kind, tmdb_id)): Path<(String, i64)>,
            Form(f): Form<ToggleForm>,
        ) -> AppResult<Response> {
            let kind = parse_kind(&kind)?;
            let media_id = media_id_for(&state, kind, tmdb_id).await?;
            $setter(&state.db, user.id, media_id, f.on()).await?;
            after_action(
                &state, &s, &headers, user.id, kind, tmdb_id, media_id, f.sheet,
            )
            .await
        }
    };
}

toggle_handler!(like, repo::set_liked);

// --- Diary ----------------------------------------------------------------------------

/// Diary form data, rendered as a full page or, for htmx, as a bottom sheet (content block only).
struct LogData {
    kind: &'static str,
    tmdb_id: i64,
    title: String,
    year: Option<i64>,
    poster_path: Option<String>,
    today: String,
    rating: u8,
    liked: bool,
    rewatch: bool,
    sheet: bool,
}

#[derive(Template)]
#[template(path = "log.html")]
struct LogPage {
    ctx: Ctx,
    d: LogData,
}

#[derive(Template)]
#[template(path = "log.html", block = "content")]
struct LogSheet {
    ctx: Ctx,
    d: LogData,
}

pub async fn log_form(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    headers: HeaderMap,
    Path((kind, tmdb_id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let media_id = media_id_for(&state, kind, tmdb_id).await?;
    ensure_released(&state, media_id).await?;
    let Some(m) = repo::by_tmdb(&state.db, kind, tmdb_id).await? else {
        return Err(AppError::NotFound);
    };
    let st = repo::user_state(&state.db, user.id, media_id).await?;
    let sheet = is_fragment_request(&headers);
    let ctx = Ctx::new(&s, &state.cfg.source_url, "search");
    let d = LogData {
        kind: kind.as_str(),
        tmdb_id,
        title: m.title,
        year: m.year,
        poster_path: m.poster_path,
        today: format_date(today()),
        rating: st.rating().map_or(0, Rating::half_stars),
        liked: st.liked,
        rewatch: st.watched,
        sheet,
    };
    if sheet {
        render(&LogSheet { ctx, d })
    } else {
        render(&LogPage { ctx, d })
    }
}

#[derive(Deserialize)]
pub struct LogForm {
    watched_on: String,
    #[serde(default)]
    rating: i64,
    liked: Option<String>,
    rewatch: Option<String>,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    review: String,
    spoiler: Option<String>,
}

pub async fn log_submit(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((kind, tmdb_id)): Path<(String, i64)>,
    Form(f): Form<LogForm>,
) -> AppResult<Response> {
    let kind = parse_kind(&kind)?;
    let media_id = media_id_for(&state, kind, tmdb_id).await?;
    ensure_released(&state, media_id).await?;
    let date = parse_date(&f.watched_on)
        .filter(|d| *d <= today() + time::Duration::days(1))
        .ok_or_else(|| AppError::BadRequest("invalid date".into()))?;
    let rating = match f.rating {
        0 => None,
        v => Some(Rating::new(v).map_err(|e| AppError::BadRequest(e.to_string()))?),
    };
    let review: String = f
        .review
        .trim()
        .chars()
        .take(diary::MAX_REVIEW_LEN)
        .collect();
    let tags = diary::parse_tags(&f.tags);
    let date_s = format_date(date);
    let liked = f.liked.is_some();
    let entry_id = diary::add(
        &state.db,
        diary::NewEntry {
            user_id: user.id,
            media_id,
            watched_on: &date_s,
            rating,
            liked,
            rewatch: f.rewatch.is_some(),
            review: (!review.is_empty()).then_some(review.as_str()),
            spoiler: f.spoiler.is_some(),
            tags: &tags,
        },
    )
    .await?;
    repo::mark_watched(&state.db, user.id, media_id).await?;
    // The title's current rating is the one from the most recent watch.
    if rating.is_some() && diary::is_latest(&state.db, user.id, media_id, entry_id).await? {
        repo::set_rating(&state.db, user.id, media_id, rating).await?;
    }
    if liked {
        repo::set_liked(&state.db, user.id, media_id, true).await?;
    }
    Ok(Redirect::to(&format!("/title/{}/{tmdb_id}", kind.as_str())).into_response())
}

#[derive(Deserialize)]
pub struct DeleteEntryForm {
    #[serde(default)]
    back: String,
}

pub async fn delete_entry(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
    Form(f): Form<DeleteEntryForm>,
) -> AppResult<Response> {
    if !diary::delete(&state.db, user.id, id).await? {
        return Err(AppError::NotFound);
    }
    let back = crate::util::local_redirect(&f.back, "/");
    Ok(Redirect::to(&back).into_response())
}
