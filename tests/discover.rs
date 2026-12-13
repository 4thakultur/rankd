// SPDX-License-Identifier: AGPL-3.0-only
//! Discover (home) page: lazy rows, "see all" grids and personal recommendations,
//! against a mocked TMDB.

mod common;

use axum::http::StatusCode;
use common::TestApp;
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn page(items: &[(i64, &str)]) -> serde_json::Value {
    json!({
        "page": 1,
        "results": items.iter().map(|(id, title)| json!({
            "id": id, "title": title, "release_date": "2026-11-04",
            "poster_path": format!("/p{id}.jpg"), "backdrop_path": format!("/b{id}.jpg"),
        })).collect::<Vec<_>>()
    })
}

async fn app(server: &MockServer) -> TestApp {
    let mut app = TestApp::new(&[
        ("TMDB_BASE_URL", format!("{}/3/", server.uri())),
        ("TMDB_IMAGE_BASE_URL", format!("{}/t/p/", server.uri())),
    ])
    .await;
    app.setup_admin("admin", "correct-horse-battery").await;
    app
}

#[tokio::test]
async fn home_is_a_shell_of_lazy_rows() {
    // No mock mounted: the home page itself must not call TMDB.
    let server = MockServer::start().await;
    let mut app = app(&server).await;
    let r = app.get("/").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r
        .body
        .contains("/discover/row?kind=movie&amp;list=trending"));
    assert!(r.body.contains("list=for-you"));
    assert!(r.body.contains("list=genre-28"));
    let tv = app.get("/?kind=tv").await.body;
    assert!(tv.contains("/discover/row?kind=tv&amp;list=genre-10765"));
    assert!(server
        .received_requests()
        .await
        .unwrap_or_default()
        .is_empty());
    // The activity feed moved to its own page.
    assert_eq!(app.get("/feed").await.status, StatusCode::OK);
}

#[tokio::test]
async fn rows_and_grids_render_tmdb_lists() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/trending/movie/week"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(&[(1, "Dune"), (2, "Heat")])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/discover/movie"))
        .and(query_param("with_genres", "28"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(&[(3, "Mad Max")])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/discover/movie"))
        .and(query_param("with_genres", "28"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(&[(4, "John Wick")])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/genre/movie/list"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"genres": [{"id": 28, "name": "Action"}]})),
        )
        .mount(&server)
        .await;
    let mut app = app(&server).await;

    let hero = app.get_htmx("/discover/row?kind=movie&list=trending").await;
    assert_eq!(hero.status, StatusCode::OK);
    assert!(hero.body.contains("hero-card"), "{}", hero.body);
    assert!(hero.body.contains("/title/movie/1"));
    assert!(
        hero.body.contains("/media/w780/b1.jpg"),
        "backdrops go through the proxy"
    );

    let genre = app.get_htmx("/discover/row?kind=movie&list=genre-28").await;
    assert!(genre.body.contains("Action"), "genre name as row title");
    assert!(genre.body.contains("Mad Max"));
    assert!(genre.body.contains("/discover/movie/genre-28"));

    let chips = app.get_htmx("/discover/row?kind=movie&list=genres").await;
    assert!(chips.body.contains("genre-chip"));

    // A row requested outside htmx redirects to its full page.
    let r = app.get("/discover/row?kind=movie&list=genre-28").await;
    assert_eq!(r.location.as_deref(), Some("/discover/movie/genre-28"));

    let grid = app.get("/discover/movie/genre-28").await;
    assert_eq!(grid.status, StatusCode::OK);
    assert!(grid.body.contains("Mad Max"));
    assert!(grid.body.contains("/discover/movie/genre-28?page=2"));
    let next = app.get_htmx("/discover/movie/genre-28?page=2").await;
    assert!(next.body.contains("John Wick"));
    assert!(!next.body.contains("<html"), "next pages are fragments");

    assert_eq!(
        app.get("/discover/movie/nope").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.get("/discover/book/top").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn for_you_is_seeded_by_loved_titles_and_skips_known_ones() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/949"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 949, "title": "Heat", "genres": [], "release_date": "1995-12-15"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/movie/949/recommendations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(&[
            (949, "Heat"),
            (5, "Collateral"),
            (6, "Thief"),
        ])))
        .mount(&server)
        .await;
    let mut app = app(&server).await;

    // Nothing loved yet: the row disappears.
    let empty = app.get_htmx("/discover/row?kind=movie&list=for-you").await;
    assert_eq!(empty.status, StatusCode::OK);
    assert!(empty.body.trim().is_empty());

    app.post("/title/movie/949/rate", &[("rating", "9")]).await;
    let r = app.get_htmx("/discover/row?kind=movie&list=for-you").await;
    assert!(
        r.body.contains("Parce que vous avez aimé Heat"),
        "{}",
        r.body
    );
    assert!(r.body.contains("Collateral"));
    assert!(
        !r.body.contains("/title/movie/949\""),
        "already rated titles are skipped"
    );
    assert!(r.body.contains("/discover/movie/similar-949"));

    // TV recommendations are seeded separately.
    let tv = app.get_htmx("/discover/row?kind=tv&list=for-you").await;
    assert!(tv.body.trim().is_empty());
}
