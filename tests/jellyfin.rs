// SPDX-License-Identifier: AGPL-3.0-only
//! Jellyfin sign-in against a mocked server: password success, `twoFactorRequired` fallback,
//! Quick Connect approved / expired / disabled, server unreachable.

mod common;

use axum::http::StatusCode;
use common::TestApp;
use rankd::providers::jellyfin::{AvatarSync, Jellyfin, JellyfinError, QuickConnectState};
use serde_json::json;
use wiremock::matchers::{body_json, header_regex, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn auth_result(id: &str, name: &str, admin: bool) -> serde_json::Value {
    json!({
        "User": { "Id": id, "Name": name, "Policy": { "IsAdministrator": admin } },
        "AccessToken": "jf-token-123",
        "ServerId": "srv"
    })
}

/// The Jellyfin token must be revoked immediately after reading the identity.
async fn expect_logout(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/Sessions/Logout"))
        .and(header_regex("authorization", r#"Token="jf-token-123""#))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(server)
        .await;
}

fn client(server: &MockServer) -> Jellyfin {
    Jellyfin::new(
        reqwest::Client::new(),
        url::Url::parse(&format!("{}/", server.uri())).unwrap(),
    )
}

#[tokio::test]
async fn provider_password_success_uses_modern_header_and_revokes_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .and(header_regex(
            "authorization",
            r#"^MediaBrowser Client="Rankd", Device="[^"]+", DeviceId="dev-1", Version="[^"]+"$"#,
        ))
        .and(body_json(json!({ "Username": "alice", "Pw": "pw" })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(auth_result("jf-alice", "Alice", true)),
        )
        .mount(&server)
        .await;
    expect_logout(&server).await;
    let id = client(&server)
        .authenticate_by_name("dev-1", "alice", "pw")
        .await
        .unwrap();
    assert_eq!(id.id, "jf-alice");
    assert_eq!(id.name, "Alice");
    assert!(id.is_admin);
}

#[tokio::test]
async fn provider_detects_two_factor_and_bad_credentials() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .and(body_json(json!({ "Username": "mfa", "Pw": "pw" })))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({ "twoFactorRequired": true })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .respond_with(
            ResponseTemplate::new(401).set_body_string("Invalid username or password entered."),
        )
        .mount(&server)
        .await;
    let jf = client(&server);
    assert!(matches!(
        jf.authenticate_by_name("d", "mfa", "pw").await,
        Err(JellyfinError::TwoFactorRequired)
    ));
    assert!(matches!(
        jf.authenticate_by_name("d", "bob", "x").await,
        Err(JellyfinError::InvalidCredentials)
    ));
}

#[tokio::test]
async fn provider_quick_connect_states() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/QuickConnect/Initiate"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "Secret": "s3cr3t", "Code": "123456" })),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/QuickConnect/Connect"))
        .and(query_param("secret", "s3cr3t"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "Authenticated": false })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/QuickConnect/Connect"))
        .and(query_param("secret", "gone"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let jf = client(&server);
    let qc = jf.quick_connect_initiate("d").await.unwrap();
    assert_eq!(qc.code, "123456");
    assert_eq!(
        jf.quick_connect_status("d", "s3cr3t").await.unwrap(),
        QuickConnectState::Pending
    );
    assert!(matches!(
        jf.quick_connect_status("d", "gone").await,
        Err(JellyfinError::Expired)
    ));
}

#[tokio::test]
async fn provider_unreachable() {
    let jf = Jellyfin::new(
        reqwest::Client::new(),
        url::Url::parse("http://127.0.0.1:9/").unwrap(),
    );
    assert!(matches!(
        jf.authenticate_by_name("d", "a", "b").await,
        Err(JellyfinError::Unreachable)
    ));
}

// --- Route-level flows ---------------------------------------------------------------

async fn app_with(server: &MockServer) -> TestApp {
    let mut app = TestApp::new(&[("JELLYFIN_URL", server.uri())]).await;
    // A local admin always exists before anyone signs in with Jellyfin.
    app.setup_admin("admin", "correct-horse-battery").await;
    app.post("/logout", &[]).await;
    app
}

#[tokio::test]
async fn route_password_login_creates_account() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(auth_result("jf-alice", "Alice B", false)),
        )
        .mount(&server)
        .await;
    expect_logout(&server).await;
    let mut app = app_with(&server).await;
    let r = app
        .post(
            "/login/jellyfin",
            &[("username", "alice"), ("password", "pw")],
        )
        .await;
    assert_eq!(r.location.as_deref(), Some("/"), "{}", r.body);
    assert_eq!(app.get("/").await.status, StatusCode::OK);
    let (username, pw): (String, Option<String>) =
        sqlx::query_as("SELECT username, password_hash FROM users WHERE jellyfin_id = 'jf-alice'")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(username, "alice_b");
    assert!(pw.is_none(), "Jellyfin accounts have no local password");
}

