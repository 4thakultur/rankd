// SPDX-License-Identifier: AGPL-3.0-only
//! TMDB metadata provider (search, details, genres, images), with caching.

use async_trait::async_trait;
use serde::Deserialize;
use url::Url;

use super::http::send_with_backoff;
use super::{
    CastMember, Catalog, CreditRole, MediaDetails, MetadataProvider, PersonCredit, PersonDetails,
    PersonRef, PersonResult, ProviderError, SearchHits, SearchResult, SearchScope,
};
use crate::cache::{ApiCache, CATALOG_TTL, SEARCH_TTL, TMDB_TTL};
use crate::domain::media::Genre;
use crate::domain::MediaType;
use crate::util::{format_date, today};

const PROVIDER: &str = "tmdb";
pub const IMAGE_SIZES: &[&str] = &[
    "w92", "w154", "w185", "w342", "w500", "w780", "w1280", "h632", "original",
];

pub struct Tmdb {
    http: reqwest::Client,
    cache: ApiCache,
    api_key: String,
    base: Url,
    image_base: Url,
    language: String,
    region: String,
}

impl Tmdb {
    pub fn new(
        http: reqwest::Client,
        cache: ApiCache,
        api_key: String,
        base: Url,
        image_base: Url,
        language: String,
        region: String,
    ) -> Self {
        Self {
            http,
            cache,
            api_key,
            base,
            image_base,
            language,
            region,
        }
    }

    /// GET a JSON endpoint through the cache. Serves stale data if TMDB is unreachable.
    async fn get_json(
        &self,
        path: &str,
        params: &[(&str, &str)],
        ttl: i64,
    ) -> Result<String, ProviderError> {
        self.get_json_in(path, params, ttl, &self.language).await
    }

    /// Same as `get_json`, in a given language.
    async fn get_json_in(
        &self,
        path: &str,
        params: &[(&str, &str)],
        ttl: i64,
        language: &str,
    ) -> Result<String, ProviderError> {
        let mut key = format!("{path}?lang={language}");
        for (k, v) in params {
            key.push_str(&format!("&{k}={v}"));
        }
        let cached = self.cache.get(PROVIDER, &key).await?;
        if let Some(c) = &cached {
            if c.fresh(ttl) {
                return Ok(c.body.clone());
            }
        }
        match self.fetch(path, params, language).await {
            Ok(body) => {
                self.cache.put(PROVIDER, &key, &body, ttl).await?;
                Ok(body)
            }
            Err(e @ ProviderError::NotFound) => Err(e),
            Err(e) => match cached {
                Some(c) => {
                    tracing::warn!(error = %e, path, "TMDB unavailable, serving stale cache");
                    Ok(c.body)
                }
                None => Err(e),
            },
        }
    }

    async fn fetch(
        &self,
        path: &str,
        params: &[(&str, &str)],
        language: &str,
    ) -> Result<String, ProviderError> {
        let url = self
            .base
            .join(path)
            .map_err(|e| ProviderError::Decode(e.to_string()))?;
        let mut req = self
            .http
            .get(url)
            .query(&[("language", language)])
            .query(params);
        // v4 read access tokens are JWTs; v3 keys go in the query string.
        if self.api_key.starts_with("eyJ") {
            req = req.bearer_auth(&self.api_key);
        } else {
            req = req.query(&[("api_key", self.api_key.as_str())]);
        }
        let res = send_with_backoff(req).await?;
        match res.status().as_u16() {
            200 => Ok(res.text().await?),
            404 => Err(ProviderError::NotFound),
            s => Err(ProviderError::Status(s)),
        }
    }
}

fn year_of(date: Option<&str>) -> Option<i64> {
    date.and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}

#[derive(Deserialize)]
struct Page<T> {
    results: Vec<T>,
}

