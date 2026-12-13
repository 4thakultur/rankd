// SPDX-License-Identifier: AGPL-3.0-only
//! Seerr (or Jellyseerr / Overseerr) client: lets Jellyfin-linked users request titles.
//!
//! Rankd holds the instance's API key and acts on behalf of the user with `X-API-User`,
//! so Seerr applies that user's own permissions, auto-approval and quotas. The Seerr user
//! is found by Jellyfin user ID; Rankd never falls back to Seerr's admin account.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use url::Url;

use super::http::send_with_backoff;
use super::{ProviderError, RequestError, RequestOutcome, RequestProvider, RequestStatus};
use crate::domain::MediaType;

/// How long the Jellyfin → Seerr user mapping is trusted.
const USERS_TTL: Duration = Duration::from_secs(15 * 60);
/// On a cache miss, refresh at most this often (a user without a Seerr account must not
/// trigger a full user listing on every page view).
const MISS_REFRESH_EVERY: Duration = Duration::from_secs(30);
const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 100;

#[derive(Default)]
struct UserCache {
    /// Normalized Jellyfin user ID → Seerr user ID.
    map: HashMap<String, i64>,
    fetched: Option<Instant>,
}

pub struct Seerr {
    http: reqwest::Client,
    /// Base URL Rankd calls (often an internal Docker address).
    base: Url,
    api_key: String,
    users: Mutex<UserCache>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserPage {
    #[serde(default)]
    results: Vec<SeerrUser>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeerrUser {
    id: i64,
    #[serde(default)]
    jellyfin_user_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaDetails {
    #[serde(default)]
    media_info: Option<MediaInfo>,
}

#[derive(Deserialize)]
struct MediaInfo {
    #[serde(default)]
    status: Option<i64>,
}

/// Jellyfin IDs are GUIDs, written with or without dashes depending on the client.
fn normalize_id(id: &str) -> String {
    id.chars()
        .filter(|c| *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

/// Seerr `MediaStatus`: 1 unknown, 2 pending, 3 processing, 4 partially available,
/// 5 available, 6 blocklisted, 7 deleted.
fn media_status(code: Option<i64>) -> RequestStatus {
    match code {
        Some(2) => RequestStatus::Pending,
        Some(3) => RequestStatus::Processing,
        Some(4) => RequestStatus::PartiallyAvailable,
        Some(5) => RequestStatus::Available,
        Some(6) => RequestStatus::Blocklisted,
        _ => RequestStatus::NotRequested,
    }
}

fn path_kind(kind: MediaType) -> &'static str {
    match kind {
        MediaType::Movie => "movie",
        MediaType::Tv => "tv",
    }
}

impl From<reqwest::Error> for RequestError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_connect() || e.is_timeout() {
            Self::Unreachable
        } else {
            Self::Unexpected(e.without_url().to_string())
        }
    }
}

impl From<ProviderError> for RequestError {
    fn from(e: ProviderError) -> Self {
        match e {
            ProviderError::Http(e) => e.into(),
            other => Self::Unexpected(other.to_string()),
        }
    }
}

impl Seerr {
    pub fn new(http: reqwest::Client, base: Url, api_key: String) -> Self {
        Self {
            http,
            base,
            api_key,
            users: Mutex::new(UserCache::default()),
        }
    }

    fn url(&self, path: &str) -> Result<Url, RequestError> {
        self.base
            .join("api/v1/")
            .and_then(|u| u.join(path))
            .map_err(|e| RequestError::Unexpected(e.to_string()))
    }

    /// A request authenticated with the API key, acting as `user` when given.
    fn get(&self, path: &str, user: Option<i64>) -> Result<reqwest::RequestBuilder, RequestError> {
        let mut req = self
            .http
            .get(self.url(path)?)
            .header("X-Api-Key", &self.api_key);
        if let Some(u) = user {
            req = req.header("X-API-User", u.to_string());
        }
        Ok(req)
    }

    async fn fetch_users(&self) -> Result<HashMap<String, i64>, RequestError> {
        let mut map = HashMap::new();
        for page in 0..MAX_PAGES {
            let req = self.get("user", None)?.query(&[
                ("take", PAGE_SIZE.to_string()),
                ("skip", (page * PAGE_SIZE).to_string()),
            ]);
            let res = send_with_backoff(req).await?;
            match res.status() {
                s if s.is_success() => {}
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    tracing::warn!("Seerr rejected the API key (check SEERR_API_KEY)");
                    return Err(RequestError::Unexpected("API key rejected".into()));
                }
                s => return Err(RequestError::Unexpected(format!("status {s}"))),
            }
            let page: UserPage = res
                .json()
                .await
                .map_err(|e| RequestError::Unexpected(e.without_url().to_string()))?;
            let n = page.results.len();
            for u in page.results {
                if let Some(jid) = u.jellyfin_user_id.filter(|j| !j.is_empty()) {
                    map.insert(normalize_id(&jid), u.id);
                }
            }
            if n < PAGE_SIZE {
                break;
            }
        }
        Ok(map)
    }

    /// The Seerr user ID of a Jellyfin user.
    async fn seerr_user(&self, jellyfin_user_id: &str) -> Result<i64, RequestError> {
        let key = normalize_id(jellyfin_user_id);
        let mut cache = self.users.lock().await;
        let age = cache.fetched.map(|t| t.elapsed());
        let fresh = age.is_some_and(|a| a < USERS_TTL);
        if fresh {
            if let Some(id) = cache.map.get(&key) {
                return Ok(*id);
            }
        }
        // Stale, or a miss that may be a newly imported account (but don't hammer Seerr).
        if !fresh || age.is_some_and(|a| a >= MISS_REFRESH_EVERY) {
            cache.map = self.fetch_users().await?;
            cache.fetched = Some(Instant::now());
        }
        cache
            .map
            .get(&key)
            .copied()
            .ok_or(RequestError::UnknownUser)
    }

    /// Forget the mapping, e.g. after Seerr rejected a mapped user.
    async fn invalidate(&self) {
        *self.users.lock().await = UserCache::default();
    }
}

/// Seerr error bodies look like `{"message": "Movie Quota exceeded."}`.
fn error_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

#[async_trait]
impl RequestProvider for Seerr {
    async fn status(
        &self,
        jellyfin_user_id: &str,
        media_type: MediaType,
        tmdb_id: i64,
    ) -> Result<RequestStatus, RequestError> {
        let user = self.seerr_user(jellyfin_user_id).await?;
        let req = self.get(&format!("{}/{tmdb_id}", path_kind(media_type)), Some(user))?;
        let res = send_with_backoff(req).await?;
        match res.status() {
            s if s.is_success() => {
                let d: MediaDetails = res
                    .json()
                    .await
                    .map_err(|e| RequestError::Unexpected(e.without_url().to_string()))?;
                Ok(media_status(d.media_info.and_then(|m| m.status)))
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                self.invalidate().await;
                Err(RequestError::Unexpected("Seerr rejected the user".into()))
            }
            s => Err(RequestError::Unexpected(format!("status {s}"))),
        }
    }

