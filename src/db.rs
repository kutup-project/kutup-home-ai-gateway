use std::path::Path;
use std::time::Duration;

use kutup_home_oidc_client::{Identity, LinkRefusal, OidcConfig, SignInRefusal};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{FromRow, SqlitePool};

pub async fn open(path: &Path) -> anyhow::Result<SqlitePool> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(dir).await?;
    }
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(opts)
        .await?;
    sqlx::migrate!().run(&pool).await?;
    Ok(pool)
}

// --- admin users and sessions (same model as kutup-ai-chat) ---

#[derive(Debug, Clone, FromRow)]
pub struct UserAuth {
    pub id: i64,
    pub password_hash: String,
    pub disabled: bool,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct SessionUser {
    pub id: i64,
    pub username: String,
    pub is_admin: bool,
    /// Linked to an account of the sign-in provider ("Sign in with Kutup").
    #[serde(skip)]
    pub kutup_linked: bool,
    #[serde(skip)]
    pub last_seen: i64,
    /// Fixed end of the session (sessions that began with Kutup sign-in).
    #[serde(skip)]
    pub absolute_expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub disabled: bool,
    pub created_at: i64,
    pub last_login_at: Option<i64>,
    /// Linked to an account of the sign-in provider ("Sign in with Kutup").
    pub kutup_linked: bool,
}

pub async fn user_count(pool: &SqlitePool) -> sqlx::Result<i64> {
    Ok(sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM users")
        .fetch_one(pool)
        .await?
        .0)
}

pub async fn list_users(pool: &SqlitePool) -> sqlx::Result<Vec<User>> {
    sqlx::query_as(
        "SELECT id, username, disabled, created_at, last_login_at, oidc_sub IS NOT NULL AS kutup_linked
         FROM users ORDER BY username",
    )
    .fetch_all(pool)
    .await
}

pub async fn user_auth(pool: &SqlitePool, username: &str) -> sqlx::Result<Option<UserAuth>> {
    sqlx::query_as("SELECT id, password_hash, disabled FROM users WHERE username = ?")
        .bind(username)
        .fetch_optional(pool)
        .await
}

pub async fn user_auth_by_id(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<UserAuth>> {
    sqlx::query_as("SELECT id, password_hash, disabled FROM users WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn create_user(
    pool: &SqlitePool,
    username: &str,
    hash: &str,
    now: i64,
) -> sqlx::Result<Option<i64>> {
    let res = sqlx::query(
        "INSERT INTO users (username, password_hash, is_admin, created_at, updated_at) VALUES (?, ?, 1, ?, ?)
         ON CONFLICT (username) DO NOTHING",
    )
    .bind(username)
    .bind(hash)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;
    Ok((res.rows_affected() == 1).then(|| res.last_insert_rowid()))
}

pub async fn set_password(pool: &SqlitePool, id: i64, hash: &str, now: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE users SET password_hash = ?, updated_at = ?, disabled = 0 WHERE id = ?")
        .bind(hash)
        .bind(now)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_user(pool: &SqlitePool, id: i64) -> sqlx::Result<bool> {
    Ok(sqlx::query("DELETE FROM users WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected()
        == 1)
}

pub async fn touch_login(pool: &SqlitePool, id: i64, now: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE users SET last_login_at = ? WHERE id = ?")
        .bind(now)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// What a session that began with Kutup sign-in has on top of a passphrase session.
#[derive(Debug, Clone, Copy)]
pub struct KutupSession<'a> {
    /// The session's fixed end: it is never valid after that, whatever `expires_at` (the
    /// sliding expiry) says.
    pub absolute_expires_at: i64,
    /// The ID token of the sign-in, for signing out at the provider too.
    pub id_token: &'a str,
}

/// `kutup` is set for a session that began with Kutup sign-in.
pub async fn create_session(
    pool: &SqlitePool,
    token_hash: &str,
    user_id: i64,
    now: i64,
    expires_at: i64,
    kutup: Option<KutupSession<'_>>,
) -> sqlx::Result<()> {
    let absolute = kutup.map(|k| k.absolute_expires_at);
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, created_at, last_seen, expires_at, absolute_expires_at, id_token)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
        .bind(token_hash)
        .bind(user_id)
        .bind(now)
        .bind(now)
        .bind(absolute.map_or(expires_at, |a| a.min(expires_at)))
        .bind(absolute)
        .bind(kutup.map(|k| k.id_token))
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn session_user(
    pool: &SqlitePool,
    token_hash: &str,
    now: i64,
) -> sqlx::Result<Option<SessionUser>> {
    sqlx::query_as(
        "SELECT u.id, u.username, u.is_admin, u.oidc_sub IS NOT NULL AS kutup_linked, s.last_seen, s.absolute_expires_at
         FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = ?1 AND s.expires_at > ?2
           AND (s.absolute_expires_at IS NULL OR s.absolute_expires_at > ?2) AND u.disabled = 0",
    )
    .bind(token_hash)
    .bind(now)
    .fetch_optional(pool)
    .await
}

pub async fn touch_session(
    pool: &SqlitePool,
    token_hash: &str,
    now: i64,
    expires_at: i64,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE sessions SET last_seen = ?, expires_at = ? WHERE token_hash = ?")
        .bind(now)
        .bind(expires_at)
        .bind(token_hash)
        .execute(pool)
        .await?;
    Ok(())
}

/// Ends a session. Returns the ID token it began with, if it began with Kutup sign-in.
pub async fn delete_session(pool: &SqlitePool, token_hash: &str) -> sqlx::Result<Option<String>> {
    let id_token: Option<Option<String>> =
        sqlx::query_scalar("DELETE FROM sessions WHERE token_hash = ? RETURNING id_token")
            .bind(token_hash)
            .fetch_optional(pool)
            .await?;
    Ok(id_token.flatten())
}

pub async fn delete_user_sessions(
    pool: &SqlitePool,
    user_id: i64,
    keep: Option<&str>,
) -> sqlx::Result<u64> {
    let res =
        sqlx::query("DELETE FROM sessions WHERE user_id = ? AND token_hash != COALESCE(?, '')")
            .bind(user_id)
            .bind(keep)
            .execute(pool)
            .await?;
    Ok(res.rows_affected())
}

pub async fn prune_sessions(pool: &SqlitePool, now: i64) -> sqlx::Result<u64> {
    Ok(sqlx::query("DELETE FROM sessions WHERE expires_at <= ?1 OR absolute_expires_at <= ?1")
        .bind(now)
        .execute(pool)
        .await?
        .rows_affected())
}

// --- virtual keys ---

/// Limits per key; `None` = no limit.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, FromRow)]
pub struct KeyLimits {
    pub hour_tokens: Option<i64>,
    pub day_tokens: Option<i64>,
    pub week_tokens: Option<i64>,
    pub month_tokens: Option<i64>,
    pub hour_requests: Option<i64>,
    pub day_requests: Option<i64>,
    pub week_requests: Option<i64>,
    pub month_requests: Option<i64>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct VirtualKey {
    pub id: i64,
    pub name: String,
    pub key_prefix: String,
    pub enabled: bool,
    /// JSON array text, e.g. ["local/model-a"]; None = all models.
    #[serde(serialize_with = "json_list")]
    pub allowed_models: Option<String>,
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub limits: KeyLimits,
    pub note: Option<String>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    /// Store full prompts and responses for this key's requests.
    pub log_bodies: bool,
    /// Unix seconds after which the key is refused; None = never.
    pub expires_at: Option<i64>,
}

fn json_list<S: serde::Serializer>(v: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
    v.as_deref()
        .and_then(|t| serde_json::from_str::<Vec<String>>(t).ok())
        .serialize(s)
}

impl VirtualKey {
    /// `model` is "upstream/model". An entry "upstream/*" allows every model of that upstream.
    /// No list (NULL) allows all models; a list that cannot be read allows none.
    pub fn allows(&self, model: &str) -> bool {
        let Some(text) = self.allowed_models.as_deref() else {
            return true;
        };
        let Ok(list) = serde_json::from_str::<Vec<String>>(text) else {
            return false;
        };
        list.iter().any(|m| {
            m.eq_ignore_ascii_case(model)
                || m.strip_suffix("/*").is_some_and(|up| {
                    model
                        .split_once('/')
                        .is_some_and(|(u, _)| u.eq_ignore_ascii_case(up))
                })
        })
    }

    /// Tool upstreams (crawl, sandbox) are default-deny: even a key with `allowed_models = NULL`
    /// ("all LLM models") must explicitly list `"crawl/*"` / `"sandbox/*"` or the specific
    /// capability (`"crawl/scrape"`, `"sandbox/run"`, …) to access tool endpoints.
    pub fn allows_tool(&self, capability: &str) -> bool {
        let Some(text) = self.allowed_models.as_deref() else {
            return false;
        };
        let Ok(list) = serde_json::from_str::<Vec<String>>(text) else {
            return false;
        };
        list.iter().any(|m| {
            m.eq_ignore_ascii_case(capability)
                || m.strip_suffix("/*").is_some_and(|up| {
                    capability
                        .split_once('/')
                        .is_some_and(|(u, _)| u.eq_ignore_ascii_case(up))
                })
        })
    }

    /// True when the key has at least one explicit permission under `upstream` (e.g. for
    /// `/crawl/health` or `/sandbox/healthz`).
    pub fn allows_any_tool(&self, upstream: &str) -> bool {
        let Some(text) = self.allowed_models.as_deref() else {
            return false;
        };
        let Ok(list) = serde_json::from_str::<Vec<String>>(text) else {
            return false;
        };
        list.iter().any(|m| {
            m.split_once('/')
                .is_some_and(|(u, cap)| u.eq_ignore_ascii_case(upstream) && !cap.is_empty())
        })
    }

    pub fn expired(&self, now: i64) -> bool {
        self.expires_at.is_some_and(|t| t <= now)
    }
}

macro_rules! key_cols {
    () => {
        "id, name, key_prefix, enabled, allowed_models, hour_tokens, day_tokens, week_tokens, month_tokens, \
     hour_requests, day_requests, week_requests, month_requests, note, created_at, last_used_at, log_bodies, expires_at"
    };
}

pub async fn list_keys(pool: &SqlitePool) -> sqlx::Result<Vec<VirtualKey>> {
    sqlx::query_as(concat!("SELECT ", key_cols!(), " FROM virtual_keys ORDER BY name"))
    .fetch_all(pool)
    .await
}

pub async fn get_key(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<VirtualKey>> {
    sqlx::query_as(concat!("SELECT ", key_cols!(), " FROM virtual_keys WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn key_by_hash(pool: &SqlitePool, hash: &str) -> sqlx::Result<Option<VirtualKey>> {
    sqlx::query_as(concat!("SELECT ", key_cols!(), " FROM virtual_keys WHERE key_hash = ?"))
    .bind(hash)
    .fetch_optional(pool)
    .await
}

pub async fn create_key(
    pool: &SqlitePool,
    name: &str,
    hash: &str,
    prefix: &str,
    now: i64,
    expires_at: Option<i64>,
) -> sqlx::Result<Option<i64>> {
    let res = sqlx::query(
        "INSERT INTO virtual_keys (name, key_hash, key_prefix, created_at, expires_at) VALUES (?, ?, ?, ?, ?)
         ON CONFLICT (name) DO NOTHING",
    )
    .bind(name)
    .bind(hash)
    .bind(prefix)
    .bind(now)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok((res.rows_affected() == 1).then(|| res.last_insert_rowid()))
}

pub struct KeyUpdate<'a> {
    pub name: Option<&'a str>,
    pub enabled: Option<bool>,
    /// Some(None) = all models.
    pub allowed_models: Option<Option<String>>,
    pub limits: Option<&'a KeyLimits>,
    pub note: Option<Option<&'a str>>,
    pub log_bodies: Option<bool>,
    /// Some(None) = never expires.
    pub expires_at: Option<Option<i64>>,
}

pub async fn update_key(pool: &SqlitePool, id: i64, u: KeyUpdate<'_>) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let exists = sqlx::query("SELECT 1 FROM virtual_keys WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    if exists.is_none() {
        return Ok(false);
    }
    if let Some(n) = u.name {
        sqlx::query("UPDATE virtual_keys SET name = ? WHERE id = ?")
            .bind(n)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(e) = u.enabled {
        sqlx::query("UPDATE virtual_keys SET enabled = ? WHERE id = ?")
            .bind(e)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(m) = u.allowed_models {
        sqlx::query("UPDATE virtual_keys SET allowed_models = ? WHERE id = ?")
            .bind(m)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(l) = u.limits {
        sqlx::query(
            "UPDATE virtual_keys SET hour_tokens = ?, day_tokens = ?, week_tokens = ?, month_tokens = ?,
             hour_requests = ?, day_requests = ?, week_requests = ?, month_requests = ? WHERE id = ?",
        )
        .bind(l.hour_tokens)
        .bind(l.day_tokens)
        .bind(l.week_tokens)
        .bind(l.month_tokens)
        .bind(l.hour_requests)
        .bind(l.day_requests)
        .bind(l.week_requests)
        .bind(l.month_requests)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    if let Some(b) = u.log_bodies {
        sqlx::query("UPDATE virtual_keys SET log_bodies = ? WHERE id = ?")
            .bind(b)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(n) = u.note {
        sqlx::query("UPDATE virtual_keys SET note = ? WHERE id = ?")
            .bind(n)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(x) = u.expires_at {
        sqlx::query("UPDATE virtual_keys SET expires_at = ? WHERE id = ?")
            .bind(x)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}

pub async fn rotate_key(
    pool: &SqlitePool,
    id: i64,
    hash: &str,
    prefix: &str,
) -> sqlx::Result<bool> {
    let res = sqlx::query("UPDATE virtual_keys SET key_hash = ?, key_prefix = ? WHERE id = ?")
        .bind(hash)
        .bind(prefix)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() == 1)
}

pub async fn delete_key(pool: &SqlitePool, id: i64) -> sqlx::Result<bool> {
    Ok(sqlx::query("DELETE FROM virtual_keys WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected()
        == 1)
}

pub async fn touch_key(pool: &SqlitePool, id: i64, now: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE virtual_keys SET last_used_at = ? WHERE id = ?")
        .bind(now)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

// --- request log and usage ---

#[derive(Debug, Clone, Default)]
pub struct NewLog {
    pub key_id: Option<i64>,
    pub upstream: String,
    pub model: String,
    pub endpoint: String,
    pub stream: bool,
    pub session: Option<String>,
    pub end_user: Option<String>,
    pub started_at: i64,
    pub queued_ms: i64,
    pub latency_ms: Option<i64>,
    pub status: i64,
    pub error: Option<String>,
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    /// Request sent -> first chunk of a streamed answer.
    pub ttft_ms: Option<i64>,
    /// First -> last chunk of a streamed answer (the model generating).
    pub gen_ms: Option<i64>,
    /// The token counts are the gateway's estimate (the upstream reported no usage).
    pub usage_estimated: bool,
    /// Counts towards the key's limits.
    pub counted: bool,
}

impl NewLog {
    /// (tokens, ms) that count towards the speed average: successful streamed answers with
    /// at least two tokens (as reported by the upstream) and measurable generation time. Idle and queue time never count.
    pub fn speed_sample(&self) -> Option<(i64, i64)> {
        let tokens = self.completion_tokens? - 1;
        let ms = self.gen_ms?;
        (self.status < 400
            && self.error.is_none()
            && !self.usage_estimated
            && tokens >= 1
            && ms > 0)
            .then_some((tokens, ms))
    }
}

/// Writes a log row (and adds it to the daily usage totals) and returns its id.
pub async fn insert_log(pool: &SqlitePool, l: &NewLog) -> sqlx::Result<i64> {
    let mut tx = pool.begin().await?;
    let id = sqlx::query(
        "INSERT INTO request_log (key_id, upstream, model, endpoint, stream, session, end_user, started_at, queued_ms,
             latency_ms, status, error, prompt_tokens, completion_tokens, ttft_ms, gen_ms, usage_estimated, counted)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(l.key_id)
    .bind(&l.upstream)
    .bind(&l.model)
    .bind(&l.endpoint)
    .bind(l.stream)
    .bind(&l.session)
    .bind(&l.end_user)
    .bind(l.started_at)
    .bind(l.queued_ms)
    .bind(l.latency_ms)
    .bind(l.status)
    .bind(&l.error)
    .bind(l.prompt_tokens)
    .bind(l.completion_tokens)
    .bind(l.ttft_ms)
    .bind(l.gen_ms)
    .bind(l.usage_estimated)
    .bind(l.counted)
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();
    let speed = l.speed_sample();
    let ttft = l.ttft_ms.filter(|_| speed.is_some());
    sqlx::query(
        "INSERT INTO usage_daily (day, key_id, model, requests, errors, prompt_tokens, completion_tokens,
             latency_ms_sum, latency_count, gen_tokens, gen_ms_sum, ttft_ms_sum, ttft_count)
         VALUES (date(?1 / 1000, 'unixepoch', 'localtime'), ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT (day, key_id, model) DO UPDATE SET
             requests = requests + 1, errors = errors + excluded.errors,
             prompt_tokens = prompt_tokens + excluded.prompt_tokens,
             completion_tokens = completion_tokens + excluded.completion_tokens,
             latency_ms_sum = latency_ms_sum + excluded.latency_ms_sum,
             latency_count = latency_count + excluded.latency_count,
             gen_tokens = gen_tokens + excluded.gen_tokens,
             gen_ms_sum = gen_ms_sum + excluded.gen_ms_sum,
             ttft_ms_sum = ttft_ms_sum + excluded.ttft_ms_sum,
             ttft_count = ttft_count + excluded.ttft_count",
    )
    .bind(l.started_at)
    .bind(l.key_id.unwrap_or(0))
    .bind(format!("{}/{}", l.upstream, l.model))
    .bind(i64::from(l.status >= 400))
    .bind(l.prompt_tokens.unwrap_or(0))
    .bind(l.completion_tokens.unwrap_or(0))
    .bind(l.latency_ms.unwrap_or(0))
    .bind(i64::from(l.latency_ms.is_some()))
    .bind(speed.map_or(0, |s| s.0))
    .bind(speed.map_or(0, |s| s.1))
    .bind(ttft.unwrap_or(0))
    .bind(i64::from(ttft.is_some()))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct LogRow {
    pub id: i64,
    pub key_id: Option<i64>,
    pub key_name: Option<String>,
    pub upstream: String,
    pub model: String,
    pub endpoint: String,
    pub stream: bool,
    pub session: Option<String>,
    pub end_user: Option<String>,
    pub started_at: i64,
    pub queued_ms: i64,
    pub latency_ms: Option<i64>,
    pub status: i64,
    pub error: Option<String>,
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    /// The token counts are an estimate (no usage from the upstream).
    pub usage_estimated: bool,
    /// Full prompt and response stored for this request.
    pub has_body: bool,
}

/// Newest first; `before` = id cursor for paging.
pub async fn logs(
    pool: &SqlitePool,
    key_id: Option<i64>,
    errors_only: bool,
    before: Option<i64>,
    limit: i64,
) -> sqlx::Result<Vec<LogRow>> {
    sqlx::query_as(
        "SELECT r.id, r.key_id, k.name AS key_name, r.upstream, r.model, r.endpoint, r.stream, r.session, r.end_user,
                r.started_at, r.queued_ms, r.latency_ms, r.status, r.error, r.prompt_tokens, r.completion_tokens,
                r.usage_estimated,
                EXISTS (SELECT 1 FROM request_bodies b WHERE b.log_id = r.id) AS has_body
         FROM request_log r LEFT JOIN virtual_keys k ON k.id = r.key_id
         WHERE (?1 IS NULL OR r.key_id = ?1) AND (?2 = 0 OR r.status >= 400) AND (?3 IS NULL OR r.id < ?3)
         ORDER BY r.id DESC LIMIT ?4",
    )
    .bind(key_id)
    .bind(errors_only)
    .bind(before)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Full content of one request.
#[derive(Debug, Clone, Default, Serialize, FromRow)]
pub struct Body {
    pub request: String,
    pub response: Option<String>,
    pub reasoning: Option<String>,
    pub tool_calls: Option<String>,
    pub truncated: bool,
}

pub async fn insert_body(pool: &SqlitePool, log_id: i64, b: &Body) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO request_bodies (log_id, request, response, reasoning, tool_calls, truncated) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(log_id)
    .bind(&b.request)
    .bind(&b.response)
    .bind(&b.reasoning)
    .bind(&b.tool_calls)
    .bind(b.truncated)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_log(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<LogRow>> {
    let mut rows = logs(pool, None, false, Some(id + 1), 1).await?;
    Ok(rows.pop().filter(|r| r.id == id))
}

pub async fn get_body(pool: &SqlitePool, log_id: i64) -> sqlx::Result<Option<Body>> {
    sqlx::query_as("SELECT request, response, reasoning, tool_calls, truncated FROM request_bodies WHERE log_id = ?")
        .bind(log_id)
        .fetch_optional(pool)
        .await
}

/// Deletes stored bodies of requests older than `before_ms` (the log rows stay).
pub async fn prune_bodies(pool: &SqlitePool, before_ms: i64) -> sqlx::Result<u64> {
    let res = sqlx::query("DELETE FROM request_bodies WHERE log_id IN (SELECT id FROM request_log WHERE started_at < ?)")
        .bind(before_ms)
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

pub async fn prune_logs(pool: &SqlitePool, before_ms: i64) -> sqlx::Result<u64> {
    Ok(sqlx::query("DELETE FROM request_log WHERE started_at < ?")
        .bind(before_ms)
        .execute(pool)
        .await?
        .rows_affected())
}

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct WindowUsage {
    pub tokens: i64,
    pub requests: i64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Usage {
    pub hour: WindowUsage,
    pub day: WindowUsage,
    pub week: WindowUsage,
    pub month: WindowUsage,
}

/// Usage of one key in rolling windows: the requests that count towards its limits
/// (`counted`) and their tokens.
pub async fn key_usage(pool: &SqlitePool, key_id: i64, now_ms: i64) -> sqlx::Result<Usage> {
    let w = |secs: i64| now_ms - secs * 1000;
    let row: (i64, i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            COALESCE(SUM(CASE WHEN started_at > ?1 THEN COALESCE(prompt_tokens,0) + COALESCE(completion_tokens,0) END), 0),
            COUNT(CASE WHEN started_at > ?1 THEN 1 END),
            COALESCE(SUM(CASE WHEN started_at > ?2 THEN COALESCE(prompt_tokens,0) + COALESCE(completion_tokens,0) END), 0),
            COUNT(CASE WHEN started_at > ?2 THEN 1 END),
            COALESCE(SUM(CASE WHEN started_at > ?3 THEN COALESCE(prompt_tokens,0) + COALESCE(completion_tokens,0) END), 0),
            COUNT(CASE WHEN started_at > ?3 THEN 1 END),
            COALESCE(SUM(COALESCE(prompt_tokens,0) + COALESCE(completion_tokens,0)), 0),
            COUNT(*)
         FROM request_log WHERE key_id = ?5 AND started_at > ?4 AND counted = 1",
    )
    .bind(w(3_600))
    .bind(w(86_400))
    .bind(w(7 * 86_400))
    .bind(w(30 * 86_400))
    .bind(key_id)
    .fetch_one(pool)
    .await?;
    Ok(Usage {
        hour: WindowUsage {
            tokens: row.0,
            requests: row.1,
        },
        day: WindowUsage {
            tokens: row.2,
            requests: row.3,
        },
        week: WindowUsage {
            tokens: row.4,
            requests: row.5,
        },
        month: WindowUsage {
            tokens: row.6,
            requests: row.7,
        },
    })
}

/// Totals per key, per model, or overall since `since_ms` (dashboard).
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct UsageRow {
    pub label: Option<String>,
    pub requests: i64,
    pub errors: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub avg_latency_ms: Option<f64>,
    pub avg_ttft_ms: Option<f64>,
    pub prefill_tps: Option<f64>,
    pub decode_tps: Option<f64>,
}

macro_rules! speed_cols {
    () => {
        "COUNT(*) AS requests,
         COALESCE(SUM(r.status >= 400), 0) AS errors,
         COALESCE(SUM(r.prompt_tokens), 0) AS prompt_tokens,
         COALESCE(SUM(r.completion_tokens), 0) AS completion_tokens,
         AVG(r.latency_ms) AS avg_latency_ms,
         AVG(CASE WHEN r.status < 400 AND r.ttft_ms > 0 THEN r.ttft_ms END) AS avg_ttft_ms,
         CASE WHEN SUM(CASE WHEN r.status < 400 AND r.ttft_ms > 0 AND r.prompt_tokens > 0 THEN r.ttft_ms ELSE 0 END) > 0
              THEN SUM(CASE WHEN r.status < 400 AND r.ttft_ms > 0 AND r.prompt_tokens > 0 THEN r.prompt_tokens ELSE 0 END) * 1000.0
                   / SUM(CASE WHEN r.status < 400 AND r.ttft_ms > 0 AND r.prompt_tokens > 0 THEN r.ttft_ms ELSE 0 END)
              ELSE NULL END AS prefill_tps,
         CASE WHEN SUM(CASE WHEN r.status < 400 AND r.gen_ms > 0 AND r.completion_tokens > 1 THEN r.gen_ms ELSE 0 END) > 0
              THEN SUM(CASE WHEN r.status < 400 AND r.gen_ms > 0 AND r.completion_tokens > 1 THEN r.completion_tokens - 1 ELSE 0 END) * 1000.0
                   / SUM(CASE WHEN r.status < 400 AND r.gen_ms > 0 AND r.completion_tokens > 1 THEN r.gen_ms ELSE 0 END)
              ELSE NULL END AS decode_tps"
    };
}

pub async fn usage_totals_since(pool: &SqlitePool, since_ms: i64) -> sqlx::Result<UsageRow> {
    sqlx::query_as(concat!(
        "SELECT NULL AS label, ",
        speed_cols!(),
        " FROM request_log r WHERE r.started_at > ?"
    ))
    .bind(since_ms)
    .fetch_one(pool)
    .await
}

pub async fn usage_by_key(pool: &SqlitePool, since_ms: i64) -> sqlx::Result<Vec<UsageRow>> {
    sqlx::query_as(concat!(
        "SELECT k.name AS label, ",
        speed_cols!(),
        " FROM request_log r LEFT JOIN virtual_keys k ON k.id = r.key_id
         WHERE r.started_at > ? GROUP BY r.key_id ORDER BY requests DESC"
    ))
    .bind(since_ms)
    .fetch_all(pool)
    .await
}

pub async fn usage_by_model(pool: &SqlitePool, since_ms: i64) -> sqlx::Result<Vec<UsageRow>> {
    sqlx::query_as(concat!(
        "SELECT r.upstream || '/' || r.model AS label, ",
        speed_cols!(),
        " FROM request_log r WHERE r.started_at > ? GROUP BY r.upstream, r.model ORDER BY requests DESC"
    ))
    .bind(since_ms)
    .fetch_all(pool)
    .await
}

pub async fn usage_by_key_model(pool: &SqlitePool, since_ms: i64) -> sqlx::Result<Vec<UsageRow>> {
    sqlx::query_as(concat!(
        "SELECT COALESCE(k.name, '–') || ' · ' || r.upstream || '/' || r.model AS label, ",
        speed_cols!(),
        " FROM request_log r LEFT JOIN virtual_keys k ON k.id = r.key_id
         WHERE r.started_at > ? GROUP BY r.key_id, r.upstream, r.model ORDER BY requests DESC"
    ))
    .bind(since_ms)
    .fetch_all(pool)
    .await
}

// --- daily usage (kept beyond log retention) ---

/// Filters for the usage report; empty = everything.
#[derive(Debug, Clone, Default)]
pub struct UsageFilter {
    pub key_id: Option<i64>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, FromRow, PartialEq, Eq)]
pub struct DayUsage {
    pub day: String,
    pub requests: i64,
    pub errors: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

#[derive(Debug, Clone, Default, Serialize, FromRow, PartialEq)]
pub struct UsageTotals {
    pub requests: i64,
    pub errors: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub avg_latency_ms: Option<f64>,
    pub first_day: Option<String>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct UsageGroup {
    pub key_id: Option<i64>,
    pub label: Option<String>,
    pub requests: i64,
    pub errors: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    /// Average generation speed (tokens/s) while the model was generating; None = no samples.
    pub tokens_per_sec: Option<f64>,
    /// Average time to the first token of streamed answers.
    pub avg_ttft_ms: Option<f64>,
}

macro_rules! speed_cols {
    () => {
        "CAST(SUM(u.gen_tokens) AS REAL) * 1000.0 / NULLIF(SUM(u.gen_ms_sum), 0) AS tokens_per_sec,
     CAST(SUM(u.ttft_ms_sum) AS REAL) / NULLIF(SUM(u.ttft_count), 0) AS avg_ttft_ms"
    };
}

macro_rules! usage_where {
    () => {
        "WHERE u.day >= ?1 AND (?2 IS NULL OR u.key_id = ?2) AND (?3 IS NULL OR u.model = ?3)"
    };
}

/// Totals for every day from `since` (YYYY-MM-DD) to today, days without traffic as zeros.
pub async fn usage_days(
    pool: &SqlitePool,
    since: &str,
    f: &UsageFilter,
) -> sqlx::Result<Vec<DayUsage>> {
    sqlx::query_as(concat!(
        "WITH RECURSIVE days(day) AS (
             SELECT ?1 UNION ALL SELECT date(day, '+1 day') FROM days WHERE day < date('now', 'localtime')
         ),
         used AS (
             SELECT u.day, SUM(u.requests) AS requests, SUM(u.errors) AS errors,
                    SUM(u.prompt_tokens) AS prompt_tokens, SUM(u.completion_tokens) AS completion_tokens
             FROM usage_daily u ",
        usage_where!(),
        " GROUP BY u.day
         )
         SELECT days.day, COALESCE(used.requests, 0) AS requests, COALESCE(used.errors, 0) AS errors,
                COALESCE(used.prompt_tokens, 0) AS prompt_tokens, COALESCE(used.completion_tokens, 0) AS completion_tokens
         FROM days LEFT JOIN used ON used.day = days.day ORDER BY days.day"
    ))
    .bind(since)
    .bind(f.key_id)
    .bind(&f.model)
    .fetch_all(pool)
    .await
}

/// Totals from `since` on ("0000-00-00" = all time).
pub async fn usage_totals(
    pool: &SqlitePool,
    since: &str,
    f: &UsageFilter,
) -> sqlx::Result<UsageTotals> {
    sqlx::query_as(concat!(
        "SELECT COALESCE(SUM(u.requests), 0) AS requests, COALESCE(SUM(u.errors), 0) AS errors,
                COALESCE(SUM(u.prompt_tokens), 0) AS prompt_tokens,
                COALESCE(SUM(u.completion_tokens), 0) AS completion_tokens,
                CAST(SUM(u.latency_ms_sum) AS REAL) / NULLIF(SUM(u.latency_count), 0) AS avg_latency_ms,
                MIN(u.day) AS first_day
         FROM usage_daily u ",
        usage_where!()
    ))
    .bind(since)
    .bind(f.key_id)
    .bind(&f.model)
    .fetch_one(pool)
    .await
}

/// Totals per key from `since` on, biggest first (label NULL = no key or a deleted key).
pub async fn usage_per_key(
    pool: &SqlitePool,
    since: &str,
    f: &UsageFilter,
) -> sqlx::Result<Vec<UsageGroup>> {
    sqlx::query_as(concat!(
        "SELECT NULLIF(u.key_id, 0) AS key_id, k.name AS label, SUM(u.requests) AS requests, SUM(u.errors) AS errors,
                SUM(u.prompt_tokens) AS prompt_tokens, SUM(u.completion_tokens) AS completion_tokens, ",
        speed_cols!(),
        "
         FROM usage_daily u LEFT JOIN virtual_keys k ON k.id = u.key_id ",
        usage_where!(),
        "
         GROUP BY u.key_id ORDER BY SUM(u.prompt_tokens + u.completion_tokens) DESC, requests DESC"
    ))
    .bind(since)
    .bind(f.key_id)
    .bind(&f.model)
    .fetch_all(pool)
    .await
}

/// Totals per model from `since` on, biggest first.
pub async fn usage_per_model(
    pool: &SqlitePool,
    since: &str,
    f: &UsageFilter,
) -> sqlx::Result<Vec<UsageGroup>> {
    sqlx::query_as(concat!(
        "SELECT NULL AS key_id, u.model AS label, SUM(u.requests) AS requests, SUM(u.errors) AS errors,
                SUM(u.prompt_tokens) AS prompt_tokens, SUM(u.completion_tokens) AS completion_tokens, ",
        speed_cols!(),
        "
         FROM usage_daily u ",
        usage_where!(),
        "
         GROUP BY u.model ORDER BY SUM(u.prompt_tokens + u.completion_tokens) DESC, requests DESC"
    ))
    .bind(since)
    .bind(f.key_id)
    .bind(&f.model)
    .fetch_all(pool)
    .await
}

/// Models that appear in the usage history (for the filter).
pub async fn usage_models(pool: &SqlitePool) -> sqlx::Result<Vec<String>> {
    let rows: Vec<(String,)> =
        sqlx::query_as("SELECT DISTINCT model FROM usage_daily ORDER BY model")
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

/// Today's date in the database's local time.
pub async fn local_today(pool: &SqlitePool) -> sqlx::Result<String> {
    let (d,): (String,) = sqlx::query_as("SELECT date('now', 'localtime')")
        .fetch_one(pool)
        .await?;
    Ok(d)
}

/// The day `days - 1` days before today (local time), so a window of `days` includes today.
pub async fn local_day_ago(pool: &SqlitePool, days: i64) -> sqlx::Result<String> {
    let (d,): (String,) = sqlx::query_as("SELECT date('now', 'localtime', ?)")
        .bind(format!("-{} days", (days - 1).max(0)))
        .fetch_one(pool)
        .await?;
    Ok(d)
}

// --- upstreams added in the admin UI ---

#[derive(Debug, Clone, FromRow)]
pub struct DbUpstream {
    pub id: i64,
    pub name: String,
    pub base_url: String,
    pub api_key_enc: Option<String>,
    pub max_sessions: i64,
    pub session_idle_secs: i64,
    pub queue_max: i64,
    pub queue_timeout_secs: i64,
    pub read_timeout_secs: i64,
}

/// Values of an upstream to store. `api_key`: None = unchanged (update) / none (create),
/// Some(None) = remove, Some(Some((encrypted, hint))) = set.
pub struct UpstreamWrite<'a> {
    pub name: &'a str,
    pub base_url: &'a str,
    pub api_key: Option<Option<(String, String)>>,
    pub max_sessions: i64,
    pub session_idle_secs: i64,
    pub queue_max: i64,
    pub queue_timeout_secs: i64,
    pub read_timeout_secs: i64,
}

macro_rules! upstream_cols {
    () => {
        "id, name, base_url, api_key_enc, max_sessions, session_idle_secs, \
     queue_max, queue_timeout_secs, read_timeout_secs"
    };
}

pub async fn list_upstreams(pool: &SqlitePool) -> sqlx::Result<Vec<DbUpstream>> {
    sqlx::query_as(concat!("SELECT ", upstream_cols!(), " FROM upstreams ORDER BY name"))
    .fetch_all(pool)
    .await
}

pub async fn get_upstream(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<DbUpstream>> {
    sqlx::query_as(concat!("SELECT ", upstream_cols!(), " FROM upstreams WHERE id = ?"))
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// None = the name is taken.
pub async fn create_upstream(
    pool: &SqlitePool,
    u: &UpstreamWrite<'_>,
    now: i64,
) -> sqlx::Result<Option<i64>> {
    let (enc, hint) = u.api_key.clone().flatten().unzip();
    let res = sqlx::query(
        "INSERT INTO upstreams (name, base_url, api_key_enc, api_key_hint, max_sessions, session_idle_secs,
             queue_max, queue_timeout_secs, read_timeout_secs, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (name) DO NOTHING",
    )
    .bind(u.name)
    .bind(u.base_url)
    .bind(enc)
    .bind(hint)
    .bind(u.max_sessions)
    .bind(u.session_idle_secs)
    .bind(u.queue_max)
    .bind(u.queue_timeout_secs)
    .bind(u.read_timeout_secs)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;
    Ok((res.rows_affected() == 1).then(|| res.last_insert_rowid()))
}

/// The name does not change (it is the model prefix that keys and logs refer to).
pub async fn update_upstream(
    pool: &SqlitePool,
    id: i64,
    u: &UpstreamWrite<'_>,
    now: i64,
) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let res = sqlx::query(
        "UPDATE upstreams SET base_url = ?, max_sessions = ?, session_idle_secs = ?, queue_max = ?,
             queue_timeout_secs = ?, read_timeout_secs = ?, updated_at = ? WHERE id = ?",
    )
    .bind(u.base_url)
    .bind(u.max_sessions)
    .bind(u.session_idle_secs)
    .bind(u.queue_max)
    .bind(u.queue_timeout_secs)
    .bind(u.read_timeout_secs)
    .bind(now)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() != 1 {
        return Ok(false);
    }
    if let Some(k) = &u.api_key {
        let (enc, hint) = k.clone().unzip();
        sqlx::query("UPDATE upstreams SET api_key_enc = ?, api_key_hint = ? WHERE id = ?")
            .bind(enc)
            .bind(hint)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}

pub async fn delete_upstream(pool: &SqlitePool, id: i64) -> sqlx::Result<bool> {
    Ok(sqlx::query("DELETE FROM upstreams WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected()
        == 1)
}

/// Finds the local user linked to the account of a Kutup sign-in, or creates one at the
/// account's first sign-in when `auto_create` is on and its name is free.
///
/// The local user is the one linked to the account's stable subject. The username the provider
/// reports never selects an existing local user: whoever can pick that name at the provider
/// would take the local user over. An existing user is linked on purpose ([`link_oidc`]).
pub async fn oidc_user(
    pool: &SqlitePool,
    who: &Identity,
    cfg: &OidcConfig,
    now: i64,
) -> sqlx::Result<Result<i64, SignInRefusal>> {
    if !who.allowed(cfg) {
        return Ok(Err(SignInRefusal::NotAllowed));
    }
    let linked: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE oidc_sub = ?")
        .bind(&who.subject)
        .fetch_optional(pool)
        .await?;
    let id = match linked {
        Some(i) => i,
        None => {
            let taken: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE username = ?")
                .bind(&who.username)
                .fetch_optional(pool)
                .await?;
            let valid = crate::auth::check_username(&who.username).is_ok();
            let new = match who.new_user(cfg, valid, taken.is_some()) {
                Ok(n) => n,
                Err(why) => return Ok(Err(why)),
            };
            // '!' is not a passphrase hash: no passphrase signs this user in
            let r = sqlx::query(
                "INSERT INTO users (username, password_hash, is_admin, created_at, updated_at, oidc_sub)
                 VALUES (?, '!', ?, ?, ?, ?) ON CONFLICT DO NOTHING",
            )
            .bind(&new.username)
            .bind(new.is_admin)
            .bind(now)
            .bind(now)
            .bind(&who.subject)
            .execute(pool)
            .await?;
            if r.rows_affected() == 0 {
                // created by someone else in this instant
                return Ok(Err(SignInRefusal::UsernameTaken));
            }
            r.last_insert_rowid()
        }
    };
    if let Some(admin) = who.admin(cfg) {
        sqlx::query("UPDATE users SET is_admin = ? WHERE id = ?")
            .bind(admin)
            .bind(id)
            .execute(pool)
            .await?;
    }
    let disabled: bool = sqlx::query_scalar("SELECT disabled FROM users WHERE id = ?")
        .bind(id)
        .fetch_one(pool)
        .await?;
    Ok(if disabled { Err(SignInRefusal::Disabled) } else { Ok(id) })
}

/// Links a provider account (its subject) to a local user. Only called on purpose: for the
/// user's own signed-in session, or by an admin (the admin page, `link-oidc`).
pub async fn link_oidc(
    pool: &SqlitePool,
    user_id: i64,
    subject: &str,
) -> sqlx::Result<Result<(), LinkRefusal>> {
    let mut tx = pool.begin().await?;
    let current: Option<Option<String>> =
        sqlx::query_scalar("SELECT oidc_sub FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    let out = match current {
        None => Err(LinkRefusal::NoSuchUser),
        Some(Some(s)) if s == subject => Ok(()),
        Some(Some(_)) => Err(LinkRefusal::AlreadyLinked),
        Some(None) => {
            let owner: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE oidc_sub = ?")
                .bind(subject)
                .fetch_optional(&mut *tx)
                .await?;
            if owner.is_some() {
                Err(LinkRefusal::InUse)
            } else {
                sqlx::query("UPDATE users SET oidc_sub = ? WHERE id = ?")
                    .bind(subject)
                    .bind(user_id)
                    .execute(&mut *tx)
                    .await?;
                Ok(())
            }
        }
    };
    tx.commit().await?;
    Ok(out)
}

/// The provider subject the user is linked to.
pub async fn user_oidc_subject(pool: &SqlitePool, user_id: i64) -> sqlx::Result<Option<String>> {
    Ok(sqlx::query_scalar::<_, Option<String>>("SELECT oidc_sub FROM users WHERE id = ?").bind(user_id).fetch_optional(pool).await?.flatten())
}

/// Removes a local user's link and ends the user's sessions that began with Kutup sign-in;
/// `false` when the user does not exist or was not linked.
pub async fn unlink_oidc(pool: &SqlitePool, user_id: i64) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let r = sqlx::query("UPDATE users SET oidc_sub = NULL WHERE id = ? AND oidc_sub IS NOT NULL")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    let unlinked = r.rows_affected() == 1;
    if unlinked {
        sqlx::query("DELETE FROM sessions WHERE user_id = ? AND absolute_expires_at IS NOT NULL")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(unlinked)
}

#[cfg(test)]
pub async fn test_pool() -> SqlitePool {
    let opts = SqliteConnectOptions::new()
        .in_memory(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    sqlx::migrate!().run(&pool).await.unwrap();
    pool
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn daily_usage_survives_pruning() {
        let pool = test_pool().await;
        let a = create_key(&pool, "a", "ha", "kag-a", 1, None)
            .await
            .unwrap()
            .unwrap();
        let b = create_key(&pool, "b", "hb", "kag-b", 1, None)
            .await
            .unwrap()
            .unwrap();
        let now = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()) as i64;
        let log = |key: i64, at: i64, status: i64, p: i64, c: i64| NewLog {
            key_id: Some(key),
            upstream: "local".into(),
            model: "model-a".into(),
            endpoint: "chat/completions".into(),
            started_at: at,
            status,
            counted: status < 400,
            latency_ms: Some(100),
            prompt_tokens: Some(p),
            completion_tokens: Some(c),
            ..NewLog::default()
        };
        insert_log(&pool, &log(a, now, 200, 100, 10)).await.unwrap();
        insert_log(&pool, &log(a, now, 500, 0, 0)).await.unwrap();
        insert_log(&pool, &log(b, now - 2 * 86_400_000, 200, 50, 5))
            .await
            .unwrap();

        // the request log is pruned, the daily totals stay
        prune_logs(&pool, now + 1).await.unwrap();
        let f = UsageFilter::default();
        let all = usage_totals(&pool, "0000-00-00", &f).await.unwrap();
        assert_eq!(
            (
                all.requests,
                all.errors,
                all.prompt_tokens,
                all.completion_tokens
            ),
            (3, 1, 150, 15)
        );
        assert_eq!(all.avg_latency_ms, Some(100.0));

        let since = local_day_ago(&pool, 3).await.unwrap();
        let days = usage_days(&pool, &since, &f).await.unwrap();
        assert_eq!(
            days.len(),
            3,
            "today and the two days before, including the empty one"
        );
        assert_eq!(days[0].prompt_tokens, 50);
        assert_eq!(
            days[1],
            DayUsage {
                day: days[1].day.clone(),
                ..DayUsage::default()
            }
        );
        assert_eq!((days[2].requests, days[2].errors), (2, 1));
        assert_eq!(days[2].day, local_today(&pool).await.unwrap());

        let per_key = usage_per_key(&pool, &since, &f).await.unwrap();
        assert_eq!(per_key[0].label.as_deref(), Some("a"));
        let only_b = UsageFilter {
            key_id: Some(b),
            model: None,
        };
        assert_eq!(
            usage_totals(&pool, &since, &only_b)
                .await
                .unwrap()
                .prompt_tokens,
            50
        );
        let other_model = UsageFilter {
            key_id: None,
            model: Some("x/y".into()),
        };
        assert_eq!(
            usage_totals(&pool, &since, &other_model)
                .await
                .unwrap()
                .requests,
            0
        );
        assert_eq!(usage_models(&pool).await.unwrap(), vec!["local/model-a"]);
    }

    #[tokio::test]
    async fn keys_logs_and_usage() {
        let pool = test_pool().await;
        let id = create_key(&pool, "chat", "h1", "kag-abcd", 1, None)
            .await
            .unwrap()
            .unwrap();
        assert!(
            create_key(&pool, "CHAT", "h2", "kag-x", 1, None)
                .await
                .unwrap()
                .is_none(),
            "names are unique"
        );
        let k = key_by_hash(&pool, "h1").await.unwrap().unwrap();
        assert!(k.allows("local/model-a"));
        update_key(
            &pool,
            id,
            KeyUpdate {
                name: None,
                enabled: None,
                allowed_models: Some(Some(r#"["local/model-a"]"#.into())),
                limits: Some(&KeyLimits {
                    day_requests: Some(5),
                    ..Default::default()
                }),
                note: None,
                log_bodies: Some(true),
                expires_at: None,
            },
        )
        .await
        .unwrap();
        let k = get_key(&pool, id).await.unwrap().unwrap();
        assert!(k.allows("Local/Model-A") && !k.allows("local/Other"));
        assert_eq!(k.limits.day_requests, Some(5));
        assert!(k.log_bodies);

        let now = 10_000_000_000;
        for (ago_s, status, p, c) in [(30, 200, 10, 5), (7_200, 200, 100, 50), (40, 502, 0, 0)] {
            insert_log(
                &pool,
                &NewLog {
                    key_id: Some(id),
                    upstream: "local".into(),
                    model: "model-a".into(),
                    endpoint: "chat/completions".into(),
                    started_at: now - ago_s * 1000,
                    status,
                    counted: status < 400,
                    prompt_tokens: Some(p),
                    completion_tokens: Some(c),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        let log_id = insert_log(
            &pool,
            &NewLog {
                key_id: Some(id),
                upstream: "local".into(),
                model: "m".into(),
                endpoint: "chat/completions".into(),
                started_at: now - 1000,
                status: 200,
                counted: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        insert_body(
            &pool,
            log_id,
            &Body {
                request: "{}".into(),
                response: Some("hi".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(get_log(&pool, log_id).await.unwrap().unwrap().has_body);
        assert_eq!(
            get_body(&pool, log_id)
                .await
                .unwrap()
                .unwrap()
                .response
                .as_deref(),
            Some("hi")
        );
        assert_eq!(prune_bodies(&pool, now).await.unwrap(), 1);
        assert!(get_body(&pool, log_id).await.unwrap().is_none());
        let u = key_usage(&pool, id, now).await.unwrap();
        assert_eq!(
            u.hour,
            WindowUsage {
                tokens: 15,
                requests: 2
            },
            "errors do not count"
        );
        assert_eq!(
            u.day,
            WindowUsage {
                tokens: 165,
                requests: 3
            }
        );
        // a request the client abandoned after it was forwarded counts, with its estimate
        insert_log(
            &pool,
            &NewLog {
                key_id: Some(id),
                upstream: "local".into(),
                model: "model-a".into(),
                endpoint: "chat/completions".into(),
                started_at: now - 20_000,
                status: 499,
                counted: true,
                usage_estimated: true,
                prompt_tokens: Some(7),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let u = key_usage(&pool, id, now).await.unwrap();
        assert_eq!(u.hour, WindowUsage { tokens: 22, requests: 3 });
        assert!(logs(&pool, None, true, None, 10).await.unwrap()[0].usage_estimated);
        assert_eq!(logs(&pool, None, true, None, 10).await.unwrap().len(), 2);
        assert_eq!(
            logs(&pool, Some(id), false, None, 10).await.unwrap()[0]
                .key_name
                .as_deref(),
            Some("chat")
        );
        assert_eq!(
            usage_by_model(&pool, 0).await.unwrap()[0].label.as_deref(),
            Some("local/model-a")
        );
        assert_eq!(prune_logs(&pool, now - 3_600_000).await.unwrap(), 1);
        assert!(delete_key(&pool, id).await.unwrap());
    }

    #[tokio::test]
    async fn expiry_wildcards_speed_and_upstreams() {
        let pool = test_pool().await;
        let id = create_key(&pool, "k", "hk", "kag-k", 1, Some(2_000))
            .await
            .unwrap()
            .unwrap();
        let mut k = get_key(&pool, id).await.unwrap().unwrap();
        assert!(!k.expired(1_999) && k.expired(2_000));
        k.allowed_models = Some(r#"["api/gpt-4","local/*"]"#.into());
        assert!(k.allows("api/gpt-4") && k.allows("API/GPT-4"));
        assert!(!k.allows("api/gpt-6"), "only the listed model of api");
        assert!(k.allows("local/anything") && !k.allows("localx/m"));
        // a stored list that cannot be read allows nothing (not everything)
        for broken in ["", "not json", "{}", r#"["local/*""#, r#"[1]"#, "null"] {
            k.allowed_models = Some(broken.into());
            assert!(!k.allows("local/anything"), "{broken:?}");
        }
        k.allowed_models = Some("[]".into());
        assert!(!k.allows("local/anything"));
        k.allowed_models = None;
        assert!(k.allows("local/anything"));
        let ok = update_key(
            &pool,
            id,
            KeyUpdate {
                name: None,
                enabled: None,
                allowed_models: None,
                limits: None,
                note: None,
                log_bodies: None,
                expires_at: Some(None),
            },
        )
        .await
        .unwrap();
        assert!(
            ok && get_key(&pool, id)
                .await
                .unwrap()
                .unwrap()
                .expires_at
                .is_none()
        );

        // speed: only successful streamed answers count; idle never enters the sum
        let base = NewLog {
            key_id: Some(id),
            upstream: "local".into(),
            model: "m".into(),
            endpoint: "chat/completions".into(),
            stream: true,
            started_at: 1_000,
            status: 200,
            completion_tokens: Some(101),
            ttft_ms: Some(400),
            gen_ms: Some(2_000),
            ..NewLog::default()
        };
        insert_log(&pool, &base).await.unwrap();
        insert_log(
            &pool,
            &NewLog {
                status: 502,
                error: Some("x".into()),
                ..base.clone()
            },
        )
        .await
        .unwrap();
        insert_log(
            &pool,
            &NewLog {
                gen_ms: None,
                ttft_ms: None,
                stream: false,
                ..base.clone()
            },
        )
        .await
        .unwrap();
        let per = usage_per_model(&pool, "0000-00-00", &UsageFilter::default())
            .await
            .unwrap();
        assert_eq!(per[0].requests, 3);
        assert_eq!(per[0].tokens_per_sec, Some(50.0)); // 100 tokens after the first / 2 s
        assert_eq!(per[0].avg_ttft_ms, Some(400.0));

        // upstreams added in the UI
        let w = UpstreamWrite {
            name: "api",
            base_url: "https://api.example/v1",
            api_key: Some(Some(("v1:00".into(), "abcd".into()))),
            max_sessions: 2,
            session_idle_secs: 60,
            queue_max: 5,
            queue_timeout_secs: 30,
            read_timeout_secs: 60,
        };
        let uid = create_upstream(&pool, &w, 1).await.unwrap().unwrap();
        assert!(
            create_upstream(&pool, &UpstreamWrite { name: "API", ..w }, 1)
                .await
                .unwrap()
                .is_none()
        );
        let w2 = UpstreamWrite {
            name: "api",
            base_url: "https://api2.example/v1",
            api_key: None,
            max_sessions: 4,
            session_idle_secs: 60,
            queue_max: 5,
            queue_timeout_secs: 30,
            read_timeout_secs: 60,
        };
        assert!(update_upstream(&pool, uid, &w2, 2).await.unwrap());
        let row = get_upstream(&pool, uid).await.unwrap().unwrap();
        assert_eq!(
            (row.base_url.as_str(), row.max_sessions),
            ("https://api2.example/v1", 4)
        );
        assert_eq!(
            row.api_key_enc.as_deref(),
            Some("v1:00"),
            "key unchanged when not sent"
        );
        assert!(
            update_upstream(
                &pool,
                uid,
                &UpstreamWrite {
                    api_key: Some(None),
                    ..w2
                },
                3
            )
            .await
            .unwrap()
        );
        assert!(
            get_upstream(&pool, uid)
                .await
                .unwrap()
                .unwrap()
                .api_key_enc
                .is_none()
        );
        assert!(delete_upstream(&pool, uid).await.unwrap());
        assert!(list_upstreams(&pool).await.unwrap().is_empty());
    }

    fn who(subject: &str, username: &str, groups: &[&str]) -> Identity {
        Identity {
            subject: subject.into(),
            username: username.into(),
            groups: groups.iter().map(|g| g.to_string()).collect(),
            ..Default::default()
        }
    }

    fn oidc_cfg(admin_group: &str, auto_create: bool) -> OidcConfig {
        OidcConfig {
            issuer: "https://account.example.com".into(),
            client_id: "gateway".into(),
            client_secret_file: "/nonexistent".into(),
            label: "Kutup".into(),
            password_login: true,
            auto_create,
            admin_group: admin_group.into(),
            allowed_groups: vec![],
            session_hours: 24,
            ca_file: None,
        }
    }

    async fn user_row(pool: &SqlitePool, id: i64) -> (bool, Option<String>) {
        sqlx::query_as("SELECT is_admin, oidc_sub FROM users WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn oidc_never_links_by_name() {
        let pool = test_pool().await;
        let local = create_user(&pool, "alice", "hash", 1).await.unwrap().unwrap();

        // an account that merely has the name of a local admin gets nothing, whatever the config
        for cfg in [oidc_cfg("", true), oidc_cfg("admins", true), oidc_cfg("", false)] {
            for name in ["alice", "ALICE"] {
                let r = oidc_user(&pool, &who("sub-evil", name, &["admins"]), &cfg, 2).await.unwrap();
                assert_eq!(r, Err(SignInRefusal::UsernameTaken));
            }
            assert_eq!(user_row(&pool, local).await, (true, None), "the local admin is untouched");
        }

        // the user links the account explicitly; from then on the subject finds it
        assert_eq!(link_oidc(&pool, local, "sub-alice").await.unwrap(), Ok(()));
        assert_eq!(link_oidc(&pool, local, "sub-alice").await.unwrap(), Ok(()), "linking twice is fine");
        assert_eq!(link_oidc(&pool, local, "sub-other").await.unwrap(), Err(LinkRefusal::AlreadyLinked));
        // ... also after the provider renamed the account
        let r = oidc_user(&pool, &who("sub-alice", "alice.new", &[]), &oidc_cfg("", true), 3).await.unwrap();
        assert_eq!(r, Ok(local));
        // another account with the name still gets nothing
        let r = oidc_user(&pool, &who("sub-evil", "alice", &[]), &oidc_cfg("", true), 3).await.unwrap();
        assert_eq!(r, Err(SignInRefusal::UsernameTaken));

        // a subject belongs to one local user
        let bob = create_user(&pool, "bob", "hash", 1).await.unwrap().unwrap();
        assert_eq!(link_oidc(&pool, bob, "sub-alice").await.unwrap(), Err(LinkRefusal::InUse));
        assert_eq!(link_oidc(&pool, 999, "sub-x").await.unwrap(), Err(LinkRefusal::NoSuchUser));

        // unlinking ends the sessions that began with Kutup sign-in, and only those
        create_session(&pool, "pw", local, 100, 1_000, None).await.unwrap();
        let kutup = KutupSession { absolute_expires_at: 900, id_token: "h.c.s" };
        create_session(&pool, "sso", local, 100, 1_000, Some(kutup)).await.unwrap();
        create_session(&pool, "bob-sso", bob, 100, 1_000, Some(kutup)).await.unwrap();
        assert!(unlink_oidc(&pool, local).await.unwrap());
        assert!(session_user(&pool, "sso", 200).await.unwrap().is_none());
        assert!(session_user(&pool, "pw", 200).await.unwrap().is_some());
        assert!(session_user(&pool, "bob-sso", 200).await.unwrap().is_some());
        assert!(!unlink_oidc(&pool, local).await.unwrap());
        assert!(!unlink_oidc(&pool, 999).await.unwrap());
        assert_eq!(link_oidc(&pool, bob, "sub-alice").await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn oidc_first_sign_in_and_admin_sync() {
        let pool = test_pool().await;
        let cfg = oidc_cfg("admins", true);
        // a free name: a new user, admin by group
        let id = oidc_user(&pool, &who("s1", "carol", &["admins"]), &cfg, 1).await.unwrap().unwrap();
        assert_eq!(user_row(&pool, id).await, (true, Some("s1".into())));
        // the group is gone at the next sign-in: no longer an admin
        assert_eq!(oidc_user(&pool, &who("s1", "carol", &[]), &cfg, 2).await.unwrap(), Ok(id));
        assert!(!user_row(&pool, id).await.0);
        // admin_group = "": left as it is
        assert_eq!(oidc_user(&pool, &who("s1", "carol", &["admins"]), &oidc_cfg("", true), 3).await.unwrap(), Ok(id));
        assert!(!user_row(&pool, id).await.0);

        // without auto_create only linked accounts get in; odd names are refused
        let r = oidc_user(&pool, &who("s2", "dave", &[]), &oidc_cfg("", false), 4).await.unwrap();
        assert_eq!(r, Err(SignInRefusal::NotLinked));
        for name in ["", "has space", "x/y"] {
            let r = oidc_user(&pool, &who("s3", name, &[]), &cfg, 4).await.unwrap();
            assert_eq!(r, Err(SignInRefusal::UsernameInvalid));
        }
        let mut limited = cfg.clone();
        limited.allowed_groups = vec!["family".into()];
        assert_eq!(oidc_user(&pool, &who("s1", "carol", &[]), &limited, 5).await.unwrap(), Err(SignInRefusal::NotAllowed));
        sqlx::query("UPDATE users SET disabled = 1 WHERE id = ?").bind(id).execute(&pool).await.unwrap();
        assert_eq!(oidc_user(&pool, &who("s1", "carol", &[]), &cfg, 6).await.unwrap(), Err(SignInRefusal::Disabled));
    }

    #[tokio::test]
    async fn sessions_with_a_fixed_end() {
        let pool = test_pool().await;
        let u = create_user(&pool, "alice", "hash", 1).await.unwrap().unwrap();
        // a passphrase session slides; a Kutup session ends at its fixed end even when touched
        create_session(&pool, "pw", u, 100, 1_000, None).await.unwrap();
        let kutup = KutupSession { absolute_expires_at: 500, id_token: "h.c.s" };
        create_session(&pool, "sso", u, 100, 1_000, Some(kutup)).await.unwrap();
        let s = session_user(&pool, "sso", 499).await.unwrap().unwrap();
        assert_eq!(s.absolute_expires_at, Some(500));
        touch_session(&pool, "sso", 400, 9_000).await.unwrap();
        touch_session(&pool, "pw", 400, 9_000).await.unwrap();
        assert!(session_user(&pool, "sso", 500).await.unwrap().is_none());
        assert!(session_user(&pool, "pw", 500).await.unwrap().is_some());
        // ending a session hands back the ID token it began with
        assert_eq!(delete_session(&pool, "sso").await.unwrap().as_deref(), Some("h.c.s"));
        assert_eq!(delete_session(&pool, "sso").await.unwrap(), None);
        create_session(&pool, "sso2", u, 100, 1_000, Some(kutup)).await.unwrap();
        assert_eq!(prune_sessions(&pool, 500).await.unwrap(), 1);
        assert!(!session_user(&pool, "pw", 500).await.unwrap().unwrap().kutup_linked);
        assert_eq!(delete_session(&pool, "pw").await.unwrap(), None);
    }
}