#[derive(Deserialize)]
struct RawSearch {
    id: i64,
    media_type: Option<String>,
    title: Option<String>,
    name: Option<String>,
    release_date: Option<String>,
    first_air_date: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    overview: Option<String>,
    // People only.
    profile_path: Option<String>,
    known_for_department: Option<String>,
    #[serde(default)]
    known_for: Vec<RawKnownFor>,
}

#[derive(Deserialize)]
struct RawKnownFor {
    title: Option<String>,
    name: Option<String>,
}

/// Titles shown under a person's name in search results.
const KNOWN_FOR_SHOWN: usize = 3;

#[derive(Deserialize)]
struct GenreList {
    genres: Vec<Genre>,
}

#[derive(Deserialize)]
struct RawCredits {
    #[serde(default)]
    cast: Vec<RawCast>,
    #[serde(default)]
    crew: Vec<RawCrew>,
}

#[derive(Deserialize)]
struct RawCast {
    id: Option<i64>,
    name: String,
    character: Option<String>,
    profile_path: Option<String>,
    #[serde(default)]
    roles: Vec<RawRole>,
}

#[derive(Deserialize)]
struct RawRole {
    character: Option<String>,
}

#[derive(Deserialize)]
struct RawCrew {
    id: Option<i64>,
    name: String,
    job: Option<String>,
}

#[derive(Deserialize)]
struct RawMovie {
    id: i64,
    title: String,
    original_title: Option<String>,
    tagline: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    runtime: Option<i64>,
    #[serde(default)]
    genres: Vec<Genre>,
    release_date: Option<String>,
    status: Option<String>,
    imdb_id: Option<String>,
    credits: Option<RawCredits>,
    release_dates: Option<Page<RawCountryReleases>>,
}

#[derive(Deserialize)]
struct RawCountryReleases {
    iso_3166_1: String,
    release_dates: Vec<RawRelease>,
}

#[derive(Deserialize)]
struct RawRelease {
    release_date: String,
    #[serde(rename = "type")]
    kind: i64,
}

#[derive(Deserialize)]
struct RawTv {
    id: i64,
    name: String,
    original_name: Option<String>,
    tagline: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    #[serde(default)]
    episode_run_time: Vec<i64>,
    #[serde(default)]
    genres: Vec<Genre>,
    first_air_date: Option<String>,
    status: Option<String>,
    number_of_seasons: Option<i64>,
    next_episode_to_air: Option<RawEpisode>,
    last_episode_to_air: Option<RawEpisode>,
    #[serde(default)]
    created_by: Vec<RawCrew2>,
    aggregate_credits: Option<RawCredits>,
    external_ids: Option<RawExternalIds>,
}

#[derive(Deserialize)]
struct RawEpisode {
    air_date: Option<String>,
    season_number: Option<i64>,
    episode_number: Option<i64>,
    runtime: Option<i64>,
}

#[derive(Deserialize)]
struct RawCrew2 {
    id: Option<i64>,
    name: String,
}

#[derive(Deserialize)]
struct RawExternalIds {
    imdb_id: Option<String>,
}

fn cast_of(credits: Option<RawCredits>) -> (Vec<CastMember>, Vec<PersonRef>) {
    let Some(c) = credits else {
        return (vec![], vec![]);
    };
    let cast = c
        .cast
        .into_iter()
        .take(15)
        .map(|m| CastMember {
            character: non_empty(m.character)
                .or_else(|| m.roles.into_iter().find_map(|r| non_empty(r.character))),
            id: m.id,
            name: m.name,
            profile_path: m.profile_path,
        })
        .collect();
    let directors = c
        .crew
        .into_iter()
        .filter(|m| m.job.as_deref() == Some("Director"))
        .map(|m| PersonRef {
            id: m.id,
            name: m.name,
        })
        .collect();
    (cast, directors)
}

/// Earliest regional release of the given TMDB release type (3 = theatrical, 4 = digital).
fn regional_release(
    releases: &Option<Page<RawCountryReleases>>,
    region: &str,
    kind: i64,
) -> Option<String> {
    releases
        .as_ref()?
        .results
        .iter()
        .find(|c| c.iso_3166_1 == region)?
        .release_dates
        .iter()
        .filter(|r| r.kind == kind)
        .filter_map(|r| r.release_date.get(..10).map(str::to_owned))
        .min()
}