#[tokio::test]
async fn route_two_factor_required_falls_back_to_quick_connect() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({ "twoFactorRequired": true })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/QuickConnect/Initiate"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "Secret": "s3cr3t", "Code": "654321" })),
        )
        .mount(&server)
        .await;
    let mut app = app_with(&server).await;
    let r = app
        .post(
            "/login/jellyfin",
            &[("username", "mfa"), ("password", "pw")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("654321"), "Quick Connect code shown");
    assert!(
        r.body.contains("double authentification"),
        "explicit message"
    );
    assert!(
        !r.body.contains("s3cr3t"),
        "secret never sent to the browser"
    );
}

#[tokio::test]
async fn route_quick_connect_approved_signs_in() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/QuickConnect/Initiate"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "Secret": "s3cr3t", "Code": "111222" })),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/QuickConnect/Connect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "Authenticated": true })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateWithQuickConnect"))
        .and(body_json(json!({ "Secret": "s3cr3t" })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(auth_result("jf-carol", "carol", false)),
        )
        .mount(&server)
        .await;
    expect_logout(&server).await;
    let mut app = app_with(&server).await;
    let r = app.post("/login/quick-connect", &[]).await;
    assert!(r.body.contains("111222"));
    let r = app.get_htmx("/login/quick-connect/poll").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers.get("hx-redirect").unwrap(), "/");
    assert_eq!(app.get("/").await.status, StatusCode::OK);
}

