-- Keys can expire (unix seconds; NULL = never).
ALTER TABLE virtual_keys ADD COLUMN expires_at INTEGER;

-- Upstreams added in the admin UI (the config file's [[upstream]] blocks stay read-only).
CREATE TABLE upstreams (
    id                 INTEGER PRIMARY KEY,
    name               TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    base_url           TEXT    NOT NULL,
    api_key_enc        TEXT,                 -- "v1:" + hex(nonce || XChaCha20-Poly1305 ciphertext); NULL = none
    api_key_hint       TEXT,                 -- last 4 characters, to recognize the key in the UI
    max_sessions       INTEGER NOT NULL,
    session_idle_secs  INTEGER NOT NULL,
    queue_max          INTEGER NOT NULL,
    queue_timeout_secs INTEGER NOT NULL,
    read_timeout_secs  INTEGER NOT NULL,
    created_at         INTEGER NOT NULL,
    updated_at         INTEGER NOT NULL
);

-- Generation speed: only streamed, successful answers count, and only the time from the first
-- to the last chunk (the model generating), never idle time or the queue.
ALTER TABLE request_log ADD COLUMN ttft_ms INTEGER;   -- request sent -> first chunk
ALTER TABLE request_log ADD COLUMN gen_ms  INTEGER;   -- first chunk -> last chunk

ALTER TABLE usage_daily ADD COLUMN gen_tokens  INTEGER NOT NULL DEFAULT 0;  -- completion tokens after the first
ALTER TABLE usage_daily ADD COLUMN gen_ms_sum  INTEGER NOT NULL DEFAULT 0;
ALTER TABLE usage_daily ADD COLUMN ttft_ms_sum INTEGER NOT NULL DEFAULT 0;
ALTER TABLE usage_daily ADD COLUMN ttft_count  INTEGER NOT NULL DEFAULT 0;
