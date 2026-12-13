// SPDX-License-Identifier: AGPL-3.0-only
//! TMDB and MDBList against mocked servers: parsing, caching, budget, backoff, poster proxy.

mod common;

use axum::http::StatusCode;
use common::TestApp;
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn movie_json() -> serde_json::Value {
    json!({
        "id": 949, "title": "Heat", "original_title": "Heat", "tagline": "A Los Angeles crime saga",
        "overview": "Obsessive master thief…", "poster_path": "/heat.jpg", "backdrop_path": "/bd.jpg",
        "runtime": 170, "genres": [{"id": 80, "name": "Crime"}, {"id": 18, "name": "Drame"}],
        "release_date": "1995-12-15", "status": "Released", "imdb_id": "tt0113277",
        "credits": {
            "cast": [{"id": 1158, "name": "Al Pacino", "character": "Vincent Hanna", "profile_path": "/al.jpg"}],
            "crew": [{"id": 638, "name": "Michael Mann", "job": "Director"}, {"id": 9, "name": "X", "job": "Writer"}]
        },
        "release_dates": {"results": [
            {"iso_3166_1": "US", "release_dates": [{"release_date": "1995-12-15T00:00:00.000Z", "type": 3}]},
            {"iso_3166_1": "FR", "release_dates": [
                {"release_date": "1996-02-21T00:00:00.000Z", "type": 3},
                {"release_date": "2027-03-01T00:00:00.000Z", "type": 4}
            ]}
        ]}
    })
}

fn tv_json() -> serde_json::Value {
    json!({
        "id": 1399, "name": "Série", "original_name": "Show", "overview": "", "poster_path": null,
        "episode_run_time": [], "genres": [], "first_air_date": "2011-04-17", "status": "Returning Series",
        "number_of_seasons": 3, "created_by": [{"name": "Creator"}],
        "last_episode_to_air": {"air_date": "2026-12-01", "season_number": 3, "episode_number": 4, "runtime": 52},
        "next_episode_to_air": {"air_date": "2026-12-20", "season_number": 3, "episode_number": 5, "runtime": 50},
        "aggregate_credits": {"cast": [{"name": "Actor", "roles": [{"character": "Hero"}]}]},
        "external_ids": {"imdb_id": "tt0944947"}
    })
}

async fn tmdb_app(server: &MockServer, extra: &[(&str, String)]) -> TestApp {
    let mut env = vec![
        ("TMDB_BASE_URL", format!("{}/3/", server.uri())),
        ("TMDB_IMAGE_BASE_URL", format!("{}/t/p/", server.uri())),
    ];
    env.extend(extra.iter().cloned());
    let mut app = TestApp::new(&env).await;
    app.setup_admin("admin", "correct-horse-battery").await;
    app
}

#[tokio::test]
async fn movie_details_are_parsed_and_cached() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/949"))
        .and(query_param("api_key", "test"))
        .and(query_param("language", "fr-FR"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_json()))
        .expect(1) // second page view must come from the cache
        .mount(&server)
        .await;
    let mut app = tmdb_app(&server, &[]).await;
    let r = app.get("/title/movie/949").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Heat"));
    assert!(r.body.contains("Michael Mann"));
    assert!(
        r.body.contains(r#"href="/person/638""#),
        "director links to their page"
    );
    assert!(
        r.body.contains(r#"href="/person/1158""#),
        "cast links to their page"
    );
    assert!(r.body.contains("2 h 50"));
    assert!(
        r.body.contains("21 févr. 1996"),
        "regional theatrical date (FR)"
    );
    assert!(
        r.body.contains("/media/w500/heat.jpg"),
        "posters go through the local proxy"
    );
    assert_eq!(app.get("/title/movie/949").await.status, StatusCode::OK);

    let d = app
        .state
        .metadata
        .details(rankd::domain::MediaType::Movie, 949)
        .await
        .unwrap();
    assert_eq!(d.digital_date.as_deref(), Some("2027-03-01"));
    assert_eq!(d.directors.len(), 1);
    assert_eq!(d.directors[0].name, "Michael Mann");
    assert_eq!(d.directors[0].id, Some(638));
}

#[tokio::test]
async fn tv_details_next_episode() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1399"))
        .respond_with(ResponseTemplate::new(200).set_body_json(tv_json()))
        .mount(&server)
        .await;
    let app = tmdb_app(&server, &[]).await;
    let d = app
        .state
        .metadata
        .details(rankd::domain::MediaType::Tv, 1399)
        .await
        .unwrap();
    assert_eq!(d.next_episode_date.as_deref(), Some("2026-12-20"));
    assert_eq!(d.next_episode_label.as_deref(), Some("S03E05"));
    assert_eq!(
        d.runtime_minutes,
        Some(52),
        "falls back to last episode runtime"
    );
    assert_eq!(d.imdb_id.as_deref(), Some("tt0944947"));
    assert_eq!(d.cast[0].character.as_deref(), Some("Hero"));
}

