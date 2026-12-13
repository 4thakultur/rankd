-- SPDX-License-Identifier: AGPL-3.0-only
-- Initial schema. Timestamps are unix epoch seconds (INTEGER), calendar dates are
-- ISO-8601 'YYYY-MM-DD' strings. Keep to standard SQL for a future Postgres port.

CREATE TABLE users (
    id                  INTEGER PRIMARY KEY,
    username            TEXT NOT NULL UNIQUE,
    display_name        TEXT NOT NULL,
    password_hash       TEXT,                     -- NULL for Jellyfin-only accounts
    role                TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('admin', 'user')),
    jellyfin_id         TEXT UNIQUE,
    totp_secret_enc     BLOB,                     -- XChaCha20-Poly1305(nonce || ciphertext)
    totp_enabled        INTEGER NOT NULL DEFAULT 0,
    totp_last_step      INTEGER,                  -- replay protection
    profile_public      INTEGER NOT NULL DEFAULT 1, -- visible to other members
    disabled            INTEGER NOT NULL DEFAULT 0,
    created_at          INTEGER NOT NULL,
    updated_at          INTEGER NOT NULL
);

CREATE TABLE recovery_codes (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash   TEXT NOT NULL,
    used_at     INTEGER
);
CREATE INDEX recovery_codes_user ON recovery_codes(user_id);

-- Server-side sessions of signed-in users. Anonymous visitors get no row: their CSRF token
-- and Jellyfin DeviceId are derived from the cookie.
CREATE TABLE sessions (
    id_hash       TEXT PRIMARY KEY,               -- SHA-256 of the cookie value
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    csrf_token    TEXT NOT NULL,
    device_id     TEXT NOT NULL,
    user_agent    TEXT,
    ip            TEXT,
    created_at    INTEGER NOT NULL,
    last_seen_at  INTEGER NOT NULL,
    expires_at    INTEGER NOT NULL
);
CREATE INDEX sessions_user ON sessions(user_id);
CREATE INDEX sessions_expires ON sessions(expires_at);

-- Short-lived token between password check and second factor. No session is created before 2FA.
CREATE TABLE preauth_tokens (
    token_hash  TEXT PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at  INTEGER NOT NULL
);

CREATE TABLE invitations (
    id          INTEGER PRIMARY KEY,
    token_hash  TEXT NOT NULL UNIQUE,
    created_by  INTEGER REFERENCES users(id) ON DELETE SET NULL,
    role        TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('admin', 'user')),
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    used_at     INTEGER,
    used_by     INTEGER REFERENCES users(id) ON DELETE SET NULL
);

-- Admin-editable instance settings (key/value).
CREATE TABLE settings (
    key    TEXT PRIMARY KEY,
    value  TEXT NOT NULL
);

CREATE TABLE audit_log (
    id          INTEGER PRIMARY KEY,
    at          INTEGER NOT NULL,
    event       TEXT NOT NULL,
    user_id     INTEGER REFERENCES users(id) ON DELETE SET NULL,
    actor_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    ip          TEXT,
    detail      TEXT
);
CREATE INDEX audit_log_at ON audit_log(at);

-- Generic cache for external API responses.
CREATE TABLE api_cache (
    provider    TEXT NOT NULL,
    cache_key   TEXT NOT NULL,
    body        TEXT NOT NULL,
    fetched_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    PRIMARY KEY (provider, cache_key)
);

-- Daily request counter per provider (MDBList budget).
CREATE TABLE api_usage (
    provider  TEXT NOT NULL,
    day       TEXT NOT NULL,
    count     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (provider, day)
);

-- Local copy of title metadata, so lists, diary and stats never need an API call.
CREATE TABLE media (
    id                  INTEGER PRIMARY KEY,
    media_type          TEXT NOT NULL CHECK (media_type IN ('movie', 'tv')),
    tmdb_id             INTEGER NOT NULL,
    title               TEXT NOT NULL,
    original_title      TEXT,
    year                INTEGER,
    overview            TEXT,
    poster_path         TEXT,
    backdrop_path       TEXT,
    runtime_minutes     INTEGER,                  -- movie runtime or typical episode runtime
    genres              TEXT NOT NULL DEFAULT '[]', -- JSON array of {id, name}
    release_date        TEXT,                     -- first release / first air date
    theatrical_date     TEXT,                     -- regional theatrical release
    digital_date        TEXT,                     -- regional digital release
    status              TEXT,                     -- TMDB status (Released, Returning Series, Ended, Canceled…)
    next_episode_date   TEXT,
    next_episode_label  TEXT,                     -- e.g. "S02E05"
    imdb_id             TEXT,
    directors           TEXT NOT NULL DEFAULT '[]', -- JSON array of names (for future stats)
    fetched_at          INTEGER NOT NULL,
    UNIQUE (media_type, tmdb_id)
);

