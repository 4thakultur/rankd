# CLAUDE.md — Rankd

## The project

**Rankd** is an **open-source, self-hosted Letterboxd clone** for **movies and TV shows**.

- Free, no ads, no telemetry.
- Runs on a homelab or any machine via **docker-compose**.
- Used mostly from a **mobile browser**, in particular through a **Safari bookmark added to the iOS home screen**. Launched that way, it must feel like a native app.
- UI inspired by **iOS 26**: Liquid Glass, rounded corners, Apple system typography.
- License: **AGPL-3.0**.

### Out of scope (do not implement)

- Import / export with Letterboxd.
- Fetching comments or reviews from any third-party service (Letterboxd, Trakt, TMDB…). The only reviews shown are those written by users of the instance.
- Scraping any website.
- Ranking titles against each other (pairwise duels, ordered top lists). Here "ranking" means **rating**, nothing else.
- "Where to watch" / streaming availability.
- Release / episode calendar and iCal feeds (removed on purpose).
- Per-season or per-episode ratings: a TV show is rated **as a whole**.
- Scrobbling or watch-history sync from Jellyfin / Plex. Jellyfin is used **for authentication only** (see below).
- Native apps.

## Tech stack

- **Rust** (2021 edition, stable toolchain).
- **Web**: `axum` + `tokio` + `tower-http`.
- **Rendering**: server-side HTML (`askama`) + **htmx** for interactivity. No SPA framework, no JS build step. Custom JS stays minimal and lives in static files.
- **Database**: SQLite via `sqlx` (compile-time checked queries, migrations in `migrations/`, WAL mode). Stay compatible with a future move to Postgres: standard SQL, no unnecessary SQLite-specific features.
- **Outbound HTTP**: `reqwest` with `rustls`, no OpenSSL.
- **Auth**: `argon2` (Argon2id), `totp-rs` (TOTP, RFC 6238), server-side sessions stored in the database (`tower-sessions` or equivalent).
- **Scheduled jobs** (backups, cache refresh): an internal `tokio` task, no external cron.
- **Config**: environment variables. No secrets in the repo or the image.
- **Logging**: `tracing`. **Errors**: `thiserror` inside modules, `anyhow` only in `main`.

## Data sources

Every external source goes through a **provider layer** (Rust traits): a source must be replaceable or disableable without touching the domain.

| Source | Usage | Access |
|---|---|---|
| **TMDB** | Movie and TV metadata: search, detail pages, posters, backdrops, cast, genres, runtime, release dates (configurable region, `FR` by default), show status and next episode date | Free API key provided by the instance (`TMDB_API_KEY`, required) |
| **Seerr** (or Jellyseerr / Overseerr) | Media requests for Jellyfin users: title status (available, pending, processing) and a "Request" action on the title page | Instance API key (`SEERR_URL` + `SEERR_API_KEY`, optional), acting as the user via `X-API-User`, mapped by Jellyfin user ID |
| **MDBList** | External ratings: **IMDb**, **Rotten Tomatoes (Tomatometer)**, **Popcornmeter** (RT audience score). Queried by TMDB ID | Free API key provided by the instance (`MDBLIST_API_KEY`, optional). Free tier: **1,000 requests / day** |

### Rules

- **Caching is mandatory** for every external response, with TTLs: TMDB metadata around 7 days, MDBList ratings around 3–7 days.
- **MDBList budget**: a daily request counter persisted in the database. When the quota is nearly used up, serve the cache even if stale, otherwise show "rating unavailable". Never call MDBList in a loop (e.g. for a list page): load ratings on demand on the detail page, or in a rate-limited background job.
- Without `MDBLIST_API_KEY`, the app works normally, just without external ratings.
- Exponential backoff on 429 / 5xx responses.
- **TMDB attribution** is mandatory (logo + notice on the "About" page). Every external rating shows its source.
- Posters go through a local proxy and cache (`/media/...`), so users' IP and referer don't leak to third-party CDNs, and to speed up display.

## Rating system (identical to Letterboxd)

The criteria are **exactly those of Letterboxd**, for movies and TV shows alike:

