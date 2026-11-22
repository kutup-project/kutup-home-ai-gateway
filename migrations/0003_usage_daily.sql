-- Usage per day, key and model, kept after request_log rows are pruned (log_retention_days).
-- Days are in the server's local time. key_id 0 = no key / key deleted later keeps its id.
CREATE TABLE usage_daily (
    day               TEXT    NOT NULL,             -- YYYY-MM-DD
    key_id            INTEGER NOT NULL DEFAULT 0,
    model             TEXT    NOT NULL,             -- upstream/model
    requests          INTEGER NOT NULL DEFAULT 0,
    errors            INTEGER NOT NULL DEFAULT 0,   -- status >= 400
    prompt_tokens     INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    latency_ms_sum    INTEGER NOT NULL DEFAULT 0,
    latency_count     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (day, key_id, model)
);

-- Backfill from what the request log still holds.
INSERT INTO usage_daily (day, key_id, model, requests, errors, prompt_tokens, completion_tokens, latency_ms_sum, latency_count)
SELECT date(started_at / 1000, 'unixepoch', 'localtime'), COALESCE(key_id, 0), upstream || '/' || model,
       COUNT(*), SUM(status >= 400), COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0),
       COALESCE(SUM(latency_ms), 0), COUNT(latency_ms)
FROM request_log
GROUP BY 1, 2, 3;
