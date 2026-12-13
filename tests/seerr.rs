// SPDX-License-Identifier: AGPL-3.0-only
//! Seerr requests against a mocked server: user mapping by Jellyfin ID, acting as the user
//! (never as Seerr's admin), status, request outcomes, and the title page card.

mod common;

use axum::http::StatusCode;
use common::TestApp;
use rankd::domain::MediaType;
use rankd::providers::seerr::Seerr;
use rankd::providers::{RequestError, RequestOutcome, RequestProvider, RequestStatus};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "seerr-key";

fn client(server: &MockServer) -> Seerr {
    let base = url::Url::parse(&format!("{}/seerr/", server.uri())).unwrap();
    Seerr::new(reqwest::Client::new(), base, KEY.into())
}

/// Seerr users: the admin (no Jellyfin link), Alice (dashed GUID), a Plex-only user.
async fn mount_users(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/seerr/api/v1/user"))
        .and(header("x-api-key", KEY))
        .and(query_param("skip", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "pageInfo": { "pages": 1, "pageSize": 100, "results": 3, "page": 1 },
            "results": [
                { "id": 1, "displayName": "admin", "jellyfinUserId": null },
                { "id": 7, "displayName": "Alice", "jellyfinUserId": "AB12CD34-0000-1111-2222-333344445555" },
                { "id": 9, "displayName": "plex" }
            ]
        })))
        .mount(server)
        .await;
}

const ALICE_JF: &str = "ab12cd34000011112222333344445555";

#[tokio::test]
async fn status_acts_as_the_mapped_user() {
    let server = MockServer::start().await;
    mount_users(&server).await;
    Mock::given(method("GET"))
        .and(path("/seerr/api/v1/movie/949"))
        .and(header("x-api-key", KEY))
        .and(header("x-api-user", "7"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 949, "mediaInfo": { "status": 3, "requests": [] } })),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/seerr/api/v1/tv/1399"))
        .and(header("x-api-user", "7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": 1399 })))
        .mount(&server)
        .await;
    let s = client(&server);
    assert_eq!(
        s.status(ALICE_JF, MediaType::Movie, 949).await.unwrap(),
        RequestStatus::Processing
    );
    assert_eq!(
        s.status(ALICE_JF, MediaType::Tv, 1399).await.unwrap(),
        RequestStatus::NotRequested,
        "no mediaInfo: never requested"
    );
}