pub fn parse_movie(body: &str, region: &str) -> Result<MediaDetails, ProviderError> {
    let m: RawMovie =
        serde_json::from_str(body).map_err(|e| ProviderError::Decode(e.to_string()))?;
    let (cast, directors) = cast_of(m.credits);
    let release_date = non_empty(m.release_date);
    Ok(MediaDetails {
        media_type: MediaType::Movie,
        tmdb_id: m.id,
        year: year_of(release_date.as_deref()),
        theatrical_date: regional_release(&m.release_dates, region, 3)
            .or_else(|| regional_release(&m.release_dates, region, 2)),
        digital_date: regional_release(&m.release_dates, region, 4),
        title: m.title,
        original_title: m.original_title,
        tagline: non_empty(m.tagline),
        overview: non_empty(m.overview),
        poster_path: m.poster_path,
        backdrop_path: m.backdrop_path,
        runtime_minutes: m.runtime.filter(|r| *r > 0),
        genres: m.genres,
        release_date,
        status: m.status,
        next_episode_date: None,
        next_episode_label: None,
        seasons: None,
        imdb_id: non_empty(m.imdb_id),
        directors,
        cast,
    })
}

pub fn parse_tv(body: &str) -> Result<MediaDetails, ProviderError> {
    let t: RawTv = serde_json::from_str(body).map_err(|e| ProviderError::Decode(e.to_string()))?;
    let (cast, _) = cast_of(t.aggregate_credits);
    let release_date = non_empty(t.first_air_date);
    let runtime = t
        .episode_run_time
        .first()
        .copied()
        .or_else(|| t.last_episode_to_air.as_ref().and_then(|e| e.runtime))
        .filter(|r| *r > 0);
    let (next_date, next_label) = match &t.next_episode_to_air {
        Some(e) => (
            e.air_date.clone().filter(|d| !d.is_empty()),
            match (e.season_number, e.episode_number) {
                (Some(s), Some(n)) => Some(format!("S{s:02}E{n:02}")),
                _ => None,
            },
        ),
        None => (None, None),
    };
    Ok(MediaDetails {
        media_type: MediaType::Tv,
        tmdb_id: t.id,
        year: year_of(release_date.as_deref()),
        title: t.name,
        original_title: t.original_name,
        tagline: non_empty(t.tagline),
        overview: non_empty(t.overview),
        poster_path: t.poster_path,
        backdrop_path: t.backdrop_path,
        runtime_minutes: runtime,
        genres: t.genres,
        release_date,
        theatrical_date: None,
        digital_date: None,
        status: t.status,
        next_episode_date: next_date,
        next_episode_label: next_label,
        seasons: t.number_of_seasons,
        imdb_id: t.external_ids.and_then(|e| non_empty(e.imdb_id)),
        directors: t
            .created_by
            .into_iter()
            .map(|c| PersonRef {
                id: c.id,
                name: c.name,
            })
            .collect(),
        cast,
    })
}

#[derive(Deserialize)]
struct RawPerson {
    id: i64,
    name: String,
    biography: Option<String>,
    birthday: Option<String>,
    deathday: Option<String>,
    place_of_birth: Option<String>,
    profile_path: Option<String>,
    known_for_department: Option<String>,
    imdb_id: Option<String>,
    combined_credits: Option<RawCombinedCredits>,
}

#[derive(Deserialize)]
struct RawCombinedCredits {
    #[serde(default)]
    cast: Vec<RawPersonCredit>,
    #[serde(default)]
    crew: Vec<RawPersonCredit>,
}

