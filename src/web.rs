// SPDX-License-Identifier: AGPL-3.0-only
//! Cross-cutting HTTP concerns: CSRF, security headers, htmx redirects, static assets, page context.

use std::sync::LazyLock;

use axum::body::{to_bytes, Body};
use axum::extract::{Path, Request};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Response};
use rust_embed::RustEmbed;
use sha2::{Digest, Sha256};

use crate::auth::session::{Session, SessionUser};
use crate::crypto::ct_eq;
use crate::error::AppError;

const MAX_FORM_BYTES: usize = 256 * 1024;

#[derive(RustEmbed)]
#[folder = "static/"]
pub struct Assets;

/// Short hash of all embedded assets, appended as `?v=` for cache busting.
pub static ASSET_VERSION: LazyLock<String> = LazyLock::new(|| {
    let mut h = Sha256::new();
    let mut names: Vec<_> = Assets::iter().collect();
    names.sort();
    for name in names {
        if let Some(f) = Assets::get(&name) {
            h.update(name.as_bytes());
            h.update(f.metadata.sha256_hash());
        }
    }
    hex::encode(&h.finalize()[..6])
});

pub async fn static_file(Path(path): Path<String>) -> Response {
    let Some(file) = Assets::get(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    (
        [
            (header::CONTENT_TYPE, mime.as_ref().to_owned()),
            (
                header::CACHE_CONTROL,
                "public, max-age=31536000, immutable".to_owned(),
            ),
        ],
        file.data.into_owned(),
    )
        .into_response()
}

pub async fn manifest() -> Response {
    match Assets::get("manifest.webmanifest") {
        Some(f) => (
            [
                (header::CONTENT_TYPE, "application/manifest+json"),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            f.data.into_owned(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub fn is_htmx(headers: &HeaderMap) -> bool {
    headers.get("hx-request").is_some()
}

/// True for htmx requests that swap a fragment (not boosted full-page navigations).
pub fn is_fragment_request(headers: &HeaderMap) -> bool {
    is_htmx(headers) && headers.get("hx-boosted").is_none()
}

/// CSRF protection for every state-changing request.
/// The token comes from the `X-CSRF-Token` header (htmx, via `hx-headers`)
/// or a `csrf_token` form field (plain forms without JS).
pub async fn csrf_layer(req: Request, next: Next) -> Response {
    if matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) {
        return next.run(req).await;
    }
    let Some(expected) = req
        .extensions()
        .get::<Session>()
        .map(|s| s.csrf_token.clone())
    else {
        return AppError::Forbidden.into_response();
    };
    let header_token = req
        .headers()
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if let Some(t) = header_token {
        return if ct_eq(&t, &expected) {
            next.run(req).await
        } else {
            csrf_failure()
        };
    }
    let is_form = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/x-www-form-urlencoded"));
    if !is_form {
        return csrf_failure();
    }
    let (parts, body) = req.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_FORM_BYTES).await else {
        return AppError::BadRequest("form too large".into()).into_response();
    };
    let token = url::form_urlencoded::parse(&bytes)
        .find(|(k, _)| k == "csrf_token")
        .map(|(_, v)| v.into_owned());
    match token {
        Some(t) if ct_eq(&t, &expected) => {
            next.run(Request::from_parts(parts, Body::from(bytes)))
                .await
        }
        _ => csrf_failure(),
    }
}

fn csrf_failure() -> Response {
    tracing::info!("CSRF token mismatch");
    AppError::Forbidden.into_response()
}

/// For htmx fragment requests, turn redirects into `HX-Redirect` so htmx navigates the
/// whole page instead of swapping the target page into a fragment.
pub async fn htmx_redirect_layer(req: Request, next: Next) -> Response {
    let fragment = is_fragment_request(req.headers());
    let res = next.run(req).await;
    if fragment && res.status().is_redirection() {
        if let Some(loc) = res.headers().get(header::LOCATION).cloned() {
            return (
                StatusCode::OK,
                [(HeaderName::from_static("hx-redirect"), loc)],
            )
                .into_response();
        }
    }
    res
}

/// Security headers on every response.
pub async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    let set = |h: &mut HeaderMap, k: &'static str, v: &'static str| {
        h.entry(HeaderName::from_static(k))
            .or_insert(HeaderValue::from_static(v));
    };
    set(
        h,
        "content-security-policy",
        "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
         font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'self'; \
         form-action 'self'; frame-ancestors 'none'; manifest-src 'self'",
    );
    set(h, "x-content-type-options", "nosniff");
    set(h, "referrer-policy", "same-origin");
    set(h, "x-frame-options", "DENY");
    set(
        h,
        "permissions-policy",
        "camera=(), microphone=(), geolocation=(), payment=(), usb=(), interest-cohort=()",
    );
    set(h, "cross-origin-opener-policy", "same-origin");
    let is_html = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("text/html"));
    if is_html {
        set(h, "cache-control", "private, no-cache");
    }
    // htmx: vary on its headers so cached partials and full pages don't mix.
    h.append(header::VARY, HeaderValue::from_static("HX-Request"));
    res
}

/// Common data for every page template.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub user: Option<SessionUser>,
    pub csrf: String,
    pub tab: &'static str,
    pub source_url: String,
    pub v: &'static str,
}

impl Ctx {
    pub fn new(session: &Session, source_url: &str, tab: &'static str) -> Self {
        Self {
            user: session.user.clone(),
            csrf: session.csrf_token.clone(),
            tab,
            source_url: source_url.to_owned(),
            v: ASSET_VERSION.as_str(),
        }
    }

    pub fn is_admin(&self) -> bool {
        self.user.as_ref().is_some_and(SessionUser::is_admin)
    }

    /// JSON for `hx-headers` on `<body>`.
    pub fn hx_headers(&self) -> String {
        serde_json::json!({ "X-CSRF-Token": self.csrf }).to_string()
    }
}

/// Render an askama template to an HTML response.
pub fn render<T: askama::Template>(t: &T) -> Result<Response, AppError> {
    Ok(Html(t.render()?).into_response())
}