- **Rating**: **0.5 to 5 stars in half-star steps** (0.5 / 1 / 1.5 … / 5), optional. Stored in the database as an **integer from 1 to 10** (half stars) to avoid floats.
- **Like** (heart), independent of the rating.
- **Diary entry**: watch date, **rewatch** flag, **tags**, **review** (text, with a **spoiler** option).
- A title can have several diary entries (rewatches). The title's **current rating** is the most recent one.
- **Watchlists**: any number of user-named watchlists ("À voir", "Horror", "Fantasy"…), all renamable and deletable. There is **no built-in main watchlist**: a new user has none and creates their first one (from the Watchlists tab or inline from a title's watchlist sheet). Watchlists are private to their owner. Logging a title removes it from all of the user's watchlists.
- Personal **lists**, shown as **"Collections"** in the UI (ranked or unranked, with a text note per item). They stay separate from watchlists: public to members, not emptied when a title is logged.

Movies and TV shows share these mechanics but remain **two distinct types** in the model (`media_type`: `movie` | `tv`) and are kept separate in the UI (tabs or filters), stats and exports.

## Features

### MVP

1. **Search** for movies and TV shows (TMDB) and a **title detail page**: metadata, IMDb / RT / Popcornmeter ratings, average rating from the instance's users, reviews from the instance's users.
2. **Diary, ratings, likes, reviews, tags, watchlist, lists** (see above).
3. **Watchlists tab**: the user's watchlists (poster mosaic covers), with an empty state inviting them to create one when they have none; create / rename / delete, remove titles. On a title page, the two main buttons are **Rate** (sheet: stars, like, diary entry) and **Add to a watchlist** (sheet: pick one or more watchlists, create one inline). There is no "what should I watch tonight" random pick: it was removed on purpose.
4. **Multi-user** instance:
   - **Admin** / **user** roles.
   - Sign-up: admin invitation (single-use link), optional open sign-up (`ALLOW_SIGNUP`, `false` by default), or Jellyfin login.
   - Profiles visible within the instance, **following** other users, **activity feed**.
   - **Collaborative lists**: several editors, history of who added what.
   - Per-user privacy settings (profile visible to other members or not).
5. **TOTP 2FA** for local accounts (see Security).
6. **Jellyfin login**, supporting Jellyfin-side 2FA (see below).
7. **Automatic database backups** (see Deployment).
8. **Data export** in Rankd format (JSON + CSV), for portability. This is not a Letterboxd export.
9. **Discover** (Home tab): TMDB-curated rows, movies and shows kept separate: trending this week, in theaters / upcoming (by region), new shows, recent acclaimed titles, popular and well-rated titles by genre, all-time top rated, and "because you loved X" recommendations seeded from the user's likes and 4★+ ratings (titles already known to the user are hidden). Each row is loaded lazily by htmx so the page never waits on TMDB; every row has a paginated "see all" grid.

### Later (do not implement now, but do not block it)

- Personal stats and a **yearly recap** ("Rankd Wrapped"): hours watched, most-watched directors / actors, rating distribution, movies and shows kept separate. Store the required data from day one (watch date, cached runtime).

## Authentication

### Local accounts

- Passwords hashed with **Argon2id**.
- **TOTP 2FA** (authenticator app):
  - Enrollment: QR code + displayed secret, then confirmation with a first valid code.
  - TOTP secret **encrypted at rest** (AES-GCM or XChaCha20-Poly1305) with a key derived from `RANKD_SECRET_KEY`.
  - **10 single-use recovery codes**, shown once, stored hashed.
  - **Replay protection**: remember the last time step used and reject an already-consumed code. Tolerance of ±1 step.
  - The admin can **enforce 2FA** on all local accounts and reset a user's 2FA.
- The 2FA step is a separate screen, using a short-lived pre-authentication token (5 min). No full session is created before the second factor is validated.

### Jellyfin login (like Jellyseerr / Seerr)

Enabled by the admin (`JELLYFIN_URL`, plus settings in the admin UI). Users sign in with their Jellyfin account, without a Rankd password.

**Background to keep in mind**: Jellyfin **has no native 2FA**. 2FA is added by a **plugin** (e.g. the TOTP / "Jellyfin Security" plugin) or by an upstream **SSO** (OIDC plugin + Authelia / Authentik). Rankd must work in all of these cases **without ever depending on a plugin's internal API**.

Two sign-in methods to offer:

1. **Quick Connect (recommended, and the only one that works with SSO / OIDC)**:
   - Rankd calls `POST /QuickConnect/Initiate` and displays the **6-digit code**.
   - The user approves the code from a Jellyfin client where they are already signed in (so they have already passed Jellyfin's 2FA or SSO).
   - Rankd polls `GET /QuickConnect/Connect?secret=…` every 2–3 s (with a timeout), then calls `POST /Users/AuthenticateWithQuickConnect`.
   - The second factor is handled entirely by Jellyfin: this is intended.
   - If Quick Connect is disabled on the Jellyfin server, say so clearly and tell the admin how to enable it.
2. **Username + password** (`POST /Users/AuthenticateByName`):
   - If Jellyfin returns **401 with `twoFactorRequired: true`** (2FA plugin case), or any other response indicating that a second factor is required, **do not try to bypass or implement the plugin's challenge**. Automatically switch the user to **Quick Connect**, with an explicit message.
   - If the server only accepts SSO, hide this method (admin setting) and offer Quick Connect only.

**Rules for the Jellyfin integration**:

- Authorization header in the **modern format**: `Authorization: MediaBrowser Client="Rankd", Device="…", DeviceId="…", Version="…"`, plus `Token="…"` once authenticated. Do not rely on the `EnableLegacyAuthorization` option (disabled by default starting with Jellyfin 10.12). Always fill in `Client` / `Device` / `DeviceId` / `Version`, otherwise Jellyfin rejects the request.
- A stable `DeviceId` per browser (generated by Rankd, stored in the session).
- Rankd only needs the **identity**: fetch the Jellyfin `Id`, name and admin status, then **immediately revoke the Jellyfin token** (`POST /Sessions/Logout`). Never store a Jellyfin token long-term.
- Accounts are linked by **Jellyfin `Id`** (never by username, which can change).
- Admin settings: auto-create the Rankd account on first login (yes / no), restrict to Jellyfin admins or to an allowlist of users, avatar sync, **Jellyfin admins are Rankd admins** (on by default, synced at each Jellyfin sign-in; only Jellyfin-only accounts are ever demoted, never local ones).
- An existing Rankd account can be linked to (and unlinked from) a Jellyfin account in the settings.
- A Jellyfin-linked account has no local password. 2FA is delegated to Jellyfin. Users can still enable **Rankd's own TOTP 2FA** on top (defense in depth), and the admin can enforce it.
- If Jellyfin is unreachable: show a clear message. Local accounts, and at least one local admin, remain usable. **Always keep at least one local admin** so nobody can ever be locked out.
- Integration tests against a mocked Jellyfin (`wiremock`) covering: password success, `twoFactorRequired`, Quick Connect approved / expired / disabled, server unreachable.

## UI (inspired by iOS 26)

### Design

- **Liquid Glass**: translucent surfaces with `backdrop-filter: blur() saturate()`, a thin light border, soft shadows, subtle highlights. Use it for the **floating tab bar**, navigation bars, modal sheets, menus and floating buttons. Content (posters) scrolls underneath the glass.
- **Generous, consistent rounded corners** (CSS variables: `--radius-s/m/l/xl`). Cards, posters, pill-shaped buttons.
- **Typography**: `font-family: -apple-system, BlinkMacSystemFont, system-ui, "Segoe UI", Roboto, sans-serif;`. On iPhone this renders SF Pro. **Do not bundle SF Pro font files**: their license forbids it outside Apple platforms. iOS-style hierarchy: Large Titles. Page headers are **not sticky**: they scroll away with the content (no collapsing or reappearing top bar; the owner rejected both).
- **Icons**: an open-source set close to the SF Symbols style (e.g. Lucide), as inline SVG. **Do not use SF Symbols** (license) or any Apple logo or trademark.
- **Accent color: cinema red**, defined as CSS variables and used for primary buttons, filled stars, likes, the active tab and focus rings:
  ```css
  :root {
    --accent: #B3121F;          /* light mode: deep cinema red */
    --accent-pressed: #8E0E18;
    --accent-tint: rgb(179 18 31 / 0.12);
  }
  @media (prefers-color-scheme: dark) {
    :root {
      --accent: #E5383B;        /* dark mode: brighter red for contrast on dark backgrounds */
      --accent-pressed: #C1121F;
      --accent-tint: rgb(229 56 59 / 0.18);
    }
  }
  ```
  Check WCAG AA contrast of text on `--accent` (white text) and of `--accent` on the backgrounds, including on glass surfaces.
- **Dark and light modes** via `prefers-color-scheme`, all colors in CSS variables. Dark mode is the default look (cinema feel).
- **Accessibility**: respect `prefers-reduced-motion` and `prefers-reduced-transparency` (replace glass with opaque backgrounds), AA contrast including on glass (add a scrim if needed), touch targets of at least 44×44 px, keyboard navigation, ARIA labels.
- **Animations**: short spring-like transitions (CSS only), visual touch feedback (slight scale), sheets sliding up from the bottom.
- **Rating input**: a row of 5 stars with half stars, by tap and by finger drag, large touch control. No haptics on the web: compensate with an animation.

### App mode (iOS home screen)

- `manifest.webmanifest`: `"display": "standalone"`, `name`/`short_name` "Rankd", icons, `theme_color`, `background_color`.
- `<meta name="apple-mobile-web-app-capable" content="yes">`, `apple-mobile-web-app-status-bar-style` (`black-translucent`), `apple-mobile-web-app-title`, 180×180 `apple-touch-icon`.
- `viewport-fit=cover` + `env(safe-area-inset-*)` everywhere (notch, Dynamic Island, home indicator).
- **Bottom tab bar**: Home (Discover), Search, Watchlists ("À voir"), Profile. The activity feed lives at `/feed`, linked from the Home header.
- Internal navigation must **never open a new tab** (that would leave standalone mode). External links (IMDb, RT) explicitly open separately.
- Long-lived sessions with a persistent cookie (30-day sliding expiry), so users aren't asked to sign in on every launch from the home screen.
- htmx navigation with `hx-boost` / `hx-push-url`: correct handling of the back button and swipe-back gesture.
- Lazy-loaded posters, TMDB image sizes matched to the screen, blurred placeholders while loading.
- UI strings in **French** initially, centralized behind i18n keys.

## Security

- Session cookies `HttpOnly`, `Secure` (configurable for local dev), `SameSite=Lax`. Session ID regenerated after login and after 2FA.
- **CSRF** protection on every state-changing request, htmx included (token sent as a header via `hx-headers`).
- Headers: **strict CSP** (no inline scripts, htmx served locally, no CDN), `X-Content-Type-Options: nosniff`, `Referrer-Policy: same-origin`, `Permissions-Policy`, `frame-ancestors 'none'`.
- **Rate limiting** on login, 2FA, Quick Connect and sign-up. Progressive lockout per account and per IP. Generic error messages (no user enumeration).
- **Audit log** of security events: successful / failed logins, 2FA enabled / disabled, recovery code used, Jellyfin linking, admin actions. Viewable by the admin.
- Users can view and revoke their active sessions.
- Systematic escaping of all user content (reviews, lists). Reviews in plain text or restricted Markdown, no raw HTML.
- `RANKD_SECRET_KEY` (at least 32 random bytes) required at startup: refuse to start if it is missing or too short.
- API keys (TMDB, MDBList) are never exposed to the browser: every call goes through the backend.
- **Non-root** container, read-only filesystem except for the data volume. Rankd listens on HTTP behind the user's reverse proxy (TLS handled upstream). `X-Forwarded-*` headers honored only from trusted proxies (`TRUSTED_PROXIES`).

## Deployment

### Docker

- Multi-stage `Dockerfile`: build with `cargo-chef` (dependency caching), minimal final image (distroless or `debian:*-slim`), single binary with embedded static assets (`rust-embed` or equivalent).
- **Multi-arch** images: `amd64` + `arm64`.
- `docker-compose.yml`: one `rankd` service, a `./data` volume (SQLite database, image cache, backups). Healthcheck on `/healthz`.
- Migrations applied automatically at startup, with an automatic backup right before any migration.

### Automatic backups

- Consistent hot backup of SQLite (`VACUUM INTO` or the SQLite backup API), never a plain copy of the file while it is being written.
- Configurable schedule (`BACKUP_SCHEDULE`, daily by default) and **retention** (`BACKUP_RETENTION`, e.g. 7 daily + 4 weekly).
- Timestamped, compressed (`zstd`) files in `data/backups/` (configurable path, so it can point to a mounted NAS).
- Integrity check after each backup (`PRAGMA integrity_check` on the copy).
- Admin page: list of backups, manual trigger, download.
- **Restore** documented in the README (`rankd restore <file>` CLI command, run with the app stopped).
- Backups contain encrypted secrets (TOTP): the docs must state that `RANKD_SECRET_KEY` has to be backed up too, otherwise 2FA cannot be restored.

### Environment variables (documented `.env.example`)

```
RANKD_SECRET_KEY=        # required, 32+ random bytes
PUBLIC_URL=              # e.g. https://rankd.example.com
BIND_ADDR=0.0.0.0:8091
DATABASE_URL=sqlite:///data/rankd.db
TMDB_API_KEY=            # required
TMDB_REGION=FR
TMDB_LANGUAGE=fr-FR
MDBLIST_API_KEY=         # optional
ALLOW_SIGNUP=false
JELLYFIN_URL=            # optional, enables Jellyfin login
SEERR_URL=               # optional, with SEERR_API_KEY: requests for Jellyfin users
SEERR_API_KEY=
TRUSTED_PROXIES=
COOKIE_SECURE=true
BACKUP_SCHEDULE=daily
BACKUP_RETENTION=7d,4w
BACKUP_DIR=/data/backups
SOURCE_URL=              # source code link shown in the UI (AGPL), defaults to the official repo
RUST_LOG=info
```

First launch: if no admin exists, a setup screen creates the local admin account, with 2FA offered right away.

## Suggested layout

```
src/
  main.rs              # bootstrap, config, router, background jobs
  config.rs
  routes/              # axum handlers: auth, search, media, diary, lists, watchlists, users, admin
  domain/              # pure business types (Rating, DiaryEntry, MediaType…), no HTTP or DB
  db/                  # sqlx queries, repositories
  providers/
    tmdb.rs
    mdblist.rs
    jellyfin.rs        # authentication only
  auth/                # sessions, argon2, totp, recovery codes, rate limiting
  jobs/                # backups, cache refresh
  cache.rs
  crypto.rs            # encryption of secrets at rest
templates/             # askama
static/                # css (design system), minimal js, htmx, icons, manifest
migrations/
LICENSE                # AGPL-3.0 full text
```

## Commands

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
sqlx migrate run
cargo sqlx prepare          # after any change to an SQL query
docker compose up --build
```

## Conventions

- Code, identifiers and comments in **English**. UI in **French**, through i18n keys.
- `fmt` and `clippy` warning-free before every commit.
- No `unwrap()` / `expect()` outside tests and bootstrap.
- The `Rating` type wraps the 1–10 integer and rejects any other value (fallible constructor). Never handle a rating as a float in the domain.
- **License**: AGPL-3.0-only. Add the full text in `LICENSE`, set `license = "AGPL-3.0-only"` in `Cargo.toml`, and put an SPDX header (`// SPDX-License-Identifier: AGPL-3.0-only`) at the top of every source file. Since AGPL covers network use, the UI footer / "About" page must link to the source code repository (configurable `SOURCE_URL`, defaulting to the official repo). Only add dependencies whose licenses are AGPL-compatible (check with `cargo deny`).
- **Tests**:
  - Unit: domain (ratings, diary, watchlists), TOTP (window, replay protection), backup rotation.
  - Integration: TMDB / MDBList / Jellyfin providers mocked with `wiremock`. **No test calls a real external API.**
  - Routes: full auth flows (local, local + 2FA, recovery code, Jellyfin password, Jellyfin Quick Connect, fallback on `twoFactorRequired`).
- Dependencies: well-maintained, widely used crates; justify every addition. Run `cargo audit` and `cargo deny` in CI.
- Small, focused commits using Conventional Commits (`feat:`, `fix:`, `refactor:`…).

## Still to decide

- App icon.
