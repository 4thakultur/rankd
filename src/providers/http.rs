// SPDX-License-Identifier: AGPL-3.0-only
//! Shared HTTP client and exponential backoff on 429 / 5xx.

use std::time::Duration;

use reqwest::{RequestBuilder, Response, StatusCode};

use super::ProviderError;

const MAX_RETRIES: u32 = 3;
const BASE_DELAY: Duration = Duration::from_millis(500);
const MAX_DELAY: Duration = Duration::from_secs(10);

pub fn client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .user_agent(concat!("Rankd/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(5))
        .build()
}

/// Send a request, retrying 429 and 5xx with exponential backoff (honoring `Retry-After`).
pub async fn send_with_backoff(req: RequestBuilder) -> Result<Response, ProviderError> {
    let mut attempt = 0;
    loop {
        let Some(this) = req.try_clone() else {
            return Ok(req.send().await?);
        };
        let res = this.send().await;
        let retryable = match &res {
            Ok(r) => r.status() == StatusCode::TOO_MANY_REQUESTS || r.status().is_server_error(),
            Err(e) => e.is_timeout() || e.is_connect(),
        };
        if !retryable || attempt >= MAX_RETRIES {
            return Ok(res?);
        }
        let retry_after = res
            .as_ref()
            .ok()
            .and_then(|r| r.headers().get(reqwest::header::RETRY_AFTER))
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_secs);
        let delay = retry_after
            .unwrap_or(BASE_DELAY * 2u32.pow(attempt))
            .min(MAX_DELAY);
        tracing::debug!(attempt, ?delay, "retrying external request");
        tokio::time::sleep(delay).await;
        attempt += 1;
    }
}
