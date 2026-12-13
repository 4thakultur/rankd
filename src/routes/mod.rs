// SPDX-License-Identifier: AGPL-3.0-only
//! HTTP routes.

pub mod admin;
pub mod auth;
pub mod discover;
pub mod feed;
pub mod jellyfin;
pub mod lists;
pub mod media;
pub mod misc;
pub mod people;
pub mod requests;
pub mod settings;
pub mod users;
pub mod watchlists;

use axum::extract::DefaultBodyLimit;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::{get, post};
use axum::Router;
use tower_http::compression::CompressionLayer;
use tower_http::trace::TraceLayer;

use crate::state::AppState;
use crate::web;

pub fn router(state: AppState) -> Router {
    // Pages and actions: sessions + CSRF.
    let app = Router::new()
        .route("/", get(discover::home))
        .route("/discover/row", get(discover::row))
        .route("/discover/{kind}/{list}", get(discover::grid))
        .route("/feed", get(feed::feed))
        .route("/setup", get(auth::setup_form).post(auth::setup_submit))
        .route("/login", get(auth::login_form).post(auth::login_submit))
        .route(
            "/login/2fa",
            get(auth::two_factor_form).post(auth::two_factor_submit),
        )
        .route("/logout", post(auth::logout))
        .route("/signup", get(auth::signup_form).post(auth::signup_submit))
        .route("/login/jellyfin", post(jellyfin::password_login))
        .route("/login/quick-connect", post(jellyfin::quick_connect_start))
        .route(
            "/login/quick-connect/poll",
            get(jellyfin::quick_connect_poll),
        )
        .route("/search", get(media::search))
        .route("/title/{kind}/{tmdb_id}", get(media::title))
        .route("/person/{id}", get(people::person))
        .route(
            "/title/{kind}/{tmdb_id}/ratings",
            get(media::external_ratings),
        )
        .route(
            "/title/{kind}/{tmdb_id}/rate",
            get(media::rate_sheet).post(media::rate),
        )
        .route(
            "/title/{kind}/{tmdb_id}/request",
            get(requests::status).post(requests::request),
        )
        .route("/title/{kind}/{tmdb_id}/like", post(media::like))
        .route(
            "/title/{kind}/{tmdb_id}/watchlists",
            get(media::watchlist_sheet).post(media::watchlist_create),
        )
        .route(
            "/title/{kind}/{tmdb_id}/watchlists/{id}",
            post(media::watchlist_toggle),
        )
        .route(
            "/title/{kind}/{tmdb_id}/collections",
            get(lists::title_sheet).post(lists::title_create),
        )
        .route(
            "/title/{kind}/{tmdb_id}/collections/{id}",
            post(lists::title_toggle),
        )
        .route(
            "/title/{kind}/{tmdb_id}/log",
            get(media::log_form).post(media::log_submit),
        )
        .route("/diary/{id}/delete", post(media::delete_entry))
        .route(
            "/watchlists",
            get(watchlists::index).post(watchlists::create),
        )
        .route("/watchlists/new", get(watchlists::new_form))
        .route("/watchlists/{id}", get(watchlists::show))
        .route("/watchlists/{id}/edit", get(watchlists::edit_form))
        .route("/watchlists/{id}/rename", post(watchlists::rename))
        .route("/watchlists/{id}/delete", post(watchlists::delete))
        .route(
            "/watchlists/{id}/items/{kind}/{tmdb_id}/delete",
            post(watchlists::remove_item),
        )
        .route("/lists", get(lists::index).post(lists::create))
        .route("/lists/new", get(lists::new_form))
        .route("/lists/{id}", get(lists::show))
        .route(
            "/lists/{id}/edit",
            get(lists::edit_form).post(lists::update),
        )
        .route("/lists/{id}/delete", post(lists::delete))
        .route("/lists/{id}/items", post(lists::add_item))
        .route(
            "/lists/{id}/items/{item_id}/delete",
            post(lists::remove_item),
        )
        .route("/lists/{id}/items/{item_id}/note", post(lists::note_item))
        .route("/lists/{id}/items/{item_id}/move", post(lists::move_item))
        .route("/lists/{id}/editors", post(lists::add_editor))
        .route(
            "/lists/{id}/editors/{user_id}/delete",
            post(lists::remove_editor),
        )
        .route("/u/{username}", get(users::profile))
        .route("/u/{username}/avatar", get(users::avatar))
        .route("/u/{username}/diary", get(users::diary))
        .route("/u/{username}/likes", get(users::likes))
        .route("/u/{username}/follow", post(users::follow))
        .route("/members", get(users::members))
        .route(
            "/settings",
            get(settings::index).post(settings::save_profile),
        )
        .route("/settings/security", get(settings::security))
        .route(
            "/settings/security/password",
            post(settings::change_password),
        )
        .route("/settings/security/totp/start", post(settings::totp_start))
        .route(
            "/settings/security/totp/confirm",
            post(settings::totp_confirm),
        )
        .route(
            "/settings/security/totp/disable",
            post(settings::totp_disable),
        )
        .route(
            "/settings/security/recovery",
            post(settings::recovery_regenerate),
        )
        .route(
            "/settings/security/sessions/revoke",
            post(settings::revoke_session),
        )
        .route(
            "/settings/security/sessions/revoke-others",
            post(settings::revoke_others),
        )
        .route("/settings/jellyfin/unlink", post(jellyfin::unlink))
        .route("/settings/export.json", get(settings::export_json))
        .route("/settings/export.csv", get(settings::export_csv))
        .route("/admin", get(admin::index))
        .route("/admin/settings", post(admin::save_settings))
        .route("/admin/invitations", post(admin::create_invitation))
        .route("/admin/users/{id}/reset-2fa", post(admin::reset_2fa))
        .route("/admin/users/{id}/role", post(admin::set_role))
        .route("/admin/users/{id}/disable", post(admin::toggle_disabled))
        .route("/admin/backups", post(admin::backup_now))
        .route("/admin/backups/{name}", get(admin::download_backup))
        .route("/about", get(misc::about))
        .layer(from_fn(web::csrf_layer))
        .layer(from_fn(web::htmx_redirect_layer))
        .layer(from_fn_with_state(
            state.clone(),
            crate::auth::session::session_layer,
        ));

    // Stateless endpoints: no session row for health checks, assets, posters.
    let public = Router::new()
        .route("/healthz", get(misc::healthz))
        .route("/static/{*path}", get(web::static_file))
        .route("/manifest.webmanifest", get(web::manifest))
        .route("/media/{size}/{file}", get(misc::image));

    Router::new()
        .merge(app)
        .merge(public)
        .fallback(misc::not_found)
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(from_fn(web::security_headers))
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
