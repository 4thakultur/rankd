// SPDX-License-Identifier: AGPL-3.0-only
//! Regression tests for the security hardening: setup code, stateless anonymous sessions,
//! private poster proxy, single-use invitations, re-authentication before setting a password.

mod common;

use axum::http::StatusCode;
use common::{extract, TestApp};

const PW: &str = "correct-horse-battery";

async fn session_rows(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

async fn user_count(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn setup_requires_the_logged_code() {
    let mut app = TestApp::new(&[]).await;
    let fields = |token: &'static str| {
        [
            ("token", token),
            ("username", "mallory"),
            ("display_name", "m"),
            ("password", PW),
            ("password_confirm", PW),
        ]
    };
    let r = app.post("/setup", &fields("")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body.contains("Code d’installation invalide"),
        "{}",
        r.body
    );
    let r = app.post("/setup", &fields("wrong-code")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(user_count(&app).await, 0);

    // The link from the logs pre-fills the code.
    let token = app.setup_token();
    let page = app.get(&format!("/setup?token={token}")).await.body;
    assert!(page.contains(&format!("value=\"{token}\"")));

    app.setup_admin("admin", PW).await;
    assert_eq!(user_count(&app).await, 1);
    assert!(app.state.setup_token().is_none(), "code is single use");
}

#[tokio::test]
async fn anonymous_visitors_store_nothing() {
    let mut app = TestApp::new(&[]).await;
    app.setup_admin("admin", PW).await;
    app.post("/logout", &[]).await;
    assert_eq!(session_rows(&app).await, 0);

    // Cookie-less scanners: no row per request.
    for _ in 0..5 {
        app.cookies.clear();
        app.get("/login").await;
    }
    // A forged or expired cookie is treated as anonymous, still without a row.
    app.cookies.insert("rankd_session".into(), "forged".into());
    app.get("/login").await;
    assert_eq!(session_rows(&app).await, 0);

    // Anonymous CSRF still works (derived from the cookie), and a wrong token still fails.
    let r = app
        .post("/login", &[("username", "admin"), ("password", "nope")])
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = app
        .post_raw(
            "/login",
            &[
                ("csrf_token", "forged"),
                ("username", "admin"),
                ("password", PW),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let r = app
        .post("/login", &[("username", "admin"), ("password", PW)])
        .await;
    assert_eq!(r.location.as_deref(), Some("/"));
    assert_eq!(session_rows(&app).await, 1);
}

#[tokio::test]
async fn poster_proxy_is_for_signed_in_users() {
    let mut app = TestApp::new(&[]).await;
    let r = app.get("/media/w342/abc.jpg").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    app.setup_admin("admin", PW).await;
    // Signed in: the request goes through (TMDB is unreachable in tests, hence 502).
    let r = app.get("/media/w342/abc.jpg").await;
    assert_ne!(r.status, StatusCode::FORBIDDEN);
    // SVG is never proxied.
    let r = app.get("/media/w342/logo.svg").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn invitations_are_single_use() {
    let mut app = TestApp::new(&[]).await;
    app.setup_admin("admin", PW).await;
    let r = app.post("/admin/invitations", &[("role", "user")]).await;
    let token = extract(&r.body, "signup?invite=", "\"")
        .expect("invite link")
        .to_owned();
    app.post("/logout", &[]).await;

    let signup = |name: &'static str| {
        [
            ("invite", token.clone()),
            ("username", name.to_owned()),
            ("display_name", name.to_owned()),
            ("password", PW.to_owned()),
            ("password_confirm", PW.to_owned()),
        ]
    };
    let f = signup("alice");
    let f: Vec<(&str, &str)> = f.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let r = app.post("/signup", &f).await;
    assert_eq!(r.location.as_deref(), Some("/"), "{}", r.body);
    app.post("/logout", &[]).await;

    let f = signup("bob");
    let f: Vec<(&str, &str)> = f.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let r = app.post("/signup", &f).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(user_count(&app).await, 2);
}

#[tokio::test]
async fn first_password_on_passwordless_account_needs_fresh_sign_in() {
    let mut app = TestApp::new(&[]).await;
    app.setup_admin("admin", PW).await;
    // Simulate a Jellyfin-only account signed in long ago (e.g. a stolen cookie).
    sqlx::query("UPDATE users SET password_hash = NULL")
        .execute(&app.state.db)
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET created_at = created_at - 3600")
        .execute(&app.state.db)
        .await
        .unwrap();
    let new_pw = [
        ("new", "another-long-pass"),
        ("confirm", "another-long-pass"),
    ];
    let r = app.post("/settings/security/password", &new_pw).await;
    assert!(r.body.contains("reconnectez-vous"), "{}", r.body);
    let has_pw: bool =
        sqlx::query_scalar("SELECT password_hash IS NOT NULL FROM users WHERE username = 'admin'")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert!(!has_pw);

    // Right after signing in, it is allowed.
    sqlx::query("UPDATE sessions SET created_at = created_at + 3600")
        .execute(&app.state.db)
        .await
        .unwrap();
    let r = app.post("/settings/security/password", &new_pw).await;
    assert_eq!(
        r.location.as_deref(),
        Some("/settings/security?notice=password"),
        "{}",
        r.body
    );
}