#[tokio::test]
async fn route_quick_connect_expired_and_disabled() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/QuickConnect/Initiate"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "Secret": "s", "Code": "999000" })),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/QuickConnect/Connect"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let mut app = app_with(&server).await;
    app.post("/login/quick-connect", &[]).await;
    let r = app.get_htmx("/login/quick-connect/poll").await;
    assert_eq!(r.status.as_u16(), 286, "htmx stops polling");
    assert!(r.body.contains("expiré"));

    // Second initiation: the server now answers 401 (Quick Connect disabled).
    Mock::given(method("POST"))
        .and(path("/QuickConnect/Initiate"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let r = app.post("/login/quick-connect", &[]).await;
    assert!(r.body.contains("désactivée"));
    assert!(
        r.body.contains("Administrateur"),
        "tells the admin how to enable it"
    );
}

#[tokio::test]
async fn route_unreachable_server_keeps_local_login() {
    let mut app = TestApp::new(&[("JELLYFIN_URL", "http://127.0.0.1:9".to_owned())]).await;
    app.setup_admin("admin", "correct-horse-battery").await;
    app.post("/logout", &[]).await;
    let r = app
        .post("/login/jellyfin", &[("username", "a"), ("password", "b")])
        .await;
    assert!(r.body.contains("injoignable"), "{}", r.body);
    let r = app
        .post(
            "/login",
            &[("username", "admin"), ("password", "correct-horse-battery")],
        )
        .await;
    assert_eq!(r.location.as_deref(), Some("/"));
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-body";

fn auth_with_image(id: &str, name: &str) -> serde_json::Value {
    let mut v = auth_result(id, name, false);
    v["User"]["PrimaryImageTag"] = json!("tag-1");
    v
}

#[tokio::test]
async fn route_login_syncs_profile_picture() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(auth_with_image("jf-alice", "Alice")),
        )
        .mount(&server)
        .await;
    // The picture is read with the sign-in token, before it is revoked.
    Mock::given(method("GET"))
        .and(path("/UserImage"))
        .and(query_param("userId", "jf-alice"))
        .and(header_regex("authorization", r#"Token="jf-token-123""#))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(PNG))
        .expect(1)
        .mount(&server)
        .await;
    expect_logout(&server).await;
    let mut app = app_with(&server).await;
    let r = app
        .post(
            "/login/jellyfin",
            &[("username", "alice"), ("password", "pw")],
        )
        .await;
    assert_eq!(r.location.as_deref(), Some("/"), "{}", r.body);

    let profile = app.get("/u/alice").await.body;
    assert!(profile.contains("/u/alice/avatar?v="), "{profile}");
    // Also in the tab bar, on every page.
    let home = app.get("/").await.body;
    assert!(
        home.contains("class=\"tab-avatar\" src=\"/u/alice/avatar?v="),
        "{home}"
    );
    let r = app.get("/u/alice/avatar").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers["content-type"], "image/png");

    // Signed out: not served.
    app.post("/logout", &[]).await;
    assert_ne!(app.get("/u/alice/avatar").await.status, StatusCode::OK);
}

#[tokio::test]
async fn provider_avatar_falls_back_to_legacy_route_and_rejects_non_images() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .and(body_json(json!({ "Username": "old", "Pw": "pw" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(auth_with_image("jf-old", "Old")))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .and(body_json(json!({ "Username": "svg", "Pw": "pw" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(auth_with_image("jf-svg", "Svg")))
        .mount(&server)
        .await;
    // Jellyfin < 10.9: no /UserImage.
    Mock::given(method("GET"))
        .and(path("/Users/jf-old/Images/Primary"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(PNG))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/UserImage"))
        .and(query_param("userId", "jf-svg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"<svg onload=alert(1)>".to_vec()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Sessions/Logout"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let jf = client(&server);
    let old = jf.authenticate_by_name("d", "old", "pw").await.unwrap();
    assert_eq!(
        old.avatar,
        AvatarSync::Image {
            content_type: "image/png".into(),
            data: PNG.to_vec()
        }
    );
    // Not a raster image: ignored (keeps whatever Rankd already had).
    let svg = jf.authenticate_by_name("d", "svg", "pw").await.unwrap();
    assert_eq!(svg.avatar, AvatarSync::Unavailable);
    // No picture on Jellyfin.
    let none = auth_result("jf-x", "X", false);
    assert!(none["User"].get("PrimaryImageTag").is_none());
}

async fn role_of(app: &TestApp, jellyfin_id: &str) -> String {
    sqlx::query_scalar("SELECT role FROM users WHERE jellyfin_id = ?")
        .bind(jellyfin_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

/// Sign in with Jellyfin as `id`, reported as Jellyfin admin or not.
async fn jellyfin_sign_in(app: &mut TestApp, server: &MockServer, id: &str, admin: bool) {
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .respond_with(ResponseTemplate::new(200).set_body_json(auth_result(id, "Bob", admin)))
        .mount(server)
        .await;
    expect_logout(server).await;
    app.post("/logout", &[]).await;
    let r = app
        .post(
            "/login/jellyfin",
            &[("username", "bob"), ("password", "pw")],
        )
        .await;
    assert_eq!(r.location.as_deref(), Some("/"), "{}", r.body);
}

#[tokio::test]
async fn route_jellyfin_admins_are_rankd_admins() {
    let server = MockServer::start().await;
    let mut app = app_with(&server).await;

    jellyfin_sign_in(&mut app, &server, "jf-bob", true).await;
    assert_eq!(role_of(&app, "jf-bob").await, "admin", "created as admin");
    assert_eq!(app.get("/admin").await.status, StatusCode::OK);

    // No longer a Jellyfin admin: a Jellyfin-only account goes back to user.
    jellyfin_sign_in(&mut app, &server, "jf-bob", false).await;
    assert_eq!(role_of(&app, "jf-bob").await, "user");
    assert_eq!(app.get("/admin").await.status, StatusCode::FORBIDDEN);

    // Promoted again on the next sign-in as Jellyfin admin.
    jellyfin_sign_in(&mut app, &server, "jf-bob", true).await;
    assert_eq!(role_of(&app, "jf-bob").await, "admin");
}

#[tokio::test]
async fn route_admin_sync_spares_local_admins_and_can_be_disabled() {
    let server = MockServer::start().await;
    let mut app = app_with(&server).await;

    // The local admin links a Jellyfin account that isn't a Jellyfin admin: still admin.
    sqlx::query("UPDATE users SET jellyfin_id = 'jf-root' WHERE username = 'admin'")
        .execute(&app.state.db)
        .await
        .unwrap();
    jellyfin_sign_in(&mut app, &server, "jf-root", false).await;
    assert_eq!(role_of(&app, "jf-root").await, "admin");

    // With the setting off, Jellyfin admins are plain users.
    app.state.settings.write().await.jellyfin_admin_sync = false;
    jellyfin_sign_in(&mut app, &server, "jf-carol", true).await;
    assert_eq!(role_of(&app, "jf-carol").await, "user");
}
