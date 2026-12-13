// SPDX-License-Identifier: AGPL-3.0-only
//! Health check, About page, poster proxy, 404.

use askama::Template;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::auth::session::Session;
use crate::error::{AppError, AppResult};
use crate::providers::tmdb::{valid_image_file, IMAGE_SIZES};
use crate::providers::ProviderError;
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::web::{render, Ctx};

pub async fn healthz(State(state): State<AppState>) -> Response {
    match sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(&state.db)
        .await
    {
        Ok(_) => (StatusCode::OK, "ok").into_response(),
        Err(e) => {
            tracing::error!(error = %e, "health check failed");
            (StatusCode::SERVICE_UNAVAILABLE, "db unavailable").into_response()
        }
    }
}

pub async fn not_found() -> Response {
    AppError::NotFound.into_response()
}

#[derive(Template)]
#[template(path = "about.html")]
struct AboutPage {
    ctx: Ctx,
    version: &'static str,
    mdblist: bool,
}

pub async fn about(State(state): State<AppState>, s: Session) -> AppResult<Response> {
    render(&AboutPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "profile"),
        version: env!("CARGO_PKG_VERSION"),
        mdblist: state.ratings.is_some(),
    })
}

/// Local poster proxy and cache: users' IP and referer never reach the TMDB CDN.
///
/// Signed-in users only: otherwise anyone could make the server download and store any TMDB
/// image until the disk fills up.
pub async fn image(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((size, file)): Path<(String, String)>,
) -> Response {
    if !IMAGE_SIZES.contains(&size.as_str()) || !valid_image_file(&file) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !crate::auth::session::is_signed_in(&state, &headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let dir = state.cfg.image_cache_dir().join(&size);
    let path = dir.join(&file);
    // The type comes from our own allowlist of raster formats, never from upstream.
    let content_type = image_content_type(&file);
    let cache_headers = [
        (header::CONTENT_TYPE, content_type),
        // `private`: a shared cache must not serve these to visitors without a session.
        (header::CACHE_CONTROL, "private, max-age=2592000, immutable"),
    ];
    if let Ok(bytes) = tokio::fs::read(&path).await {
        return (cache_headers, bytes).into_response();
    }
    match state.metadata.image(&size, &file).await {
        Ok((bytes, _upstream_type)) => {
            if let Err(e) = write_atomic(&dir, &path, &bytes).await {
                tracing::warn!(error = %e, "failed to cache image");
            }
            (cache_headers, bytes).into_response()
        }
        Err(ProviderError::NotFound | ProviderError::InvalidImage) => {
            StatusCode::NOT_FOUND.into_response()
        }
        Err(e) => {
            tracing::warn!(error = %e, "image fetch failed");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

fn image_content_type(file: &str) -> &'static str {
    match file.rsplit_once('.').map(|(_, e)| e) {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => "image/jpeg",
    }
}

async fn write_atomic(
    dir: &std::path::Path,
    path: &std::path::Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    tokio::fs::create_dir_all(dir).await?;
    let tmp = path.with_extension(format!("tmp{}", crate::crypto::random_token(4)));
    tokio::fs::write(&tmp, bytes).await?;
    tokio::fs::rename(&tmp, path).await
}
