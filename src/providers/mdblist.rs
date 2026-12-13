// SPDX-License-Identifier: AGPL-3.0-only
//! MDBList: IMDb, Rotten Tomatoes Tomatometer and Popcornmeter ratings, by TMDB ID.
//! Budget and caching live in `crate::ratings`; this client only performs one request.

use async_trait::async_trait;
use serde::Deserialize;
use url::Url;

use super::http::send_with_backoff;
use super::{ExternalRatings, ProviderError, RatingsProvider};
use crate::domain::MediaType;

pub struct MdbList {
    http: reqwest::Client,
    api_key: String,
    base: Url,
}

impl MdbList {
    pub fn new(http: reqwest::Client, api_key: String, base: Url) -> Self {
        Self {
            http,
            api_key,
            base,
        }
    }
}

#[derive(Deserialize)]
struct Raw {
    #[serde(default)]
    ratings: Vec<RawRating>,
}

#[derive(Deserialize)]
struct RawRating {
    source: String,
    value: Option<f64>,
    votes: Option<f64>,
}

pub fn parse(body: &str) -> Result<ExternalRatings, ProviderError> {
    let raw: Raw = serde_json::from_str(body).map_err(|e| ProviderError::Decode(e.to_string()))?;
    let mut out = ExternalRatings::default();
    for r in raw.ratings {
        let Some(v) = r.value.filter(|v| v.is_finite() && *v > 0.0) else {
            continue;
        };
        match r.source.as_str() {
            "imdb" => {
                out.imdb = Some((v * 10.0).round() as i64);
                out.imdb_votes = r.votes.map(|v| v as i64);
            }
            "tomatoes" => out.tomatometer = Some(v.round() as i64),
            "popcorn" | "tomatoesaudience" => out.popcornmeter = Some(v.round() as i64),
            _ => {}
        }
    }
    Ok(out)
}

#[async_trait]
impl RatingsProvider for MdbList {
    async fn ratings(
        &self,
        media_type: MediaType,
        tmdb_id: i64,
    ) -> Result<ExternalRatings, ProviderError> {
        let kind = match media_type {
            MediaType::Movie => "movie",
            MediaType::Tv => "show",
        };
        let url = self
            .base
            .join(&format!("tmdb/{kind}/{tmdb_id}"))
            .map_err(|e| ProviderError::Decode(e.to_string()))?;
        let req = self
            .http
            .get(url)
            .query(&[("apikey", self.api_key.as_str())]);
        let res = send_with_backoff(req).await?;
        match res.status().as_u16() {
            200 => parse(&res.text().await?),
            404 => Err(ProviderError::NotFound),
            429 => Err(ProviderError::QuotaExhausted),
            s => Err(ProviderError::Status(s)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ratings() {
        let body = r#"{"title":"X","ratings":[
            {"source":"imdb","value":7.8,"score":78,"votes":123456},
            {"source":"tomatoes","value":91,"score":91,"votes":200},
            {"source":"popcorn","value":85,"score":85,"votes":5000},
            {"source":"metacritic","value":null,"score":null,"votes":null}]}"#;
        let r = parse(body).unwrap();
        assert_eq!(r.imdb, Some(78));
        assert_eq!(r.imdb_votes, Some(123456));
        assert_eq!(r.tomatometer, Some(91));
        assert_eq!(r.popcornmeter, Some(85));
        assert_eq!(
            parse(r#"{"ratings":[]}"#).unwrap(),
            ExternalRatings::default()
        );
    }
}
