# kutup-ai-gateway

Part of **Kutup Home**: self-hosted apps for the home that do not need Kutup's end-to-end encryption — one static binary + web UI each, one sign-in through kutup-home-accounts.

An OpenAI-compatible gateway in front of self-hosted inference servers (vLLM, llama.cpp, any
`/v1` API), with virtual keys, **session slots with a fair queue**, a request log and an admin UI.

- **API** (`src/`): Rust, axum + tokio + sqlx (SQLite) + reqwest.
- **Admin UI** (`web/`): React + TypeScript + Vite on Kutup's UI kit, English/Turkish.

## What it does

- `/v1/chat/completions`, `/v1/completions`, `/v1/embeddings`: forwarded unchanged apart from the
  model name; streams are passed through as they arrive. Models are addressed as `upstream/model`
  (e.g. `local/model-a`).
- `/v1/models`: the models the key may use, with `context_length` (vLLM's `max_model_len`, or
  the configured value).
- **Virtual keys** (`Authorization: Bearer kag-…`): stored as SHA-256 only, shown once; allowed
  models and limits (tokens / requests per hour, 24 h, 7 days, 30 days) per key.
- **Session slots per upstream**: at most `max_sessions` sessions are served at once. A session is
  the key plus the client's `X-Session-Id` header (one per key without it). A session keeps its slot
  until it has been idle for `session_idle_secs`, so its prompt cache stays warm; other sessions
  wait in FIFO order (`queue_max`, `queue_timeout_secs`). While a streaming request waits, the client
  receives SSE comments (`: queued position=N`, then keep-alives) — OpenAI clients ignore them.
- **Request log** with tokens, latency and queue time; pruned after `log_retention_days`.
- **Endpoints from the admin UI** (Models → Add endpoint): name, base URL, optional API key and
  slot/queue settings, stored in the database; the config file's `[[upstream]]` blocks stay
  read-only. Endpoint API keys are encrypted (XChaCha20-Poly1305) with a key file
  (`secret_key_file`, default `secret.key` next to the database, created on first start, mode
  0600). Back it up together with the database, or re-enter the endpoint keys after a restore.
- **Per-key model access**: a key may list single models (`api/gpt-4`) or whole endpoints
  (`api/*`, including models added later).
- **Key expiry**: optional date; after it the key is refused with 403 ("this API key has expired").
- **Generation speed** per model and key: tokens per second from the first to the last streamed
  chunk of successful answers, plus time to first token. Idle time, the queue and non-streamed
  answers are not counted.
- **Admin UI**: live slots and queue (release an idle slot), usage by key and model, error list,
  keys (create / edit / rotate / disable), request log, models per upstream, admins, settings.

## Development

```sh
cp config.example.toml config.toml        # listen 127.0.0.1:18095, local db, cookie_secure = false
cargo run -- create-admin alice config.toml
cargo run -- config.toml
cd web && pnpm install && pnpm dev        # http://localhost:5173, /api proxied to :18095
```

Checks: `cargo test`, `cargo clippy --all-targets`, `pnpm -C web typecheck`.

## Build and deploy

```sh
pnpm -C web install --frozen-lockfile && pnpm -C web build
cargo build --release --target x86_64-unknown-linux-musl
install -m 755 target/x86_64-unknown-linux-musl/release/kutup-ai-gateway /usr/local/bin/
install -d /usr/local/share/kutup-ai-gateway && cp -r web/dist /usr/local/share/kutup-ai-gateway/web
install -d /etc/kutup-ai-gateway && install -m 644 config.toml /etc/kutup-ai-gateway/config.toml
install -m 644 deploy/kutup-ai-gateway.service /etc/systemd/system/
systemctl daemon-reload && systemctl enable --now kutup-ai-gateway
kutup-ai-gateway create-admin alice /etc/kutup-ai-gateway/config.toml
```

With `DynamicUser`, run admin commands as root with the service stopped
(the database is `/var/lib/private/kutup-ai-gateway/`).

## License

**AGPL-3.0-only** — Copyright (c) 2026 Alperen Albayrak. See [LICENSE](LICENSE).

The Kutup name and logo are not granted by the AGPL; see [TRADEMARK.md](https://github.com/kutupbt/kutup/blob/main/TRADEMARK.md) in the main repository.
