// SPDX-License-Identifier: AGPL-3.0-only
//! External data sources behind traits, so each one can be replaced or disabled.

pub mod http;
pub mod jellyfin;
pub mod mdblist;
pub mod seerr;
pub mod tmdb;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::domain::media::Genre;
use crate::domain::MediaType;

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("http error: {0}")]
    Http(reqwest::Error),
    #[error("unexpected status {0}")]
    Status(u16),
    #[error("not found")]
    NotFound,
    #[error("invalid response: {0}")]
    Decode(String),
    #[error("cache error: {0}")]
    Cache(#[from] sqlx::Error),
    #[error("daily quota exhausted")]
    QuotaExhausted,
    #[error("invalid image path")]
    InvalidImage,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<reqwest::Error> for ProviderError {
    /// Drop the URL: it can carry API keys (`api_key=`, `apikey=`) that must never be logged.
    fn from(e: reqwest::Error) -> Self {
        Self::Http(e.without_url())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchResult {
    pub media_type: MediaType,
    pub tmdb_id: i64,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    #[serde(default)]
    pub backdrop_path: Option<String>,
    pub overview: Option<String>,
}

/// A person (actor, director…) matching a search.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersonResult {
    pub id: i64,
    pub name: String,
    pub profile_path: Option<String>,
    /// TMDB department: "Acting", "Directing", "Writing"…
    pub known_for_department: Option<String>,
    /// A few titles the person is known for, most notable first.
    pub known_for: Vec<String>,
}

/// What to search for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    /// Movies, shows and people.
    All,
    Media(MediaType),
    People,
}

/// Search results, titles and people kept apart (TMDB order preserved in each).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchHits {
    pub titles: Vec<SearchResult>,
    pub people: Vec<PersonResult>,
}

/// Curated catalog lists shown on the Discover page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Catalog {
    /// Most popular this week.
    Trending,
    /// Movies: recently released in theaters in the configured region. Shows: on the air.
    NowPlaying,
    /// Movies: upcoming regional releases. Shows: series that premiered recently.
    Upcoming,
    /// Recent titles (movies released, shows aired in the last year) with high ratings.
    Acclaimed,
    /// All-time best rated.
    TopRated,
    /// Currently popular and well rated titles of a genre.
    Genre(i64),
    /// Titles recommended from a given title.
    Similar(i64),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CastMember {
    /// TMDB person id (links to the person page).
    pub id: Option<i64>,
    pub name: String,
    pub character: Option<String>,
    pub profile_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaDetails {
    pub media_type: MediaType,
    pub tmdb_id: i64,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i64>,
    pub tagline: Option<String>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub runtime_minutes: Option<i64>,
    pub genres: Vec<Genre>,
    pub release_date: Option<String>,
    pub theatrical_date: Option<String>,
    pub digital_date: Option<String>,
    pub status: Option<String>,
    pub next_episode_date: Option<String>,
    pub next_episode_label: Option<String>,
    pub seasons: Option<i64>,
    pub imdb_id: Option<String>,
    /// Movies: directors. Shows: creators.
    pub directors: Vec<PersonRef>,
    pub cast: Vec<CastMember>,
}

/// A person named in a title's credits.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersonRef {
    pub id: Option<i64>,
    pub name: String,
}

/// What a person did on a title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CreditRole {
    Acting,
    Directing,
    Creator,
    Writing,
}

impl CreditRole {
    pub const ALL: [CreditRole; 4] = [Self::Acting, Self::Directing, Self::Creator, Self::Writing];

    /// Matching TMDB `known_for_department`, to list a person's main craft first.
    pub fn department(self) -> &'static str {
        match self {
            Self::Acting => "Acting",
            Self::Directing => "Directing",
            Self::Creator | Self::Writing => "Writing",
        }
    }
}

