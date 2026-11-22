-- Admin accounts for the web UI.
CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    username      TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT    NOT NULL,          -- argon2id PHC string
    is_admin      INTEGER NOT NULL DEFAULT 1,
    disabled      INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    last_login_at INTEGER
);

CREATE TABLE sessions (
    token_hash TEXT    PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    last_seen  INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX sessions_user ON sessions (user_id);

-- Virtual keys clients use as "Authorization: Bearer kag-...". Only a SHA-256 is stored.
CREATE TABLE virtual_keys (
    id              INTEGER PRIMARY KEY,
    name            TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    key_hash        TEXT    NOT NULL UNIQUE,
    key_prefix      TEXT    NOT NULL,        -- first characters, to recognize a key in the UI
    enabled         INTEGER NOT NULL DEFAULT 1,
    allowed_models  TEXT,                    -- JSON array of "upstream/model"; NULL = all
    hour_tokens     INTEGER,                 -- limits; NULL = none
    day_tokens      INTEGER,
    week_tokens     INTEGER,
    month_tokens    INTEGER,                 -- rolling 30 days
    hour_requests   INTEGER,
    day_requests    INTEGER,
    week_requests   INTEGER,
    month_requests  INTEGER,
    note            TEXT,
    created_at      INTEGER NOT NULL,
    last_used_at    INTEGER
);

-- One row per proxied request.
CREATE TABLE request_log (
    id                INTEGER PRIMARY KEY,
    key_id            INTEGER REFERENCES virtual_keys (id) ON DELETE SET NULL,
    upstream          TEXT    NOT NULL,
    model             TEXT    NOT NULL,      -- upstream model name (without the upstream prefix)
    endpoint          TEXT    NOT NULL,      -- chat/completions, completions, embeddings
    stream            INTEGER NOT NULL,
    session           TEXT,                  -- slot session id
    end_user          TEXT,                  -- the request's "user" field
    started_at        INTEGER NOT NULL,      -- unix ms
    queued_ms         INTEGER NOT NULL DEFAULT 0,
    latency_ms        INTEGER,               -- time to the end of the response
    status            INTEGER NOT NULL,      -- HTTP status returned to the client
    error             TEXT,
    prompt_tokens     INTEGER,
    completion_tokens INTEGER
);
CREATE INDEX request_log_started ON request_log (started_at);
CREATE INDEX request_log_key_started ON request_log (key_id, started_at);