#[derive(Deserialize)]
struct RawPersonCredit {
    id: i64,
    media_type: Option<String>,
    title: Option<String>,
    name: Option<String>,
    release_date: Option<String>,
    first_air_date: Option<String>,
    poster_path: Option<String>,
    character: Option<String>,
    job: Option<String>,
    episode_count: Option<i64>,
    #[serde(default)]
    genre_ids: Vec<i64>,
    #[serde(default)]
    vote_count: i64,
    #[serde(default)]
    popularity: f64,
    #[serde(default)]
    adult: bool,
}

/// TV genres that are appearances rather than roles: News, Reality, Talk.
const TV_APPEARANCE_GENRES: [i64; 3] = [10763, 10764, 10767];

/// "Self", "Himself (archive footage)"…: the person appears as themselves.
fn plays_self(character: Option<&str>) -> bool {
    let c = character.unwrap_or_default().trim().to_lowercase();
    [
        "self",
        "himself",
        "herself",
        "themselves",
        "lui-même",
        "elle-même",
    ]
    .iter()
    .any(|p| c.starts_with(p))
}

fn crew_role(job: Option<&str>) -> Option<CreditRole> {
    match job? {
        "Director" => Some(CreditRole::Directing),
        "Creator" => Some(CreditRole::Creator),
        "Screenplay" | "Writer" | "Story" | "Teleplay" => Some(CreditRole::Writing),
        _ => None,
    }
}

/// Parse `person/{id}?append_to_response=combined_credits`. Credits are merged so each
/// title appears once per role, with its characters / jobs joined.
pub fn parse_person(body: &str) -> Result<PersonDetails, ProviderError> {
    let p: RawPerson =
        serde_json::from_str(body).map_err(|e| ProviderError::Decode(e.to_string()))?;
    let raw = p.combined_credits.unwrap_or(RawCombinedCredits {
        cast: vec![],
        crew: vec![],
    });
    let cast = raw.cast.into_iter().filter_map(|c| {
        let tv = c.media_type.as_deref() == Some("tv");
        let appearance = tv
            && (plays_self(c.character.as_deref())
                || c.genre_ids.iter().any(|g| TV_APPEARANCE_GENRES.contains(g)));
        (!appearance).then(|| {
            let detail = non_empty(c.character.clone());
            (c, CreditRole::Acting, detail)
        })
    });
    let crew = raw.crew.into_iter().filter_map(|c| {
        let role = crew_role(c.job.as_deref())?;
        let detail = non_empty(c.job.clone());
        Some((c, role, detail))
    });
    let mut credits: Vec<PersonCredit> = Vec::new();
    for (c, role, detail) in cast.chain(crew) {
        let media_type = match c.media_type.as_deref() {
            Some("movie") => MediaType::Movie,
            Some("tv") => MediaType::Tv,
            _ => continue,
        };
        if c.adult {
            continue;
        }
        if let Some(existing) = credits
            .iter_mut()
            .find(|e| e.media_type == media_type && e.tmdb_id == c.id && e.role == role)
        {
            if let Some(d) = detail {
                match &mut existing.detail {
                    Some(prev) if prev.split(" / ").any(|x| x == d) => {}
                    Some(prev) => {
                        prev.push_str(" / ");
                        prev.push_str(&d);
                    }
                    None => existing.detail = Some(d),
                }
            }
            continue;
        }
        let Some(title) = non_empty(c.title).or_else(|| non_empty(c.name)) else {
            continue;
        };
        let date = non_empty(c.release_date).or_else(|| non_empty(c.first_air_date));
        credits.push(PersonCredit {
            media_type,
            tmdb_id: c.id,
            title,
            year: year_of(date.as_deref()),
            date,
            poster_path: c.poster_path,
            role,
            detail,
            episode_count: c.episode_count.filter(|n| *n > 0),
            vote_count: c.vote_count,
            popularity: c.popularity,
        });
    }
    // The crew department already says what the job is: keep only distinctive details.
    for c in &mut credits {
        if matches!(c.role, CreditRole::Directing | CreditRole::Creator) {
            c.detail = None;
        }
    }
    Ok(PersonDetails {
        id: p.id,
        name: p.name,
        biography: non_empty(p.biography),
        biography_is_fallback: false,
        birthday: non_empty(p.birthday),
        deathday: non_empty(p.deathday),
        place_of_birth: non_empty(p.place_of_birth),
        profile_path: p.profile_path,
        known_for_department: non_empty(p.known_for_department),
        imdb_id: non_empty(p.imdb_id),
        credits,
    })
}

