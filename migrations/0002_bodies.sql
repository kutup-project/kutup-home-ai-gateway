-- Optional full content of requests and responses, per key (off by default).
ALTER TABLE virtual_keys ADD COLUMN log_bodies INTEGER NOT NULL DEFAULT 0;

CREATE TABLE request_bodies (
    log_id     INTEGER PRIMARY KEY REFERENCES request_log (id) ON DELETE CASCADE,
    request    TEXT    NOT NULL,          -- JSON body as forwarded (model name without the upstream)
    response   TEXT,                      -- answer text
    reasoning  TEXT,                      -- model thinking, if any
    tool_calls TEXT,                      -- JSON array of {name, arguments}
    truncated  INTEGER NOT NULL DEFAULT 0 -- 1 = cut at body_max_bytes
);
