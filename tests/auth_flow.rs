// SPDX-License-Identifier: AGPL-3.0-only
//! Route-level authentication flows: setup, local login, TOTP, recovery codes, CSRF, lockout.

mod common;

use axum::http::StatusCode;
use common::{extract, totp_code, TestApp};

const PW: &str = "correct-horse-battery";

async fn enable_totp(app: &mut TestApp) -> (String, Vec<String>) {
    let r = app.post("/settings/security/totp/start", &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    let secret = extract(&r.body, "class=\"secret\">", "<")
        .unwrap()
        .to_owned();
    let r = app
        .post(
            "/settings/security/totp/confirm",
            &[("code", &totp_code(&secret, 0))],
        )
        .await;
    assert!(r.body.contains("alert-success"), "{}", r.body);
    let codes: Vec<String> = r
        .body
        .split("<code>")
        .skip(1)
        .filter_map(|s| s.split("</code>").next())
        .map(str::to_owned)
        .collect();
    assert_eq!(codes.len(), 10);
    (secret, codes)
}

async fn logout(app: &mut TestApp) {
    let r = app.post("/logout", &[]).await;
    assert_eq!(r.location.as_deref(), Some("/login?notice=signed_out"));
}

#[tokio::test]
async fn setup_then_local_login() {
    let mut app = TestApp::new(&[]).await;
    assert_eq!(app.get("/login").await.location.as_deref(), Some("/setup"));
    app.setup_admin("admin", PW).await;
    // Setup is a one-time screen.
    assert_eq!(app.get("/setup").await.location.as_deref(), Some("/login"));
    assert_eq!(app.get("/").await.status, StatusCode::OK);
    logout(&mut app).await;
    assert_eq!(app.get("/").await.location.as_deref(), Some("/login"));

    let r = app
        .post("/login", &[("username", "admin"), ("password", "wrong")])
        .await;
    assert!(r.body.contains("Identifiants incorrects"));
    // Unknown user gets the exact same message (no enumeration).
    let r2 = app
        .post("/login", &[("username", "ghost"), ("password", "wrong")])
        .await;
    assert!(r2.body.contains("Identifiants incorrects"));

    let before = app.cookies["rankd_session"].clone();
    let r = app
        .post("/login", &[("username", "admin"), ("password", PW)])
        .await;
    assert_eq!(r.location.as_deref(), Some("/"));
    // Session ID is regenerated on login.
    assert_ne!(app.cookies["rankd_session"], before);
    assert_eq!(app.get("/").await.status, StatusCode::OK);
}

#[tokio::test]
async fn csrf_is_required() {
    let mut app = TestApp::new(&[]).await;
    app.get("/setup").await;
    let r = app
        .post_raw(
            "/setup",
            &[
                ("username", "admin"),
                ("display_name", "a"),
                ("password", PW),
                ("password_confirm", PW),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .post_raw(
            "/setup",
            &[
                ("csrf_token", "forged"),
                ("username", "admin"),
                ("display_name", "a"),
                ("password", PW),
                ("password_confirm", PW),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

/// The token htmx sends comes from `hx-headers` in the page. Boosted navigation replaces the
/// body's content but not `<body>`'s attributes, so the token must not live on `<body>`,
/// or it goes stale when login rotates the session.
fn page_csrf(body: &str) -> String {
    let attr = extract(body, "hx-headers=\"", "\"").expect("hx-headers attribute");
    let json = attr.replace("&quot;", "\"").replace("&#34;", "\"");
    let v: serde_json::Value = serde_json::from_str(&json).expect("hx-headers is JSON");
    v["X-CSRF-Token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn htmx_csrf_token_follows_session_rotation() {
    let mut app = TestApp::new(&[]).await;
    let setup_page = app.get("/setup").await.body;
    let body_tag = extract(&setup_page, "<body", ">").unwrap();
    assert!(
        !body_tag.contains("hx-headers"),
        "per-session state on <body> survives boosted navigation"
    );
    let stale = page_csrf(&setup_page);

    app.setup_admin("admin", PW).await;
    let home = app.get("/").await.body;
    let fresh = page_csrf(&home);
    assert_ne!(fresh, stale, "login rotates the session and its CSRF token");
    assert_eq!(fresh, app.csrf().await);

    // htmx request with the token from the current page succeeds…
    let r = app
        .post_htmx(
            "/settings",
            &fresh,
            &[("display_name", "Boss"), ("profile_public", "1")],
        )
        .await;
    assert_ne!(r.status, StatusCode::FORBIDDEN);
    // …while the token from before login is refused.
    let r = app
        .post_htmx("/settings", &stale, &[("display_name", "X")])
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn totp_login_replay_and_recovery() {
    let mut app = TestApp::new(&[]).await;
    app.setup_admin("admin", PW).await;
    let (secret, codes) = enable_totp(&mut app).await;
    logout(&mut app).await;

    // Password step: no session yet, only a pre-auth cookie.
    let r = app
        .post("/login", &[("username", "admin"), ("password", PW)])
        .await;
    assert_eq!(r.location.as_deref(), Some("/login/2fa"));
    assert!(app.cookies.contains_key("rankd_preauth"));
    assert_eq!(app.get("/").await.location.as_deref(), Some("/login"));

    // The enrollment step was already consumed: replaying it (or anything older) is rejected.
    // Offset -1 is at or before the enrollment step even if a 30 s boundary passed since,
    // whereas offset 0 would then be a fresh, valid code (flaky test).
    let r = app
        .post("/login/2fa", &[("code", &totp_code(&secret, -1))])
        .await;
    assert!(r.body.contains("Code invalide"), "replay accepted");

    // A recovery code works once.
    let r = app
        .post(
            "/login/2fa",
            &[("code", &codes[0].to_uppercase()), ("recovery", "1")],
        )
        .await;
    assert_eq!(r.location.as_deref(), Some("/"));
    assert!(!app.cookies.contains_key("rankd_preauth"));
    assert_eq!(app.get("/").await.status, StatusCode::OK);
    logout(&mut app).await;

    app.post("/login", &[("username", "admin"), ("password", PW)])
        .await;
    let r = app
        .post("/login/2fa", &[("code", &codes[0]), ("recovery", "1")])
        .await;
    assert!(r.body.contains("Code invalide"), "recovery code reused");
    // Next time step's code is valid (±1 step tolerance), and only once.
    let next = totp_code(&secret, 1);
    let r = app.post("/login/2fa", &[("code", &next)]).await;
    assert_eq!(r.location.as_deref(), Some("/"), "{}", r.body);
}

#[tokio::test]
async fn second_factor_without_preauth_is_rejected() {
    let mut app = TestApp::new(&[]).await;
    app.setup_admin("admin", PW).await;
    logout(&mut app).await;
    let r = app.post("/login/2fa", &[("code", "123456")]).await;
    assert_eq!(r.location.as_deref(), Some("/login?notice=expired"));
}

#[tokio::test]
async fn repeated_failures_lock_out() {
    let mut app = TestApp::new(&[]).await;
    app.setup_admin("admin", PW).await;
    logout(&mut app).await;
    for _ in 0..5 {
        app.post("/login", &[("username", "admin"), ("password", "nope")])
            .await;
    }
    let r = app
        .post("/login", &[("username", "admin"), ("password", PW)])
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.get("retry-after").is_some());
}

#[tokio::test]
async fn enforced_2fa_redirects_to_security_settings() {
    let mut app = TestApp::new(&[]).await;
    app.setup_admin("admin", PW).await;
    let r = app.post("/admin/settings", &[("enforce_2fa", "1")]).await;
    assert!(r.body.contains("alert-success"));
    assert_eq!(
        app.get("/").await.location.as_deref(),
        Some("/settings/security?enforced=1")
    );
    assert_eq!(app.get("/settings/security").await.status, StatusCode::OK);
    enable_totp(&mut app).await;
    assert_eq!(app.get("/").await.status, StatusCode::OK);
}

#[tokio::test]
async fn last_local_admin_cannot_be_removed() {
    let mut app = TestApp::new(&[]).await;
    app.setup_admin("admin", PW).await;
    // Invite a second user and sign them up in another "browser".
    let r = app.post("/admin/invitations", &[("role", "user")]).await;
    let url = extract(&r.body, "readonly value=\"", "\"")
        .unwrap()
        .to_owned();
    let token = url.split("invite=").nth(1).unwrap().to_owned();
    let mut other = clone_app(&app);
    let r = other
        .post(
            "/signup",
            &[
                ("username", "bob"),
                ("display_name", "Bob"),
                ("password", PW),
                ("password_confirm", PW),
                ("invite", &token),
            ],
        )
        .await;
    assert_eq!(r.location.as_deref(), Some("/"), "{}", r.body);
    // The invitation is single-use.
    let mut third = clone_app(&app);
    assert_eq!(
        third.get(&format!("/signup?invite={token}")).await.status,
        StatusCode::NOT_FOUND
    );

    // Demoting the only local admin is refused, even by themself.
    let admin_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'admin'")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let bob_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'bob'")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let r = app
        .post(
            &format!("/admin/users/{admin_id}/role"),
            &[("role", "user")],
        )
        .await;
    assert!(
        r.body.contains("au moins un administrateur"),
        "last admin demoted"
    );
    // With a second local admin it is allowed.
    app.post(&format!("/admin/users/{bob_id}/role"), &[("role", "admin")])
        .await;
    let r = app
        .post(&format!("/admin/users/{bob_id}/role"), &[("role", "user")])
        .await;
    assert_eq!(r.location.as_deref(), Some("/admin"));
    // Bob is a plain user again: admin pages are forbidden to him.
    assert_eq!(other.get("/admin").await.status, StatusCode::FORBIDDEN);
}

/// A second client sharing the same app and database.
fn clone_app(app: &TestApp) -> TestApp {
    TestApp {
        router: app.router.clone(),
        state: app.state.clone(),
        cookies: Default::default(),
        _dir: common::TempDir(std::env::temp_dir().join("rankd-it-shared-unused")),
    }
}
