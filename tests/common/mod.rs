// SPDX-License-Identifier: AGPL-3.0-only
//! Test harness: an in-process app with a temp database, mocked providers and a cookie jar.
#![allow(dead_code)]

use std::collections::HashMap;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use rankd::config::Config;
use rankd::state::AppState;
use tower::ServiceExt;

pub struct TestApp {
    pub router: Router,
    pub state: AppState,
    pub cookies: HashMap<String, String>,
    pub _dir: TempDir,
}

pub struct TempDir(pub std::path::PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Res {
    pub status: StatusCode,
    pub location: Option<String>,
    pub headers: axum::http::HeaderMap,
    pub body: String,
}

impl TestApp {
    /// `extra` overrides env-style settings (e.g. `JELLYFIN_URL`, `TMDB_BASE_URL`).
    pub async fn new(extra: &[(&str, String)]) -> Self {
        let dir = std::env::temp_dir().join(format!("rankd-it-{}", rankd::crypto::random_token(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let mut env: HashMap<String, String> = HashMap::from([
            (
                "RANKD_SECRET_KEY".into(),
                "test-secret-key-that-is-long-enough-123456".into(),
            ),
            ("TMDB_API_KEY".into(), "test".into()),
            ("TMDB_BASE_URL".into(), "http://127.0.0.1:9/".into()),
            (
                "DATABASE_URL".into(),
                format!("sqlite://{}/rankd.db", dir.display()),
            ),
            ("DATA_DIR".into(), dir.display().to_string()),
            ("COOKIE_SECURE".into(), "false".into()),
            ("BACKUP_SCHEDULE".into(), "off".into()),
        ]);
        for (k, v) in extra {
            env.insert((*k).to_owned(), v.clone());
        }
        let cfg = Config::from_lookup(|k| env.get(k).cloned()).unwrap();
        let state = rankd::build_state(cfg).await.unwrap();
        Self {
            router: rankd::routes::router(state.clone()),
            state,
            cookies: HashMap::new(),
            _dir: TempDir(dir),
        }
    }

    fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    async fn send(&mut self, req: Request<Body>) -> Res {
        let res = self.router.clone().oneshot(req).await.unwrap();
        for c in res.headers().get_all(header::SET_COOKIE) {
            let c = c.to_str().unwrap();
            let (kv, attrs) = c.split_once(';').unwrap_or((c, ""));
            let (k, v) = kv.split_once('=').unwrap();
            if attrs.contains("Max-Age=0") {
                self.cookies.remove(k);
            } else {
                self.cookies.insert(k.to_owned(), v.to_owned());
            }
        }
        let status = res.status();
        let headers = res.headers().clone();
        let location = headers
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_owned());
        let body = String::from_utf8_lossy(&res.into_body().collect().await.unwrap().to_bytes())
            .into_owned();
        Res {
            status,
            location,
            headers,
            body,
        }
    }

    pub async fn get(&mut self, path: &str) -> Res {
        let req = Request::get(path)
            .header(header::COOKIE, self.cookie_header())
            .body(Body::empty())
            .unwrap();
        self.send(req).await
    }

    pub async fn get_htmx(&mut self, path: &str) -> Res {
        let req = Request::get(path)
            .header(header::COOKIE, self.cookie_header())
            .header("hx-request", "true")
            .body(Body::empty())
            .unwrap();
        self.send(req).await
    }

    /// POST a form, adding the CSRF token of the current session.
    pub async fn post(&mut self, path: &str, fields: &[(&str, &str)]) -> Res {
        let csrf = self.csrf().await;
        let mut all: Vec<(&str, &str)> = vec![("csrf_token", csrf.as_str())];
        all.extend_from_slice(fields);
        self.post_raw(path, &all).await
    }

    /// POST like htmx does: CSRF token in the `X-CSRF-Token` header (taken from the page).
    pub async fn post_htmx(
        &mut self,
        path: &str,
        csrf_header: &str,
        fields: &[(&str, &str)],
    ) -> Res {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        let req = Request::post(path)
            .header(header::COOKIE, self.cookie_header())
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("hx-request", "true")
            .header("x-csrf-token", csrf_header)
            .body(Body::from(body))
            .unwrap();
        self.send(req).await
    }

    pub async fn post_raw(&mut self, path: &str, fields: &[(&str, &str)]) -> Res {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        let req = Request::post(path)
            .header(header::COOKIE, self.cookie_header())
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap();
        self.send(req).await
    }

    /// The current session's CSRF token (from the database, or derived for anonymous visitors).
    pub async fn csrf(&mut self) -> String {
        if !self.cookies.contains_key("rankd_session") {
            self.get("/login").await;
        }
        let token = self.cookies["rankd_session"].clone();
        rankd::auth::session::csrf_for_token(&self.state, &token)
            .await
            .unwrap()
    }

    /// The one-time setup code printed at startup.
    pub fn setup_token(&self) -> String {
        self.state.setup_token().expect("instance already set up")
    }

    /// Create the first admin through the setup screen.
    pub async fn setup_admin(&mut self, username: &str, password: &str) {
        let token = self.setup_token();
        let r = self
            .post(
                "/setup",
                &[
                    ("token", token.as_str()),
                    ("username", username),
                    ("display_name", username),
                    ("password", password),
                    ("password_confirm", password),
                ],
            )
            .await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    }
}

/// Current TOTP code for a base32 secret, `offset` steps from now.
pub fn totp_code(secret_b32: &str, offset: i64) -> String {
    let secret = totp_rs::Secret::try_from_base32(secret_b32).unwrap();
    let totp = totp_rs::Builder::new()
        .with_secret(secret)
        .build_noncompliant();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    totp.generate((now + offset * 30) as u64).to_string()
}

pub fn extract<'a>(body: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let i = body.find(start)? + start.len();
    let j = body[i..].find(end)? + i;
    Some(&body[i..j])
}