/// One title in a person's filmography (one entry per title and role).
#[derive(Debug, Clone, PartialEq)]
pub struct PersonCredit {
    pub media_type: MediaType,
    pub tmdb_id: i64,
    pub title: String,
    pub year: Option<i64>,
    /// First release / air date, `YYYY-MM-DD`.
    pub date: Option<String>,
    pub poster_path: Option<String>,
    pub role: CreditRole,
    /// Characters played (acting) or jobs (crew), already deduplicated.
    pub detail: Option<String>,
    pub episode_count: Option<i64>,
    pub vote_count: i64,
    pub popularity: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PersonDetails {
    pub id: i64,
    pub name: String,
    pub biography: Option<String>,
    /// True when the biography is the English fallback (no translation on TMDB).
    pub biography_is_fallback: bool,
    pub birthday: Option<String>,
    pub deathday: Option<String>,
    pub place_of_birth: Option<String>,
    pub profile_path: Option<String>,
    pub known_for_department: Option<String>,
    pub imdb_id: Option<String>,
    pub credits: Vec<PersonCredit>,
}

#[async_trait]
pub trait MetadataProvider: Send + Sync {
    async fn search(
        &self,
        query: &str,
        scope: SearchScope,
        page: u32,
    ) -> Result<SearchHits, ProviderError>;
    async fn details(
        &self,
        media_type: MediaType,
        tmdb_id: i64,
    ) -> Result<MediaDetails, ProviderError> {
        self.details_with_ttl(media_type, tmdb_id, crate::cache::TMDB_TTL)
            .await
    }
    /// Details, re-fetched if the cached copy is older than `ttl` seconds.
    async fn details_with_ttl(
        &self,
        media_type: MediaType,
        tmdb_id: i64,
        ttl: i64,
    ) -> Result<MediaDetails, ProviderError>;
    /// A person (actor, director…) with their combined movie and TV credits.
    async fn person(&self, person_id: i64) -> Result<PersonDetails, ProviderError>;
    async fn genres(&self, media_type: MediaType) -> Result<Vec<Genre>, ProviderError>;
    /// One page (1-based) of a curated catalog list.
    async fn catalog(
        &self,
        media_type: MediaType,
        catalog: Catalog,
        page: u32,
    ) -> Result<Vec<SearchResult>, ProviderError>;
    /// Raw image bytes and content type for a TMDB image path.
    async fn image(&self, size: &str, file: &str) -> Result<(Vec<u8>, String), ProviderError>;
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalRatings {
    /// IMDb rating x10 (78 = 7.8).
    pub imdb: Option<i64>,
    pub imdb_votes: Option<i64>,
    /// Rotten Tomatoes Tomatometer, percent.
    pub tomatometer: Option<i64>,
    /// Rotten Tomatoes Popcornmeter (audience score), percent.
    pub popcornmeter: Option<i64>,
}

#[async_trait]
pub trait RatingsProvider: Send + Sync {
    async fn ratings(
        &self,
        media_type: MediaType,
        tmdb_id: i64,
    ) -> Result<ExternalRatings, ProviderError>;
}

/// Where a title stands on the media request service (Seerr).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestStatus {
    /// Nobody asked for it yet (or it was removed from the library): it can be requested.
    NotRequested,
    /// Requested, waiting for an admin's approval.
    Pending,
    /// Approved, being downloaded.
    Processing,
    /// Shows: some seasons are in the library, the rest can be requested.
    PartiallyAvailable,
    Available,
    /// The server admin blocked this title.
    Blocklisted,
}

/// Result of a successful request call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestOutcome {
    /// Created. `approved` is true when the user's permissions auto-approve it.
    Submitted { approved: bool },
    /// Someone already asked for it.
    AlreadyRequested,
    /// Shows: every season is already requested or available.
    NothingLeft,
}

#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    /// The Jellyfin account has no matching account on the request service yet.
    #[error("no matching account on the request service")]
    UnknownUser,
    #[error("request service unreachable")]
    Unreachable,
    #[error("not allowed to request this kind of media")]
    NoPermission,
    #[error("request quota exceeded")]
    QuotaExceeded,
    #[error("title is blocklisted")]
    Blocklisted,
    #[error("unexpected response: {0}")]
    Unexpected(String),
}

/// A media request service (Seerr, Jellyseerr, Overseerr), acting on behalf of the user
/// identified by their Jellyfin account. The service enforces its own permissions and quotas.
#[async_trait]
pub trait RequestProvider: Send + Sync {
    async fn status(
        &self,
        jellyfin_user_id: &str,
        media_type: MediaType,
        tmdb_id: i64,
    ) -> Result<RequestStatus, RequestError>;
    /// Request the title (shows: every season not requested yet).
    async fn request(
        &self,
        jellyfin_user_id: &str,
        media_type: MediaType,
        tmdb_id: i64,
    ) -> Result<RequestOutcome, RequestError>;
}
