-- Limits count what a request really cost, also when the upstream gave no usage.
-- usage_estimated: the token counts are the gateway's estimate (4 bytes per token), because
--   the request ended without a usage report (client gone, upstream without usage).
-- counted: the request counts towards its key's limits (it was forwarded and did not fail
--   upstream; a request the client abandoned after it was forwarded counts as well).
ALTER TABLE request_log ADD COLUMN usage_estimated INTEGER NOT NULL DEFAULT 0;
ALTER TABLE request_log ADD COLUMN counted         INTEGER NOT NULL DEFAULT 0;

-- Rows from before: successful requests counted.
UPDATE request_log SET counted = 1 WHERE status < 400;