CREATE TABLE external_ratings (
    media_id      INTEGER PRIMARY KEY REFERENCES media(id) ON DELETE CASCADE,
    imdb          INTEGER,                        -- IMDb rating x10 (e.g. 78 = 7.8)
    imdb_votes    INTEGER,
    tomatometer   INTEGER,                        -- percent
    popcornmeter  INTEGER,                        -- percent
    fetched_at    INTEGER NOT NULL
);

-- Current per-user state for a title.
CREATE TABLE user_media (
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    media_id     INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    rating       INTEGER CHECK (rating BETWEEN 1 AND 10), -- half stars
    liked        INTEGER NOT NULL DEFAULT 0,
    watched      INTEGER NOT NULL DEFAULT 0,
    updated_at   INTEGER NOT NULL,
    PRIMARY KEY (user_id, media_id)
);

-- Any number of private, user-named watchlists per user. Logging a title empties it from all of them.
CREATE TABLE watchlists (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
CREATE INDEX watchlists_user ON watchlists(user_id);

CREATE TABLE watchlist_items (
    watchlist_id  INTEGER NOT NULL REFERENCES watchlists(id) ON DELETE CASCADE,
    media_id      INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    added_at      INTEGER NOT NULL,
    PRIMARY KEY (watchlist_id, media_id)
);
CREATE INDEX watchlist_items_media ON watchlist_items(media_id);

CREATE TABLE diary_entries (
    id              INTEGER PRIMARY KEY,
    user_id         INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    media_id        INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    watched_on      TEXT NOT NULL,                -- YYYY-MM-DD
    rating          INTEGER CHECK (rating BETWEEN 1 AND 10),
    liked           INTEGER NOT NULL DEFAULT 0,
    rewatch         INTEGER NOT NULL DEFAULT 0,
    review          TEXT,
    spoiler         INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX diary_user_date ON diary_entries(user_id, watched_on);
CREATE INDEX diary_media ON diary_entries(media_id);

CREATE TABLE diary_tags (
    entry_id  INTEGER NOT NULL REFERENCES diary_entries(id) ON DELETE CASCADE,
    tag       TEXT NOT NULL,
    PRIMARY KEY (entry_id, tag)
);

-- Personal lists, shown as "Collections" in the UI.
CREATE TABLE lists (
    id           INTEGER PRIMARY KEY,
    owner_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    description  TEXT,
    ranked       INTEGER NOT NULL DEFAULT 0,
    collaborative INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);

CREATE TABLE list_items (
    id        INTEGER PRIMARY KEY,
    list_id   INTEGER NOT NULL REFERENCES lists(id) ON DELETE CASCADE,
    media_id  INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    position  INTEGER NOT NULL,
    note      TEXT,
    added_by  INTEGER REFERENCES users(id) ON DELETE SET NULL,
    added_at  INTEGER NOT NULL,
    UNIQUE (list_id, media_id)
);

CREATE TABLE list_editors (
    list_id  INTEGER NOT NULL REFERENCES lists(id) ON DELETE CASCADE,
    user_id  INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (list_id, user_id)
);

CREATE TABLE list_history (
    id        INTEGER PRIMARY KEY,
    list_id   INTEGER NOT NULL REFERENCES lists(id) ON DELETE CASCADE,
    user_id   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    action    TEXT NOT NULL,                      -- 'add' | 'remove' | 'note' | 'move'
    media_id  INTEGER REFERENCES media(id) ON DELETE SET NULL,
    at        INTEGER NOT NULL
);

CREATE TABLE follows (
    follower_id  INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    followee_id  INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (follower_id, followee_id)
);

CREATE TABLE activity (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL,                    -- 'diary' | 'rating' | 'like' | 'list_add' | 'review'
    media_id    INTEGER REFERENCES media(id) ON DELETE CASCADE,
    entry_id    INTEGER REFERENCES diary_entries(id) ON DELETE CASCADE,
    list_id     INTEGER REFERENCES lists(id) ON DELETE CASCADE,
    rating      INTEGER,
    at          INTEGER NOT NULL
);
CREATE INDEX activity_user_at ON activity(user_id, at);

-- Profile pictures, synced from Jellyfin at sign-in. Stored in the database so backups are
-- complete; `version` is a content hash used to bust browser caches.
CREATE TABLE user_avatars (
    user_id      INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    content_type TEXT NOT NULL,
    data         BLOB NOT NULL,
    version      TEXT NOT NULL,
    updated_at   INTEGER NOT NULL
);
