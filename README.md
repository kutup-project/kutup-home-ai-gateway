<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/gateway-dark.png" />
  <img src="docs/screenshots/gateway.png" alt="Kutup Home AI Gateway: live slots and usage per key" width="900" />
</picture>

# kutup-home-ai-gateway

**Virtual API keys, fair session slots and usage tracking in front of your own inference servers.**

![Rust](https://img.shields.io/badge/Rust-1.94-000000?logo=rust) ![React](https://img.shields.io/badge/React-18-61DAFB?logo=react) ![TypeScript](https://img.shields.io/badge/TypeScript-7-3178C6?logo=typescript) ![SQLite](https://img.shields.io/badge/SQLite-embedded-003B57?logo=sqlite) ![License](https://img.shields.io/badge/License-AGPL--3.0--only-green)

</div>

---

An OpenAI-compatible gateway that sits in front of self-hosted inference servers (vLLM,
llama.cpp, or any other server with an OpenAI-style `/v1` API). Clients get **virtual API
keys** with model access rules and usage limits; each inference server gets **session slots
with a fair queue**, so a few long-running agent sessions share one GPU without evicting each
other's prompt cache; every request is logged with its token usage; and an admin web UI shows
live slots, usage, keys and the request log. It is one static binary, one SQLite file and a
folder of static files.

It is part of **Kutup Home**, a set of self-hosted apps for the home by the author of
[Kutup](https://github.com/kutup-project/kutup). Each app can be used on its own; this one needs
none of the others. If you run kutup-home-account (or any OpenID Connect provider), admins
can sign in through it; otherwise they sign in with a passphrase.

> **Status:** early (0.1.x). It runs the author's home setup every day, with a handful of
> clients and at most a few parallel requests. It has not been load-tested or independently
> audited; the configuration and the admin API may still change between versions.

> **Names.** The repository is `kutup-home-ai-gateway`. The program, its systemd unit, its
> directories and its environment variable are still called `kutup-ai-gateway`
> (`/usr/local/bin/kutup-ai-gateway`, `/etc/kutup-ai-gateway/`, `/var/lib/kutup-ai-gateway/`,
> `KUTUP_AI_GATEWAY_CONFIG`). That is intended: existing installations keep working.

- **Gateway** (`src/`): Rust — axum, tokio, sqlx (SQLite), reqwest. The OpenID Connect
  client is the crate [kutup-home-oidc-client](https://github.com/kutup-project/kutup-home-oidc-client),
  shared with the other Kutup Home apps.
- **Admin UI** (`web/`): React, TypeScript, Vite; English and Turkish.

## What it does

- `/v1/chat/completions`, `/v1/completions`, `/v1/embeddings`: forwarded unchanged apart from
  the model name; streams are passed through as they arrive. Models are addressed as
  `upstream/model` (e.g. `local/model-a`); a bare model name works when exactly one upstream
  lists it.
- `/v1/models`: the models the key may use, with `context_length` (vLLM's `max_model_len`,
  or the configured value).
- **Virtual keys**, **session slots**, **limits**: see "Using the API" below.
- **Request log** with tokens, latency and queue time, pruned after `log_retention_days`;
  daily totals per key and model are kept beyond that.
- **Endpoints from the admin UI** (Models → Add endpoint): name, base URL, optional API key
  and slot/queue settings, stored in the database; the config file's `[[upstream]]` blocks
  stay read-only there. Endpoint API keys are encrypted (XChaCha20-Poly1305) with a key file
  (`secret_key_file`).
- **Generation speed** per model and key: tokens per second from the first to the last
  streamed chunk of successful answers, plus time to first token. Idle time, the queue,
  non-streamed answers and answers without a usage report are not counted.
- **App switcher** (with `[oidc]` and kutup-home-account): a menu next to the account menu
  with every app the signed-in person may open. The server asks kutup-home-account with this
  app's client secret, for users linked to an account that has signed in to this app at least
  once, however the current session began. A change there shows within a minute, on the next
  page load. When accounts cannot answer, the last list stays for up to 15 minutes, then the
  menu is empty; the app itself is unaffected.
- **Admin UI**: live slots and queue (release an idle slot), usage by key and model, error
  list, keys (create / edit / rotate / disable), request log, models per upstream, admins,
  settings.

## Using the API

Point any OpenAI-compatible client at `https://<your host>/v1` with a virtual key.

```sh
curl https://llm.example.com/v1/chat/completions \
  -H "Authorization: Bearer kag-0123456789abcdef0123456789abcdef0123456789abcdef" \
  -H "X-Session-Id: refactor-run-42" \
  -H "Content-Type: application/json" \
  -d '{"model": "local/model-a", "stream": true,
       "messages": [{"role": "user", "content": "Hello"}]}'
```

**Keys.** A key is `kag-` followed by 48 hexadecimal characters. It is shown once, when it
is created or rotated in the admin UI; the database stores only its SHA-256 and its first
12 characters (to recognise it in the UI). Send it as `Authorization: Bearer <key>` or in an
`x-api-key` header. The key is checked before the request body is read. Per key you can set:

- **Allowed models**: single models (`api/gpt-4`) or whole endpoints (`api/*`, including
  models added later). No list means all models.
- **Expiry**: an optional date; after it the key is refused with 403.
- **Limits**: tokens and requests per hour, 24 hours, 7 days and 30 days (rolling windows).
  A request is refused with 429 when the key's logged usage in a window, plus what its
  requests still in flight have reserved, reaches the limit. A request in flight reserves one
  request and an estimate of its tokens (the size of its body, plus `max_tokens` /
  `max_completion_tokens` if the client set one); when it ends, the reservation is replaced by
  what it really used. Requests that fail upstream do not count. A request whose client
  disconnects after it was forwarded does count.
- **Estimated usage**: when a request ends without a usage report from the upstream (the
  client left before the last chunk, or the server does not send usage), the gateway charges
  an estimate instead of nothing: **one token per 4 bytes, rounded up** — of the forwarded
  request body for the prompt, and of the answer text that passed through for the
  completion. Such rows are marked "≈" in the request log.
- **Store full prompts and responses** (off by default): when switched on for a key, the
  request body and the answer (text, reasoning, tool calls) of every request made with that
  key are stored in the database, up to `body_max_bytes` each, and can be read in the request
  log by every admin until `body_retention_days` have passed. **Privacy:** this is the
  complete content of conversations. Switch it on only for keys whose users know about it,
  and treat the database file and its backups accordingly. Without it only metadata is
  logged (key, model, token counts, timings, the session id and the request's `user` field).

**Session slots.** Inference servers keep a prompt cache per conversation, and a GPU serves
only a few conversations well at the same time. So each upstream has `max_sessions` slots,
and a slot belongs to a *session*, not to a single request:

- A session is the key plus the value of the client's `X-Session-Id` header (up to 128
  printable ASCII characters). Without the header, all requests of a key are one session.
  An agent should send one stable id per run or conversation.
- A session's first request takes a free slot. The session then **keeps the slot between
  its requests**, until it has sent nothing for `session_idle_secs`. While it holds the slot
  all its requests run at once, without queueing.
- When all slots are held, requests of other sessions wait in a FIFO queue (at most
  `queue_max` waiting, each for at most `queue_timeout_secs`; beyond either the answer is
  429). A streaming request that waits receives SSE comment lines (`: queued position=N`,
  then `: waiting for a free slot` every 5 seconds), which OpenAI clients ignore.
- A request whose client disconnects leaves the queue at once. A streaming client that stops
  reading for `client_write_timeout_secs` is disconnected.
- An admin can release an idle session's slot in the dashboard.

One key may hold every slot of an upstream; limits are per key, not per slot.

**Health check.** `GET /healthz` answers `200 ok` without authentication (it does not check
the upstreams).

## Requirements

- To run: Linux (built and used on x86-64). The musl binary built as described below is
  statically linked and needs nothing else; SQLite is compiled in.
- To build the gateway: Rust **1.94 or newer** (`rust-version` in `Cargo.toml`) and a C
  compiler (for the bundled SQLite).
- To build the admin UI: Node.js **22 or newer** and pnpm (built and tested with pnpm 12;
  `corepack enable` provides it).
- In production: the [koru](https://github.com/koru-project/koru) reverse proxy, which terminates TLS (the gateway speaks plain HTTP/1.1).

## Build

`scripts/build-dist.sh . dist` builds both parts in Docker (static, musl) and collects
everything an installation needs in `dist/`; the release workflow and `install.sh` use it.
Without it:

```sh
# admin UI -> web/dist/
pnpm -C web install --frozen-lockfile
pnpm -C web build

# gateway -> target/release/kutup-ai-gateway (linked against the system's libc)
cargo build --release --locked
```

For a static binary that runs on any Linux of the same architecture, build for musl. The
simplest way is the official Alpine image, which needs no cross toolchain; the binary is
written to `target-musl/release/kutup-ai-gateway`:

```sh
docker run --rm -v "$PWD":/src -w /src -e CARGO_TARGET_DIR=/src/target-musl rust:1-alpine \
  sh -c "apk add --no-cache musl-dev && cargo build --release --locked"
```

(Without Docker: `rustup target add x86_64-unknown-linux-musl`, install a musl C compiler
such as `musl-tools`, and run `cargo build --release --locked --target x86_64-unknown-linux-musl`;
the binary is then `target/x86_64-unknown-linux-musl/release/kutup-ai-gateway`.)

## Install

On Linux with systemd (x86-64 or ARM64), as root. The latest release, a static binary and the
admin UI, checked against its SHA-256:

```sh
curl -fsSL https://raw.githubusercontent.com/kutup-project/kutup-home-ai-gateway/main/install.sh | sudo sh
```

Or from a clone, which builds the checked-out commit in Docker (nothing else is needed):

```sh
git clone https://github.com/kutup-project/kutup-home-ai-gateway
cd kutup-home-ai-gateway
sudo ./install.sh                 # sudo ./install.sh --release   installs the latest release instead
```

A first install puts the files in place and enables the service without starting it. Then:

```sh
"${EDITOR:-vi}" /etc/kutup-ai-gateway/config.toml     # at least allowed_origins and the upstream
systemctl start kutup-ai-gateway
kutup-ai-gateway create-admin alice        # asks for a passphrase (at least 12 characters)
```

Running the installer again upgrades: it stops the service (requests in progress finish
first), backs up the database to `/var/backups/kutup-ai-gateway/`, replaces the program and
the admin UI, and starts the service again. It never overwrites `config.toml` or the unit
file; the shipped versions are kept in `/usr/local/share/kutup-ai-gateway/` for comparison.
A specific release: `... | sudo sh -s -- --release v0.1.0`.

By hand, with the binary path from the [build](#build) step you used:

```sh
install -m 755 target-musl/release/kutup-ai-gateway /usr/local/bin/kutup-ai-gateway
install -d /usr/local/share/kutup-ai-gateway
cp -r web/dist /usr/local/share/kutup-ai-gateway/web
install -d /etc/kutup-ai-gateway
install -m 644 config.example.toml /etc/kutup-ai-gateway/config.toml
install -m 644 deploy/kutup-ai-gateway.service /etc/systemd/system/
"${EDITOR:-vi}" /etc/kutup-ai-gateway/config.toml
systemctl daemon-reload
systemctl enable --now kutup-ai-gateway
kutup-ai-gateway create-admin alice
```

`allowed_origins` must be set; the `[[upstream]]` block can be adjusted, or removed and the
endpoint added later in the admin UI. Then open the admin UI at the origin you configured,
sign in, and create a key.

| Path | What |
| --- | --- |
| `/usr/local/bin/kutup-ai-gateway` | the program |
| `/usr/local/share/kutup-ai-gateway/web/` | the admin UI (`static_dir`) |
| `/etc/kutup-ai-gateway/config.toml` | configuration |
| `/var/lib/kutup-ai-gateway/kutup-ai-gateway.db` | database (plus `-wal` and `-shm` files while running) |
| `/var/lib/kutup-ai-gateway/secret.key` | key that encrypts endpoint API keys stored in the database |

The systemd unit runs the service as a throwaway user (`DynamicUser=yes`); systemd creates
`/var/lib/kutup-ai-gateway` for it on first start (as a link to
`/var/lib/private/kutup-ai-gateway`). Upstream API keys named by `api_key_env` go into an
`EnvironmentFile`, and the OIDC client secret is best passed with `LoadCredential`; both are
prepared as comments in the unit file.

### Docker

Images for linux/amd64 and linux/arm64 are published with each release:
`ghcr.io/kutup-project/kutup-home-ai-gateway:<version>` (and `:latest`). They are distroless and
run unprivileged; the configuration is mounted at `/etc/kutup-ai-gateway/config.toml` and the
database lives in the volume `/var/lib/kutup-ai-gateway`. The paths in `config.example.toml`
already fit the image. With [`deploy/compose/compose.yaml`](deploy/compose/compose.yaml):

```sh
mkdir kutup-ai-gateway && cd kutup-ai-gateway
curl -fsSLO https://raw.githubusercontent.com/kutup-project/kutup-home-ai-gateway/main/deploy/compose/compose.yaml
curl -fsSL -o config.toml https://raw.githubusercontent.com/kutup-project/kutup-home-ai-gateway/main/config.example.toml
"${EDITOR:-vi}" config.toml        # allowed_origins and the upstream
docker compose up -d
docker compose exec gateway kutup-ai-gateway create-admin alice
```

`docker build -t kutup-ai-gateway .` builds the same image from source.

### Running it safely

- Put the reverse proxy in front and keep `cookie_secure = true`. Bind the gateway to
  localhost or a private interface (`listen`). The supported proxy is koru:

  ```toml
  [[site]]
  hosts = ["llm.example.com"]
  upstreams = ["http://127.0.0.1:8095"]
  read_timeout_secs = 600     # long prompts take a while before the first token

  # the OpenAI-compatible API: prompts are full of code, HTML and quoted attack text,
  # so the firewall would only produce false alarms here; the admin UI stays inspected
  [[site.route]]
  path = "/v1/*"
  mode = "off"
  ```
- If the proxy is on another address than the clients, list it in `trusted_proxies`, so
  failed sign-ins are counted per real client and not per proxy. The proxy must set or
  append `X-Forwarded-For`.
- The proxy must not buffer responses (streams) and should allow long requests. Set its
  idle timeout for connections to the gateway **below** `header_read_timeout_secs`
  (default 180), because the gateway closes connections that are idle for that long.
- Upstream base URLs are fetched by the gateway; only admins can set them.

## Command line

```
kutup-ai-gateway [CONFIG]                               run the gateway
kutup-ai-gateway create-admin USERNAME [CONFIG]         create an admin (asks for a passphrase)
kutup-ai-gateway reset-password USERNAME [CONFIG]       set a new passphrase; signs the user out everywhere
kutup-ai-gateway link-oidc USERNAME SUBJECT [CONFIG]    link a local user to an account of the sign-in provider (by its subject)
kutup-ai-gateway unlink-oidc USERNAME [CONFIG]          remove that link; ends the user's sessions that began with it
kutup-ai-gateway --help | --version
```

`CONFIG` is the path of the configuration file. Without it the environment variable
`KUTUP_AI_GATEWAY_CONFIG` is used, and without that `/etc/kutup-ai-gateway/config.toml`.

The user commands open the database directly. With the systemd unit, run them **as root**
(the database belongs to the service's private user); the service may be running or
stopped — SQLite handles the concurrent access. Run them after the service has been started
once, so that its state directory exists. The **first admin** is always created this way;
further admins can be added in the admin UI (Admins). Usernames are 1–32 characters:
letters, digits, `.`, `_`, `-`. Users created this way or in the admin UI are admins.

The log goes to standard output (the journal under systemd); `RUST_LOG` sets the level, e.g.
`RUST_LOG=kutup_ai_gateway=debug`.

## Configuration

A TOML file; unknown keys are an error. [`config.example.toml`](config.example.toml) lists
every key with its default.

### Top level

| Key | Default | Meaning |
| --- | --- | --- |
| `listen` | `"127.0.0.1:8095"` | Address and port to listen on (plain HTTP/1.1). |
| `db` | `"/var/lib/kutup-ai-gateway/kutup-ai-gateway.db"` | SQLite database file; created with its directory if missing. |
| `static_dir` | none | Directory of the built admin UI (`web/dist`). Without it only the APIs are served. |
| `allowed_origins` | **required** | Origins of the admin UI, e.g. `["https://llm.example.com"]` (scheme, host, optional port; no trailing slash). State-changing admin requests must carry one of them as `Origin`. The first one is the public URL used for the OIDC redirect. |
| `cookie_secure` | `true` | Mark cookies `Secure`. Set `false` only for plain-HTTP development. |
| `session_days` | `30` | An admin session ends after this many days without use. |
| `trusted_proxies` | `[]` | Addresses or CIDR networks of reverse proxies. Only when a connection comes from one of them is `X-Forwarded-For` used to find the client's address (the right-most entry that is not a trusted proxy). Used to count failed sign-ins per client. |
| `log_retention_days` | `90` | Request log rows older than this are deleted (hourly). Daily totals stay. |
| `body_retention_days` | `30` | Stored prompts and responses (keys with "store full prompts and responses") older than this are deleted; the log rows stay. |
| `body_max_bytes` | `1000000` | Bytes stored per prompt and per response; longer content is cut and marked. At least 1024. |
| `secret_key_file` | `secret.key` next to `db` | 32-byte key that encrypts endpoint API keys stored in the database; created on first start with mode 0600. |
| `client_write_timeout_secs` | `120` | A streaming client that accepts no data for this long is disconnected and its request ends. |
| `response_max_bytes` | `67108864` | Largest non-streamed upstream response that is passed on; a larger one is answered with 502. |
| `header_read_timeout_secs` | `180` | Time a connection has to send a request's headers. Also closes connections that are idle for this long. |
| `body_read_timeout_secs` | `60` | A request body that stalls for this long is refused. |
| `max_connections` | `512` | Connections served at once; further ones wait in the listen backlog. |

Fixed limits: request bodies up to 32 MiB on `/v1`, 1 MiB on the admin API.

### `[[upstream]]` (repeatable)

One block per inference server. Upstreams can also be added in the admin UI instead.

| Key | Default | Meaning |
| --- | --- | --- |
| `name` | **required** | Prefix in model names (`local` → `local/model-a`). 1–48 letters, digits, `-`, `_`, `.`; unique. |
| `base_url` | **required** | OpenAI-compatible base URL, usually ending in `/v1`. |
| `api_key_env` | none | Name of an environment variable holding the server's API key. |
| `max_sessions` | `3` | Sessions that hold a slot at the same time (1–1000). |
| `session_idle_secs` | `600` | A session keeps its slot until it has been idle this long. |
| `queue_max` | `50` | Requests that may wait for a slot; more are refused with 429. |
| `queue_timeout_secs` | `600` | Longest wait in the queue, then 429. |
| `read_timeout_secs` | `600` | A streamed answer that sends nothing for this long fails. A whole request may take at most four times this. |
| `context_lengths` | `{}` | Context length per model, for servers that do not report it: `{ "model-a" = 262144 }`. |

### `[oidc]` (optional)

Sign-in to the admin UI through an OpenID Connect provider: kutup-home-account, or any
provider that signs ID tokens with ES256 and supports the authorization code flow with PKCE
and client authentication with `client_secret_basic`.
Register two addresses for the client there: the redirect URI
`<first allowed origin>/auth/kutup/callback` and the post-logout redirect URI
`<first allowed origin>/` (with the trailing slash). The gateway asks for the scopes
`openid profile email groups` and reads the claims `sub`, `preferred_username` and `groups`.

| Key | Default | Meaning |
| --- | --- | --- |
| `issuer` | **required** | The provider's issuer URL, e.g. `"https://account.example.com"`. |
| `client_id` | **required** | Client id registered at the provider. |
| `client_secret_file` | **required** | File that holds the client secret. |
| `label` | `"Kutup Home"` | Name of the provider on the sign-in button. |
| `password_login` | `true` | Keep the username + passphrase form. With `false` only the provider's sign-in works. |
| `auto_create` | `true` | Create a local user on an account's first sign-in. With `false` only accounts that are already linked to a local user can sign in. |
| `admin_group` | `"admins"` | Members of this group are admins of the gateway; this is set again from the account's groups at every sign-in. `""` leaves admin rights as they are here (new users are then created without them). |
| `allowed_groups` | `[]` | Only members of one of these groups may sign in. Empty: everyone the provider lets through. |
| `session_hours` | `24` | A session that began with this sign-in ends this many hours after sign-in, used or not, so that changes at the provider (group membership, removal) take effect. |
| `ca_file` | none | PEM file with the certificate of the CA that issued the provider's certificate, when that is a private CA (for example a reverse proxy's internal CA). The gateway checks the provider's certificate against the public CAs built into the program and does not read the system's certificate store; without this key a provider behind a private CA cannot be reached, and the log names the certificate as the reason. |

**Accounts and local users.** A provider account is tied to a local user by its stable
subject (`sub`), never by its name:

- First sign-in of an account whose `preferred_username` is free: a local user is created
  (if `auto_create`), linked to the account.
- First sign-in of an account whose name **is already a local user**: the sign-in is
  refused with an explanation. Nothing is linked automatically, so nobody gets an existing
  admin's rights by having the same name at the provider.
- To link an existing local user, either the user does it: sign in with the passphrase and
  choose *Settings → Link … account*, then sign in at the provider. Or an admin does it, by
  the account's subject: *Admins → Link Kutup account* in the admin UI, or
  `kutup-ai-gateway link-oidc USERNAME SUBJECT` on the server. The subject of a refused
  sign-in is in the gateway's log.
- Removing a link (*Admins → Remove Kutup link*, or `unlink-oidc`) also ends that user's
  sessions that began with provider sign-in.
- With `admin_group` set, a linked user's admin right follows the account's groups from the
  next provider sign-in on. Make sure the account is in the group before you link the only
  admin and switch `password_login` off.

**Signing out.** Signing out of a session that began with provider sign-in also ends the
session at the provider: the browser is sent to the provider's end-session endpoint with the
ID token of the sign-in (`id_token_hint`) and comes back to `<first allowed origin>/`. If
that address is not registered as a post-logout redirect URI, the browser stays on the
provider's page; the gateway's session is ended either way. Passphrase sessions end here only.

Failed passphrase sign-ins are limited to 10 per 15 minutes per client address, and 50 per
15 minutes per username across all clients.

## Backup, restore, upgrade

- **Back up** the database, the key file and the configuration: `kutup-ai-gateway.db`,
  `secret.key`, `config.toml` (and the OIDC client secret). Copy the database with
  `sqlite3 /var/lib/kutup-ai-gateway/kutup-ai-gateway.db ".backup '/path/backup.db'"` while
  the service runs, or stop the service and copy the `.db` file. Without `secret.key` the
  endpoint API keys stored in the database cannot be read and must be entered again.
- **Restore**: stop the service, put the files back, start it.
- **Upgrade**: run `install.sh` again (see [Install](#install)); by hand, build the new
  version, replace the binary and the `web` directory, restart the service. Database migrations run automatically at start and cannot be undone by an
  older binary, so back up the database first. New configuration keys have defaults.
- **Upgrading from the first public commit**: (1) a provider account is no longer linked
  to a local user of the same name at sign-in; link such users once (see `[oidc]` above).
  Users that were already linked keep working. (2) Sessions that began with provider
  sign-in now end after `session_hours` in `[oidc]`. (3) Key limits also count requests in flight
  and requests abandoned by the client, so a key that runs close to a limit is refused
  earlier than before. (4) Connections idle for `header_read_timeout_secs` are closed.
- **Upgrading to the shared sign-in client**: (1) the top-level setting
  `oidc_session_hours` moved into `[oidc]` as `session_hours`; a configuration that still
  has the old key is refused at start with a message that says so. (2) Register the
  post-logout redirect URI `<first allowed origin>/` at the provider. (3) Linking from
  Settings is started by the page itself; the address `/auth/kutup/login?link=1` no longer
  links. (4) `unlink-oidc` ends only the sessions that began with provider sign-in.

## Development

```sh
cat > config.toml <<'CONF'
listen = "127.0.0.1:18095"
db = "dev.db"
allowed_origins = ["http://localhost:5173"]
cookie_secure = false

[[upstream]]
name = "local"
base_url = "http://127.0.0.1:8080/v1"
CONF
cargo run -- create-admin alice config.toml
cargo run -- config.toml
cd web && pnpm install && pnpm dev        # http://localhost:5173; /api and /auth are proxied to :18095
```

`config.toml` and `*.db` in the repository root are ignored by git. `config.example.toml`
is the production example (it listens on port 8095 and expects the installed paths).

Checks: `cargo test`, `cargo clippy --all-targets`, `pnpm -C web typecheck`.

## Languages

The web interface ships English and Turkish and follows the browser until someone picks a
language in the language menu (the choice is kept per browser, in local storage and in the
`kutup-lang` cookie). Adding a language:

1. `web/src/locales/<code>.ts`: a copy of `en.ts` translated, typed `Messages`; the compiler
   lists every text that is missing.
2. One line in `web/src/languages.ts` (code, name in the language itself, Intl locale).

The server writes no pages of its own, so there is nothing to translate on its side.

Refusals from the admin API carry a stable `code` next to the English `error` text
(`{"error": "...", "code": "password_too_short", "params": {"min": 12}}`); the interface shows
`errors.<code>` from the locale files and falls back to the English text. `cargo test` fails when
the server can send a code that `en.ts` has no text for. Errors of the OpenAI-compatible API
(`/v1/*`) keep OpenAI's format and are not translated.

## Third-party software

The binary and the admin UI contain third-party software: Rust crates, JavaScript packages
and the IBM Plex fonts (SIL Open Font License 1.1). Their licence notices are in
[`THIRD-PARTY-LICENSES.txt`](THIRD-PARTY-LICENSES.txt). The file itself is kept in
`web/public/` (the one in the repository root is a link to it), so that it is part of the
built admin UI and served at `/THIRD-PARTY-LICENSES.txt`; Settings → About links to it. Regenerate it after changing `Cargo.lock` or `web/pnpm-lock.yaml`:

```sh
pnpm -C web install --frozen-lockfile
scripts/third-party-licenses.sh    # needs cargo-about: cargo install --locked --features cli cargo-about
```

Security problems: see [SECURITY.md](SECURITY.md).

## License

**AGPL-3.0-only** — Copyright (c) 2026 Alperen Albayrak. See [LICENSE](LICENSE).

The Kutup names and the three-diamond mark are not granted by the AGPL; see [TRADEMARK.md](TRADEMARK.md).