#[tokio::test]
async fn unknown_title_is_404_and_server_errors_are_retried() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/1"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    // Two 503s, then success: the backoff retries transparently.
    Mock::given(method("GET"))
        .and(path("/3/movie/949"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/movie/949"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_json()))
        .mount(&server)
        .await;
    let mut app = tmdb_app(&server, &[]).await;
    assert_eq!(
        app.get("/title/movie/1").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(app.get("/title/movie/949").await.status, StatusCode::OK);
}

fn person_json(biography: &str) -> serde_json::Value {
    json!({
        "id": 1158, "name": "Al Pacino", "biography": biography, "birthday": "1940-04-25",
        "deathday": null, "place_of_birth": "New York City, New York, USA",
        "profile_path": "/al.jpg", "known_for_department": "Acting", "imdb_id": "nm0000199",
        "combined_credits": {
            "cast": [
                {"id": 949, "media_type": "movie", "title": "Heat", "release_date": "1995-12-15",
                 "poster_path": "/heat.jpg", "character": "Vincent Hanna", "vote_count": 7000},
                {"id": 238, "media_type": "movie", "title": "Le Parrain", "release_date": "1972-03-14",
                 "poster_path": "/godfather.jpg", "character": "Michael Corleone", "vote_count": 20000},
                {"id": 1, "media_type": "tv", "name": "Late Show", "genre_ids": [10767],
                 "character": "Self", "episode_count": 3},
                {"id": 2, "media_type": "tv", "name": "Hunters", "first_air_date": "2020-02-21",
                 "character": "Meyer Offerman", "episode_count": 10, "genre_ids": [18]}
            ],
            "crew": [
                {"id": 3, "media_type": "movie", "title": "Looking for Richard",
                 "release_date": "1996-10-11", "job": "Director"},
                {"id": 3, "media_type": "movie", "title": "Looking for Richard",
                 "release_date": "1996-10-11", "job": "Producer"}
            ]
        }
    })
}

#[tokio::test]
async fn person_page_with_filmography_and_english_bio_fallback() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/person/1158"))
        .and(query_param("language", "fr-FR"))
        .and(query_param("append_to_response", "combined_credits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(person_json("")))
        .expect(1) // cached afterwards
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/person/1158"))
        .and(query_param("language", "en-US"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(person_json("Alfredo James Pacino is an actor.")),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/person/404"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let mut app = tmdb_app(&server, &[]).await;

    let r = app.get("/person/1158").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Al Pacino"));
    assert!(
        r.body.contains("Alfredo James Pacino is an actor."),
        "English bio fallback"
    );
    assert!(r.body.contains("25 avr. 1940"));
    assert!(
        r.body.contains("/media/h632/al.jpg"),
        "photo through the proxy"
    );
    assert!(r.body.contains(r#"href="/title/movie/949""#));
    assert!(r.body.contains("Michael Corleone"));
    assert!(
        r.body.contains(r#"href="/title/movie/3""#),
        "directing credits"
    );
    assert!(
        !r.body.contains("Late Show"),
        "talk show appearances are hidden"
    );
    assert!(!r.body.contains("Hunters"), "movies tab by default");
    assert!(r.body.contains(r#"href="/person/1158?kind=tv""#));

    let r = app.get("/person/1158?kind=tv").await;
    assert!(r.body.contains("Hunters"));
    assert!(r.body.contains("10 épisodes"));
    assert!(!r.body.contains("Heat"));

    assert_eq!(app.get("/person/404").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn search_shows_titles_and_people() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/multi"))
        .and(query_param("query", "heat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
            {"id": 949, "media_type": "movie", "title": "Heat", "release_date": "1995-12-15"},
            {"id": 5, "media_type": "person", "name": "Someone", "known_for_department": "Acting",
             "known_for": [{"title": "Heat"}]},
            {"id": 77, "media_type": "tv", "name": "Heat Wave", "first_air_date": ""},
            {"id": 9, "media_type": "collection", "name": "Heat Collection"}
        ]})))
        .mount(&server)
        .await;
    let mut app = tmdb_app(&server, &[]).await;
    let r = app.get("/search?q=Heat").await;
    assert!(r.body.contains("/title/movie/949"));
    assert!(r.body.contains("/title/tv/77"));
    assert!(r.body.contains(r#"href="/person/5""#));
    assert!(r.body.contains("Someone"));
    assert!(!r.body.contains("Heat Collection"));
}

#[tokio::test]
async fn search_people_only() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/person"))
        .and(query_param("query", "michael mann"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
            {"id": 1158, "name": "Michael Mann", "known_for_department": "Directing",
             "profile_path": "/mann.jpg",
             "known_for": [{"title": "Heat"}, {"title": "Collateral"}, {"name": "Miami Vice"}, {"title": "Ali"}]}
        ]})))
        .mount(&server)
        .await;
    let mut app = tmdb_app(&server, &[]).await;
    let r = app.get("/search?q=Michael+Mann&kind=person").await;
    assert!(r.body.contains(r#"href="/person/1158""#));
    assert!(r
        .body
        .contains("Réalisation · Heat, Collateral, Miami Vice"));
    assert!(
        !r.body.contains("Ali"),
        "only the first few known-for titles"
    );
    assert!(r.body.contains(r#"value="person" checked"#));
}

#[tokio::test]
async fn unreleased_titles_cannot_be_rated_or_logged() {
    let server = MockServer::start().await;
    let mut upcoming = movie_json();
    upcoming["id"] = json!(5000);
    upcoming["release_date"] = json!("2099-03-10");
    upcoming["status"] = json!("Post Production");
    upcoming["release_dates"] = json!({"results": []});
    Mock::given(method("GET"))
        .and(path("/3/movie/5000"))
        .respond_with(ResponseTemplate::new(200).set_body_json(upcoming))
        .mount(&server)
        .await;
    let mut app = tmdb_app(&server, &[]).await;

    let sheet = app.get("/title/movie/5000/rate").await.body;
    assert!(sheet.contains("Sortie prévue le 10 mars 2099"));
    assert!(!sheet.contains("stars-range"), "no star input");
    assert!(!sheet.contains("/title/movie/5000/log"), "no diary button");

    assert_eq!(
        app.post("/title/movie/5000/rate", &[("rating", "8")])
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.get("/title/movie/5000/log").await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.post(
            "/title/movie/5000/log",
            &[("watched_on", "2026-12-01"), ("rating", "8")]
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    // Liking an anticipated title is still allowed.
    app.post("/title/movie/5000/like", &[("on", "1")]).await;
    let page = app.get("/title/movie/5000").await.body;
    assert!(page.contains("Aimé"));
    assert!(!page.contains("★"), "no rating was stored");
}

#[tokio::test]
async fn rating_like_watchlist_and_diary() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/949"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_json()))
        .mount(&server)
        .await;
    let mut app = tmdb_app(&server, &[]).await;
    assert_eq!(
        app.post("/title/movie/949/rate", &[("rating", "11")])
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    app.post("/title/movie/949/rate", &[("rating", "7")]).await;
    app.post("/title/movie/949/like", &[("on", "1")]).await;
    // From the rate sheet, htmx gets the sheet back plus the main buttons out of band.
    let csrf = app.csrf().await;
    let r = app
        .post_htmx(
            "/title/movie/949/rate",
            &csrf,
            &[("rating", "7"), ("sheet", "rate")],
        )
        .await;
    assert!(r.body.contains("hx-swap-oob=\"true\""));
    assert!(r.body.contains("3,5 / 5"));
    // No watchlist exists until the user creates one.
    let sheet = app.get("/title/movie/949/watchlists").await.body;
    assert!(!sheet.contains("/title/movie/949/watchlists/"));
    assert!(app.get("/watchlists").await.body.contains("Aucune liste"));
    // Creating one from the title page puts the title in it.
    app.post("/title/movie/949/watchlists", &[("name", "À voir")])
        .await;
    // A second one, created empty, then toggled from the sheet.
    app.post("/watchlists", &[("name", "Polars")]).await;
    let sheet = app.get("/title/movie/949/watchlists").await.body;
    let polars_id = sheet
        .split("/title/movie/949/watchlists/")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("most recent watchlist first in the sheet")
        .to_owned();
    app.post(
        &format!("/title/movie/949/watchlists/{polars_id}"),
        &[("on", "1")],
    )
    .await;
    let tab = app.get("/watchlists").await.body;
    assert!(tab.contains("Polars") && tab.contains("À voir"));
    let polars = format!("/watchlists/{polars_id}");
    assert!(app.get(&polars).await.body.contains("/title/movie/949"));
    let page = app.get("/title/movie/949").await.body;
    assert!(
        page.contains("Dans 2 listes"),
        "main button shows membership"
    );

    let r = app
        .post(
            "/title/movie/949/log",
            &[
                ("watched_on", "2026-12-01"),
                ("rating", "9"),
                ("review", "<script>alert(1)</script>"),
                ("tags", "Noël, cinéma"),
                ("spoiler", "1"),
            ],
        )
        .await;
    assert_eq!(r.location.as_deref(), Some("/title/movie/949"));
    let page = app.get("/title/movie/949").await.body;
    assert!(
        page.contains("4,5"),
        "most recent diary rating becomes the current rating"
    );
    assert!(
        !page.contains("<script>alert(1)</script>"),
        "reviews are escaped"
    );
    assert!(
        page.contains("&#60;script&#62;") || page.contains("&lt;script&gt;"),
        "escaped review shown"
    );
    assert!(page.contains("#noël"));
    // Watching removes the title from every watchlist.
    assert!(!app.get(&polars).await.body.contains("/title/movie/949"));
    assert!(!app
        .get("/title/movie/949")
        .await
        .body
        .contains("Dans 2 listes"));
    // Export contains the entry.
    let export = app.get("/settings/export.json").await.body;
    let v: serde_json::Value = serde_json::from_str(&export).unwrap();
    assert_eq!(v["diary"][0]["tmdb_id"], 949);
    assert_eq!(v["diary"][0]["rating"], 9);
    assert_eq!(v["diary"][0]["media_type"], "movie");
}

#[tokio::test]
async fn mdblist_budget_is_enforced_and_cached() {
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/949"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_json()))
        .mount(&tmdb)
        .await;
    let mdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tmdb/movie/949"))
        .and(query_param("apikey", "mdbkey"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ratings": [
            {"source": "imdb", "value": 8.3, "votes": 700000},
            {"source": "tomatoes", "value": 88},
            {"source": "popcorn", "value": 94}
        ]})))
        .expect(1) // cached afterwards
        .mount(&mdb)
        .await;
    let mut app = tmdb_app(
        &tmdb,
        &[
            ("MDBLIST_API_KEY", "mdbkey".to_owned()),
            ("MDBLIST_BASE_URL", format!("{}/", mdb.uri())),
            ("MDBLIST_DAILY_LIMIT", "60".to_owned()),
        ],
    )
    .await;
    app.get("/title/movie/949").await;
    let r = app.get_htmx("/title/movie/949/ratings").await;
    assert!(
        r.body.contains("8,3") && r.body.contains("IMDb"),
        "{}",
        r.body
    );
    assert!(r.body.contains("88 %") && r.body.contains("Tomatometer"));
    assert!(r.body.contains("94 %") && r.body.contains("Popcornmeter"));
    // Second load: served from cache, no new request.
    assert!(app
        .get_htmx("/title/movie/949/ratings")
        .await
        .body
        .contains("8,3"));

    // Budget exhausted and no fresh cache: stale value still served.
    sqlx::query("UPDATE external_ratings SET fetched_at = 0")
        .execute(&app.state.db)
        .await
        .unwrap();
    sqlx::query("UPDATE api_usage SET count = 1000")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert!(app
        .get_htmx("/title/movie/949/ratings")
        .await
        .body
        .contains("8,3"));
}

#[tokio::test]
async fn poster_proxy_caches_and_validates() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/t/p/w342/abc.jpg"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/jpeg")
                .set_body_bytes(vec![0xFF, 0xD8, 0xFF]),
        )
        .expect(1)
        .mount(&server)
        .await;
    let mut app = tmdb_app(&server, &[]).await;
    let r = app.get("/media/w342/abc.jpg").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r
        .headers
        .get("cache-control")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("immutable"));
    assert_eq!(
        app.get("/media/w342/abc.jpg").await.status,
        StatusCode::OK,
        "served from disk"
    );
    assert_eq!(
        app.get("/media/w342/..%2Fetc.jpg").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.get("/media/w9999/abc.jpg").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn collections_are_separate_from_watchlists() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/949"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_json()))
        .mount(&server)
        .await;
    let mut app = tmdb_app(&server, &[]).await;
    // A watchlist and a collection, both holding the title.
    app.post("/title/movie/949/watchlists", &[("name", "Ce mois-ci")])
        .await;
    app.post("/title/movie/949/collections", &[("name", "Polars cultes")])
        .await;
    let sheet = app.get("/title/movie/949/collections").await.body;
    assert!(sheet.contains("Polars cultes"));
    assert!(sheet.contains("aria-checked=\"true\""), "title is in it");
    // Each feature only lists its own kind.
    assert!(!app.get("/watchlists").await.body.contains("Polars cultes"));
    assert!(!app.get("/lists").await.body.contains("Ce mois-ci"));
    // The profile shows collections, never the private watchlists.
    let profile = app.get("/u/admin").await.body;
    assert!(profile.contains("Polars cultes"));
    assert!(!profile.contains("Ce mois-ci"));
    // Logging empties watchlists but keeps the title in collections.
    app.post(
        "/title/movie/949/log",
        &[("watched_on", "2026-12-01"), ("rating", "8")],
    )
    .await;
    let sheet = app.get("/title/movie/949/collections").await.body;
    assert!(sheet.contains("aria-checked=\"true\""));
    let wl = app.get("/title/movie/949/watchlists").await.body;
    assert!(!wl.contains("aria-checked=\"true\""));
    // Toggling off removes it from the collection.
    let id = sheet
        .split("/title/movie/949/collections/")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("collection row")
        .to_owned();
    app.post(
        &format!("/title/movie/949/collections/{id}"),
        &[("on", "0")],
    )
    .await;
    let sheet = app.get("/title/movie/949/collections").await.body;
    assert!(!sheet.contains("aria-checked=\"true\""));
}