#[tokio::test]
async fn unknown_users_are_never_sent_as_admin() {
    let server = MockServer::start().await;
    mount_users(&server).await;
    // Any media call would mean Rankd acted without a mapped user.
    Mock::given(method("GET"))
        .and(path("/seerr/api/v1/movie/949"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/seerr/api/v1/request"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .expect(0)
        .mount(&server)
        .await;
    let s = client(&server);
    assert!(matches!(
        s.status("someone-else", MediaType::Movie, 949).await,
        Err(RequestError::UnknownUser)
    ));
    assert!(matches!(
        s.request("someone-else", MediaType::Movie, 949).await,
        Err(RequestError::UnknownUser)
    ));
}

#[tokio::test]
async fn request_outcomes() {
    let server = MockServer::start().await;
    mount_users(&server).await;
    let post = |body: serde_json::Value, status: u16, resp: serde_json::Value| {
        Mock::given(method("POST"))
            .and(path("/seerr/api/v1/request"))
            .and(header("x-api-key", KEY))
            .and(header("x-api-user", "7"))
            .and(body_json(body))
            .respond_with(ResponseTemplate::new(status).set_body_json(resp))
    };
    post(
        json!({"mediaType": "movie", "mediaId": 1}),
        201,
        json!({"id": 3, "status": 1}),
    )
    .mount(&server)
    .await;
    post(
        json!({"mediaType": "movie", "mediaId": 2}),
        201,
        json!({"id": 4, "status": 2}),
    )
    .mount(&server)
    .await;
    post(
        json!({"mediaType": "movie", "mediaId": 3}),
        409,
        json!({"message": "Request for this media already exists."}),
    )
    .mount(&server)
    .await;
    post(
        json!({"mediaType": "movie", "mediaId": 4}),
        403,
        json!({"message": "Movie Quota exceeded."}),
    )
    .mount(&server)
    .await;
    post(
        json!({"mediaType": "tv", "mediaId": 5, "seasons": "all"}),
        403,
        json!({"message": "You do not have permission to make series requests."}),
    )
    .mount(&server)
    .await;
    post(
        json!({"mediaType": "tv", "mediaId": 6, "seasons": "all"}),
        202,
        json!({"message": "No seasons available to request"}),
    )
    .mount(&server)
    .await;
    post(
        json!({"mediaType": "movie", "mediaId": 7}),
        403,
        json!({"message": "This media is blocklisted."}),
    )
    .mount(&server)
    .await;

    let s = client(&server);
    let movie = |id| s.request(ALICE_JF, MediaType::Movie, id);
    assert_eq!(
        movie(1).await.unwrap(),
        RequestOutcome::Submitted { approved: false }
    );
    assert_eq!(
        movie(2).await.unwrap(),
        RequestOutcome::Submitted { approved: true }
    );
    assert_eq!(movie(3).await.unwrap(), RequestOutcome::AlreadyRequested);
    assert!(matches!(movie(4).await, Err(RequestError::QuotaExceeded)));
    assert!(matches!(movie(7).await, Err(RequestError::Blocklisted)));
    assert!(matches!(
        s.request(ALICE_JF, MediaType::Tv, 5).await,
        Err(RequestError::NoPermission)
    ));
    assert_eq!(
        s.request(ALICE_JF, MediaType::Tv, 6).await.unwrap(),
        RequestOutcome::NothingLeft
    );
}

#[tokio::test]
async fn unreachable_server() {
    let s = Seerr::new(
        reqwest::Client::new(),
        url::Url::parse("http://127.0.0.1:9/").unwrap(),
        KEY.into(),
    );
    assert!(matches!(
        s.status(ALICE_JF, MediaType::Movie, 1).await,
        Err(RequestError::Unreachable)
    ));
}

// --- Title page ------------------------------------------------------------------------

fn movie_json() -> serde_json::Value {
    json!({
        "id": 949, "title": "Heat", "original_title": "Heat", "overview": "", "poster_path": null,
        "runtime": 170, "genres": [], "release_date": "1995-12-15", "status": "Released",
        "credits": { "cast": [], "crew": [] }, "release_dates": { "results": [] }
    })
}

/// One mock server plays TMDB (`/3`), Jellyfin (`/jf`) and Seerr (`/seerr`).
async fn app(server: &MockServer) -> TestApp {
    Mock::given(method("GET"))
        .and(path("/3/movie/949"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_json()))
        .mount(server)
        .await;
    let mut app = TestApp::new(&[
        ("TMDB_BASE_URL", format!("{}/3/", server.uri())),
        ("JELLYFIN_URL", format!("{}/jf/", server.uri())),
        ("SEERR_URL", format!("{}/seerr/", server.uri())),
        ("SEERR_API_KEY", KEY.to_owned()),
    ])
    .await;
    app.setup_admin("admin", "correct-horse-battery").await;
    app
}

async fn sign_in_alice(app: &mut TestApp, server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/jf/Users/AuthenticateByName"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "User": { "Id": ALICE_JF, "Name": "Alice", "Policy": { "IsAdministrator": false } },
            "AccessToken": "jf-token", "ServerId": "srv"
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/jf/Sessions/Logout"))
        .respond_with(ResponseTemplate::new(204))
        .mount(server)
        .await;
    app.post("/logout", &[]).await;
    let r = app
        .post(
            "/login/jellyfin",
            &[("username", "alice"), ("password", "pw")],
        )
        .await;
    assert_eq!(r.location.as_deref(), Some("/"), "{}", r.body);
}

#[tokio::test]
async fn local_accounts_get_no_request_card() {
    let server = MockServer::start().await;
    let mut app = app(&server).await;
    let r = app.get("/title/movie/949").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.body.contains("/title/movie/949/request"));
    assert_eq!(
        app.get_htmx("/title/movie/949/request").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn jellyfin_user_requests_a_title() {
    let server = MockServer::start().await;
    mount_users(&server).await;
    let mut app = app(&server).await;
    sign_in_alice(&mut app, &server).await;

    let r = app.get("/title/movie/949").await;
    assert!(
        r.body.contains(r#"hx-get="/title/movie/949/request""#),
        "card is lazy-loaded"
    );

    // Not requested yet: a button.
    let status = Mock::given(method("GET"))
        .and(path("/seerr/api/v1/movie/949"))
        .and(header("x-api-user", "7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": 949 })))
        .up_to_n_times(1)
        .mount_as_scoped(&server)
        .await;
    let r = app.get_htmx("/title/movie/949/request").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Pas encore sur Jellyfin"), "{}", r.body);
    assert!(r.body.contains(r#"hx-post="/title/movie/949/request""#));
    assert!(!r.body.contains("/seerr/movie/949"), "no link out to Seerr");
    drop(status);

    Mock::given(method("POST"))
        .and(path("/seerr/api/v1/request"))
        .and(header("x-api-user", "7"))
        .and(body_json(json!({ "mediaType": "movie", "mediaId": 949 })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 1, "status": 1 })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/seerr/api/v1/movie/949"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "mediaInfo": { "status": 2 } })),
        )
        .mount(&server)
        .await;
    let csrf = app.csrf().await;
    let r = app.post_htmx("/title/movie/949/request", &csrf, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Demande envoyée"), "{}", r.body);
    assert!(r.body.contains("Demande en attente de validation"));
    assert!(!r.body.contains("hx-post="), "no second request button");
}

#[tokio::test]
async fn request_needs_csrf() {
    let server = MockServer::start().await;
    mount_users(&server).await;
    let mut app = app(&server).await;
    sign_in_alice(&mut app, &server).await;
    Mock::given(method("POST"))
        .and(path("/seerr/api/v1/request"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    let r = app.post_raw("/title/movie/949/request", &[]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}