/// Parse a page of titles (people are dropped).
pub fn parse_search(
    body: &str,
    kind: Option<MediaType>,
) -> Result<Vec<SearchResult>, ProviderError> {
    Ok(parse_search_hits(body, kind)?.titles)
}

/// Parse a `search/multi` or `search/person` page into titles and people.
/// `kind` forces the media type of title results (`search/movie`, `search/tv`).
pub fn parse_search_hits(body: &str, kind: Option<MediaType>) -> Result<SearchHits, ProviderError> {
    let page: Page<RawSearch> =
        serde_json::from_str(body).map_err(|e| ProviderError::Decode(e.to_string()))?;
    let mut hits = SearchHits::default();
    for r in page.results {
        let media_type = match (kind, r.media_type.as_deref()) {
            (Some(k), _) => k,
            (None, Some("movie")) => MediaType::Movie,
            (None, Some("tv")) => MediaType::Tv,
            // `search/person` results carry no media_type.
            (None, Some("person") | None) => {
                if let Some(name) = non_empty(r.name) {
                    hits.people.push(PersonResult {
                        id: r.id,
                        name,
                        profile_path: r.profile_path,
                        known_for_department: non_empty(r.known_for_department),
                        known_for: r
                            .known_for
                            .into_iter()
                            .filter_map(|k| non_empty(k.title.or(k.name)))
                            .take(KNOWN_FOR_SHOWN)
                            .collect(),
                    });
                }
                continue;
            }
            _ => continue, // collections…
        };
        let date = r.release_date.or(r.first_air_date);
        let Some(title) = r.title.or(r.name) else {
            continue;
        };
        hits.titles.push(SearchResult {
            media_type,
            tmdb_id: r.id,
            title,
            year: year_of(date.as_deref()),
            poster_path: r.poster_path,
            backdrop_path: r.backdrop_path,
            overview: non_empty(r.overview),
        });
    }
    Ok(hits)
}

/// TV genres excluded from Discover lists: News, Reality, Talk.
const TV_EXCLUDED_GENRES: &str = "10763,10764,10767";