    async fn request(
        &self,
        jellyfin_user_id: &str,
        media_type: MediaType,
        tmdb_id: i64,
    ) -> Result<RequestOutcome, RequestError> {
        let user = self.seerr_user(jellyfin_user_id).await?;
        let mut body = json!({ "mediaType": path_kind(media_type), "mediaId": tmdb_id });
        if media_type == MediaType::Tv {
            body["seasons"] = json!("all");
        }
        // Sent once, no automatic retry: a retried POST could file the request twice.
        let res = self
            .http
            .post(self.url("request")?)
            .header("X-Api-Key", &self.api_key)
            .header("X-API-User", user.to_string())
            .json(&body)
            .send()
            .await?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        match status {
            StatusCode::CREATED | StatusCode::OK => {
                // `MediaRequestStatus`: 1 pending, 2 approved.
                let approved = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v.get("status").and_then(Value::as_i64))
                    == Some(2);
                Ok(RequestOutcome::Submitted { approved })
            }
            StatusCode::ACCEPTED => Ok(RequestOutcome::NothingLeft),
            StatusCode::CONFLICT => Ok(RequestOutcome::AlreadyRequested),
            StatusCode::FORBIDDEN => {
                let msg = error_message(&text).to_ascii_lowercase();
                if msg.contains("quota") {
                    Err(RequestError::QuotaExceeded)
                } else if msg.contains("blocklist") || msg.contains("blacklist") {
                    Err(RequestError::Blocklisted)
                } else {
                    Err(RequestError::NoPermission)
                }
            }
            StatusCode::UNAUTHORIZED => {
                self.invalidate().await;
                Err(RequestError::Unexpected("Seerr rejected the user".into()))
            }
            s => Err(RequestError::Unexpected(format!(
                "status {s}: {}",
                error_message(&text)
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_normalized() {
        assert_eq!(
            normalize_id("4A3B2C1D-0000-1111-2222-333344445555"),
            "4a3b2c1d000011112222333344445555"
        );
    }

    #[test]
    fn media_status_codes() {
        assert_eq!(media_status(None), RequestStatus::NotRequested);
        assert_eq!(media_status(Some(1)), RequestStatus::NotRequested);
        assert_eq!(media_status(Some(2)), RequestStatus::Pending);
        assert_eq!(media_status(Some(5)), RequestStatus::Available);
        assert_eq!(media_status(Some(7)), RequestStatus::NotRequested);
    }
}
