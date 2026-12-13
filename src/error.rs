// SPDX-License-Identifier: AGPL-3.0-only

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};

use crate::providers::ProviderError;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("not found")]
    NotFound,
    #[error("authentication required")]
    Unauthorized,
    #[error("forbidden")]
    Forbidden,
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("too many attempts")]
    RateLimited(u64),
    #[error("redirect to {0}")]
    Redirect(String),
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("template error: {0}")]
    Template(#[from] askama::Error),
    #[error("provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("crypto error: {0}")]
    Crypto(#[from] crate::crypto::CryptoError),
    #[error("{0}")]
    Internal(String),
}

impl From<crate::auth::password::HashError> for AppError {
    fn from(e: crate::auth::password::HashError) -> Self {
        Self::Internal(e.to_string())
    }
}

impl From<crate::auth::totp::TotpError> for AppError {
    fn from(e: crate::auth::totp::TotpError) -> Self {
        Self::Internal(e.to_string())
    }
}

pub type AppResult<T> = Result<T, AppError>;

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let t = crate::i18n::t;
        match self {
            Self::Unauthorized => Redirect::to("/login").into_response(),
            Self::Redirect(to) => Redirect::to(&to).into_response(),
            Self::NotFound => error_page(StatusCode::NOT_FOUND, t("error.not_found")),
            Self::Forbidden => error_page(StatusCode::FORBIDDEN, t("error.forbidden")),
            Self::BadRequest(msg) => {
                tracing::debug!(%msg, "bad request");
                error_page(StatusCode::BAD_REQUEST, t("error.bad_request"))
            }
            Self::RateLimited(secs) => {
                let mut r = error_page(StatusCode::TOO_MANY_REQUESTS, t("error.rate_limited"));
                if let Ok(v) = secs.to_string().parse() {
                    r.headers_mut().insert(header::RETRY_AFTER, v);
                }
                r
            }
            Self::Provider(e) => {
                tracing::warn!(error = %e, "provider error");
                error_page(StatusCode::BAD_GATEWAY, t("error.provider"))
            }
            other => {
                tracing::error!(error = %other, "internal error");
                error_page(StatusCode::INTERNAL_SERVER_ERROR, t("error.internal"))
            }
        }
    }
}

/// Minimal standalone error page (no template, so it can never fail itself).
fn error_page(status: StatusCode, message: &str) -> Response {
    let body = format!(
        "<!doctype html><html lang=\"fr\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\
         <link rel=\"stylesheet\" href=\"/static/css/app.css\"><title>Rankd</title></head>\
         <body><main class=\"page error-page\"><h1 class=\"large-title\">{}</h1><p>{}</p>\
         <p><a class=\"btn btn-primary\" href=\"/\">{}</a></p></main></body></html>",
        status.as_u16(),
        crate::util::escape_html(message),
        crate::util::escape_html(crate::i18n::t("error.back_home")),
    );
    (
        status,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response()
}