/// TMDB endpoint and query parameters for a catalog list, relative to `today`.
pub fn catalog_request(
    media_type: MediaType,
    catalog: Catalog,
    region: &str,
    today: time::Date,
) -> (String, Vec<(&'static str, String)>) {
    let kind = media_type.as_str();
    let movie = media_type == MediaType::Movie;
    let day = |offset: i64| format_date(today + time::Duration::days(offset));
    let discover = |extra: &[(&'static str, &str)]| {
        let mut p = vec![("include_adult", "false".to_owned())];
        if !movie {
            p.push(("without_genres", TV_EXCLUDED_GENRES.to_owned()));
        }
        p.extend(extra.iter().map(|(k, v)| (*k, (*v).to_owned())));
        (format!("discover/{kind}"), p)
    };
    let popular = ("sort_by", "popularity.desc");
    match catalog {
        Catalog::Trending => (format!("trending/{kind}/week"), vec![]),
        Catalog::Similar(id) => (format!("{kind}/{id}/recommendations"), vec![]),
        Catalog::TopRated => discover(&[
            ("vote_count.gte", if movie { "5000" } else { "2000" }),
            ("sort_by", "vote_average.desc"),
        ]),
        Catalog::NowPlaying if movie => discover(&[
            ("region", region),
            ("with_release_type", "2|3"),
            ("release_date.gte", &day(-42)),
            ("release_date.lte", &day(0)),
            popular,
        ]),
        Catalog::NowPlaying => discover(&[
            ("air_date.gte", &day(-7)),
            ("air_date.lte", &day(7)),
            popular,
        ]),
        Catalog::Upcoming if movie => discover(&[
            ("region", region),
            ("with_release_type", "2|3"),
            ("release_date.gte", &day(1)),
            ("release_date.lte", &day(90)),
            popular,
        ]),
        Catalog::Upcoming => discover(&[
            ("first_air_date.gte", &day(-90)),
            ("first_air_date.lte", &day(0)),
            ("vote_count.gte", "20"),
            popular,
        ]),
        // Recent, well rated, sorted by popularity: sorting by rating favors obscure titles.
        Catalog::Acclaimed if movie => discover(&[
            ("primary_release_date.gte", &day(-365)),
            ("primary_release_date.lte", &day(0)),
            ("vote_count.gte", "300"),
            ("vote_average.gte", "7.2"),
            popular,
        ]),
        Catalog::Acclaimed => discover(&[
            ("first_air_date.gte", &day(-730)),
            ("first_air_date.lte", &day(0)),
            ("vote_count.gte", "100"),
            ("vote_average.gte", "7.8"),
            popular,
        ]),
        Catalog::Genre(id) => discover(&[
            ("with_genres", &id.to_string()),
            ("vote_average.gte", "7"),
            ("vote_count.gte", if movie { "300" } else { "100" }),
            popular,
        ]),
    }
}

/// Accepts only TMDB-style file names, e.g. `abc123XYZ.jpg`.
pub fn valid_image_file(file: &str) -> bool {
    let Some((stem, ext)) = file.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && stem.len() <= 64
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        // Raster formats only: an SVG served from our origin could carry script.
        && matches!(ext, "jpg" | "jpeg" | "png" | "webp")
}

#[async_trait]
impl MetadataProvider for Tmdb {
    async fn search(
        &self,
        query: &str,
        scope: SearchScope,
        page: u32,
    ) -> Result<SearchHits, ProviderError> {
        let (path, kind) = match scope {
            SearchScope::All => ("search/multi", None),
            SearchScope::Media(MediaType::Movie) => ("search/movie", Some(MediaType::Movie)),
            SearchScope::Media(MediaType::Tv) => ("search/tv", Some(MediaType::Tv)),
            SearchScope::People => ("search/person", None),
        };
        let page = page.to_string();
        let q = query.trim().to_lowercase();
        let body = self
            .get_json(
                path,
                &[("query", &q), ("page", &page), ("include_adult", "false")],
                SEARCH_TTL,
            )
            .await?;
        parse_search_hits(&body, kind)
    }

    async fn details_with_ttl(
        &self,
        media_type: MediaType,
        tmdb_id: i64,
        ttl: i64,
    ) -> Result<MediaDetails, ProviderError> {
        match media_type {
            MediaType::Movie => {
                let body = self
                    .get_json(
                        &format!("movie/{tmdb_id}"),
                        &[("append_to_response", "credits,release_dates")],
                        ttl,
                    )
                    .await?;
                parse_movie(&body, &self.region)
            }
            MediaType::Tv => {
                let body = self
                    .get_json(
                        &format!("tv/{tmdb_id}"),
                        &[("append_to_response", "aggregate_credits,external_ids")],
                        ttl,
                    )
                    .await?;
                parse_tv(&body)
            }
        }
    }

    async fn person(&self, person_id: i64) -> Result<PersonDetails, ProviderError> {
        let path = format!("person/{person_id}");
        let body = self
            .get_json(
                &path,
                &[("append_to_response", "combined_credits")],
                TMDB_TTL,
            )
            .await?;
        let mut person = parse_person(&body)?;
        // Most biographies are only written in English: fall back to it.
        if person.biography.is_none() && !self.language.starts_with("en") {
            if let Ok(en) = self.get_json_in(&path, &[], TMDB_TTL, "en-US").await {
                if let Ok(en) = serde_json::from_str::<RawPerson>(&en) {
                    person.biography = non_empty(en.biography);
                    person.biography_is_fallback = person.biography.is_some();
                }
            }
        }
        Ok(person)
    }

    async fn genres(&self, media_type: MediaType) -> Result<Vec<Genre>, ProviderError> {
        let body = self
            .get_json(
                &format!("genre/{}/list", media_type.as_str()),
                &[],
                TMDB_TTL,
            )
            .await?;
        let list: GenreList =
            serde_json::from_str(&body).map_err(|e| ProviderError::Decode(e.to_string()))?;
        Ok(list.genres)
    }

    async fn catalog(
        &self,
        media_type: MediaType,
        catalog: Catalog,
        page: u32,
    ) -> Result<Vec<SearchResult>, ProviderError> {
        let (path, mut params) = catalog_request(media_type, catalog, &self.region, today());
        params.push(("page", page.clamp(1, 500).to_string()));
        let params: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let body = self.get_json(&path, &params, CATALOG_TTL).await?;
        Ok(parse_search(&body, Some(media_type))?
            .into_iter()
            .filter(|r| r.poster_path.is_some())
            .collect())
    }

    async fn image(&self, size: &str, file: &str) -> Result<(Vec<u8>, String), ProviderError> {
        if !IMAGE_SIZES.contains(&size) || !valid_image_file(file) {
            return Err(ProviderError::InvalidImage);
        }
        let url = self
            .image_base
            .join(&format!("{size}/{file}"))
            .map_err(|e| ProviderError::Decode(e.to_string()))?;
        let res = send_with_backoff(self.http.get(url)).await?;
        match res.status().as_u16() {
            200 => {
                let ct = res
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .filter(|ct| ct.starts_with("image/"))
                    .unwrap_or("image/jpeg")
                    .to_owned();
                Ok((res.bytes().await?.to_vec(), ct))
            }
            404 => Err(ProviderError::NotFound),
            s => Err(ProviderError::Status(s)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_names() {
        assert!(valid_image_file("kqjL17yufvn9OVLyXYpvtyrFfak.jpg"));
        assert!(!valid_image_file("../etc/passwd"));
        assert!(!valid_image_file("a/b.jpg"));
        assert!(!valid_image_file("x.exe"));
        assert!(!valid_image_file(".jpg"));
        assert!(!valid_image_file("logo.svg"));
    }

    #[test]
    fn catalog_requests() {
        let today = time::macros::date!(2026 - 12 - 13);
        let get =
            |p: &[(&str, String)], k: &str| p.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        let (path, _) = catalog_request(MediaType::Tv, Catalog::Trending, "FR", today);
        assert_eq!(path, "trending/tv/week");
        let (path, _) = catalog_request(MediaType::Movie, Catalog::Similar(949), "FR", today);
        assert_eq!(path, "movie/949/recommendations");

        let (path, p) = catalog_request(MediaType::Movie, Catalog::Upcoming, "FR", today);
        assert_eq!(path, "discover/movie");
        assert_eq!(get(&p, "region").as_deref(), Some("FR"));
        assert_eq!(get(&p, "release_date.gte").as_deref(), Some("2026-12-14"));
        assert_eq!(get(&p, "release_date.lte").as_deref(), Some("2027-03-13"));

        let (_, p) = catalog_request(MediaType::Tv, Catalog::Upcoming, "FR", today);
        assert_eq!(get(&p, "first_air_date.gte").as_deref(), Some("2026-09-14"));
        assert_eq!(
            get(&p, "without_genres").as_deref(),
            Some(TV_EXCLUDED_GENRES)
        );

        let (_, p) = catalog_request(MediaType::Movie, Catalog::Genre(28), "FR", today);
        assert_eq!(get(&p, "with_genres").as_deref(), Some("28"));
        assert_eq!(get(&p, "sort_by").as_deref(), Some("popularity.desc"));
        assert_eq!(get(&p, "include_adult").as_deref(), Some("false"));
        assert_eq!(
            get(&p, "without_genres"),
            None,
            "movies have no excluded genres"
        );
    }
}
