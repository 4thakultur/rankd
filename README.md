# Rankd

A free, self-hosted alternative to Letterboxd for **movies and TV shows**. No ads, no telemetry. Built for the phone: add it to your iPhone home screen and it behaves like a native app.

- Ratings from ½ to 5 stars, likes, diary with rewatches, tags and reviews (with spoiler warnings)
- **Watchlists**: as many private to-watch lists as you like (À voir, Horror, Fantasy…), in their own tab
- **Collections**: ranked or unranked lists with notes, shared with members, optionally collaborative
- **Discover**: trending, in theaters, new shows, top rated and "because you loved…" rows from TMDB
- Multi-user: invitations, following, activity feed, per-user privacy
- Local accounts with **TOTP 2FA** and recovery codes, or **Jellyfin** sign-in (Quick Connect works with Jellyfin 2FA plugins and SSO)
- IMDb, Rotten Tomatoes Tomatometer and Popcornmeter ratings (via MDBList, optional)
- Automatic, compressed and integrity-checked database backups
- Export your data (JSON + CSV)

Rust (axum, askama, htmx, SQLite), shipped as a single binary.

## Quick start (Docker)

```bash
git clone https://github.com/4thakultur/rankd && cd rankd
cp .env.example .env
# Fill in RANKD_SECRET_KEY (openssl rand -base64 48), TMDB_API_KEY, PUBLIC_URL
mkdir data
docker compose up -d --build
```

Rankd listens on port **8091**, published on `127.0.0.1` only. Put it behind your reverse proxy (Caddy, Traefik, nginx…) for HTTPS, pointing at `127.0.0.1:8091`. If the proxy runs on another machine, change the `ports:` line in `docker-compose.yml` to that LAN address. Never publish on `0.0.0.0`: Docker-published ports bypass host firewalls. Set `TRUSTED_PROXIES` to your proxy's address so the real client IPs are used for rate limiting and the audit log (Rankd logs a warning when it sees a proxy it wasn't told about). For local testing over plain HTTP, set `COOKIE_SECURE=false`.

**First launch:** the setup screen asks for a one-time **setup code**, printed in the logs at startup, so nobody else can claim your fresh instance as admin:

```bash
docker compose logs rankd | grep setup
```

Open the link it shows (`<PUBLIC_URL>/setup?token=…`) and create the local admin account. 2FA is offered right away.

Keep `.env` and `data/` private (`chmod 600 .env`, `chmod 700 data`): they hold `RANKD_SECRET_KEY`, the database and the backups. Rankd creates the database and backups owner-only.

The container runs as `${RANKD_UID:-1000}:${RANKD_GID:-1000}` with a read-only filesystem. `./data` must be writable by that user.

### iPhone

In Safari, open your instance, tap **Share › Add to Home Screen**. Sessions last 30 days (sliding), so you stay signed in.

## Configuration

Everything is set through environment variables. See [`.env.example`](.env.example) for the full list.

| Variable | Required | Notes |
|---|---|---|
| `RANKD_SECRET_KEY` | yes | At least 32 random bytes. Encrypts 2FA secrets. **Back it up.** |
| `TMDB_API_KEY` | yes | Free key from themoviedb.org (v3 key or v4 token) |
| `PUBLIC_URL` | recommended | Used in invitation links |
| `MDBLIST_API_KEY` | no | External ratings. Without it, Rankd works without them |
| `JELLYFIN_URL` | no | Enables Jellyfin sign-in |
| `SEERR_URL`, `SEERR_API_KEY` | no | Lets Jellyfin users request titles through Seerr (also Jellyseerr / Overseerr) |
| `ALLOW_SIGNUP` | no | `false` by default: admin invitations only |

## Backups and restore

Rankd takes a consistent hot backup (`VACUUM INTO`), checks it with `PRAGMA integrity_check`, compresses it with zstd and keeps it in `BACKUP_DIR` (`/data/backups` by default; it can point to a mounted NAS). The schedule (`BACKUP_SCHEDULE`) and retention (`BACKUP_RETENTION`, e.g. `7d,4w`) are configurable. A backup is also taken automatically right before any database migration. Admins can list, trigger and download backups from the Administration page.

> **Important:** backups contain encrypted 2FA secrets. Keep a copy of `RANKD_SECRET_KEY` with them. Without the same key, 2FA cannot be restored (users would need an admin to reset it).

To restore, **stop the app first**, then:

```bash
docker compose stop rankd
docker compose run --rm rankd restore /data/backups/rankd-20261212-030000.db.zst
docker compose start rankd
```

Outside Docker: `DATABASE_URL=sqlite:///path/to/rankd.db rankd restore <file>`.

## Jellyfin sign-in

Set `JELLYFIN_URL`. Rankd uses Jellyfin **for identity only**: it reads the user's ID, name and admin status, then immediately revokes the Jellyfin token. Accounts are linked by Jellyfin user ID.

- **Quick Connect** (recommended): Rankd shows a 6-digit code to approve from any Jellyfin app where you're signed in. This is the only method that works with SSO (OIDC), and it works with 2FA plugins, since Jellyfin handles the second factor. Enable it in Jellyfin's dashboard under **General › Quick Connect**.
- **Username + password**: if Jellyfin asks for a second factor, Rankd switches to Quick Connect automatically. If your server only accepts SSO, disable this method in Rankd's admin settings.

Admin settings: auto-create accounts, restrict to Jellyfin admins or to an allowlist, enforce Rankd's own TOTP on top.

Jellyfin administrators are Rankd administrators (admin setting, on by default). The role is synced at each Jellyfin sign-in: Jellyfin admins are promoted, and a Jellyfin-only account (no Rankd password) that is no longer a Jellyfin admin goes back to user. Local accounts keep the role set in Rankd, so the sync can never demote your local admin. At least one local admin always remains, so you can't get locked out if Jellyfin is down.

## Requests through Seerr

Set `SEERR_URL` and `SEERR_API_KEY` (Seerr › Settings › General › API Key). Users signed in with Jellyfin, or with a local account linked to Jellyfin, then get a request card under the two main buttons of every title page. It shows whether the title is available, pending or being downloaded, and has a **Demander** button. Shows are requested in full: every season not already requested.

Rankd finds the user's Seerr account by **Jellyfin user ID** and sends the request **as that user** (`X-API-User`), so Seerr applies their own permissions, auto-approval and quotas. Rankd never falls back to Seerr's admin account. Seerr creates a Jellyfin user's account the first time they sign in to Seerr (or when an admin imports them); until then, Rankd tells them to sign in to Seerr once. Local accounts that aren't linked to Jellyfin don't see the card.

## Development

`cargo run` loads `.env` from the project directory (variables already set in your shell take precedence). For local runs, point the paths at a local folder instead of the container's `/data`, and allow cookies over plain HTTP:

```bash
cp .env.example .env
# then in .env:
#   RANKD_SECRET_KEY=<openssl rand -base64 48>
#   TMDB_API_KEY=<your key>
#   PUBLIC_URL=http://localhost:8091
#   DATABASE_URL=sqlite://./data/rankd.db
#   DATA_DIR=./data
#   BACKUP_DIR=./data/backups
#   COOKIE_SECURE=false
mkdir -p data
cargo run
```

Queries are checked at compile time. The macros read their database from `SQLX_DATABASE_URL` (see `sqlx.toml`), never from the app's `DATABASE_URL`, so your `.env` can't break the build. Without `SQLX_DATABASE_URL`, builds use the committed `.sqlx/` metadata. When you change a query:

```bash
cargo install sqlx-cli --no-default-features --features sqlite,rustls,sqlx-toml
export SQLX_DATABASE_URL=sqlite://$PWD/data/sqlx-dev.db
sqlx database create && sqlx migrate run
cargo sqlx prepare -- --all-targets
```

Before committing:

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
```

No test calls a real external API: TMDB, MDBList, Jellyfin and Seerr are mocked with `wiremock`.

## Security

Please report vulnerabilities privately, as described in [SECURITY.md](SECURITY.md).

## Credits and license

Metadata and images from [TMDB](https://www.themoviedb.org). This product uses the TMDB API but is not endorsed or certified by TMDB. External ratings from [MDBList](https://mdblist.com). Icons drawn in the style of [Lucide](https://lucide.dev).

Rankd is free software under the [GNU AGPL-3.0](LICENSE). If you run a modified version for others, you must offer them its source code. The "Source code" link in the footer points to `SOURCE_URL`.
