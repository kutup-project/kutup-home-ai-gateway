//! Users log in with username + passphrase and get an HttpOnly session cookie.
//!
//! - Passphrases are stored as argon2id hashes in the users table.
//! - The cookie holds a random 256-bit token; the database only stores its SHA-256.
//! - State-changing requests must come from an allowed Origin (CSRF protection on top of SameSite=Strict).

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::LazyLock;

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, header};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};

use crate::api::AppState;
use crate::db::{self, SessionUser};
use crate::error::ApiError;
use crate::now;

pub const COOKIE: &str = "kutup_ai_chat_session";
pub const MIN_PASSWORD_CHARS: usize = 12;
const MAX_PASSWORD_CHARS: usize = 1024;
/// Failed logins allowed per window before answering 429: from one client (address), and for
/// one username from all clients together. The second is higher so that one client cannot
/// lock a user out by guessing wrong on purpose, while guessing from many addresses is slowed.
const MAX_FAILURES_PER_CLIENT: usize = 10;
const MAX_FAILURES_PER_USER: usize = 50;
const FAILURE_WINDOW_SECS: i64 = 15 * 60;
/// Clients and usernames tracked at once; beyond this the least recently failed is forgotten.
const MAX_TRACKED: usize = 10_000;

/// Verified against when the username does not exist, so both cases take the same time.
static DUMMY_HASH: LazyLock<String> =
    LazyLock::new(|| hash_password("dummy passphrase for timing").expect("hash dummy"));

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| anyhow::anyhow!("hashing failed: {e}"))
}

pub fn verify_password(password: &str, phc: &str) -> bool {
    PasswordHash::new(phc).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

/// Runs the (slow) hash off the async runtime.
pub async fn hash_password_async(password: String) -> Result<String, ApiError> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|e| ApiError::Internal(e.into()))?
        .map_err(ApiError::Internal)
}

/// Verifies off the async runtime; `None` hash means "unknown user" (still costs one verify).
pub async fn verify_password_async(password: String, phc: Option<String>) -> bool {
    tokio::task::spawn_blocking(move || {
        let ok = verify_password(&password, phc.as_deref().unwrap_or(&DUMMY_HASH));
        ok && phc.is_some()
    })
    .await
    .unwrap_or(false)
}

pub fn check_new_password(p: &str) -> Result<(), ApiError> {
    let n = p.chars().count();
    if n < MIN_PASSWORD_CHARS {
        return Err(ApiError::bad(
            "password_too_short",
            format!("passphrase needs at least {MIN_PASSWORD_CHARS} characters"),
        )
        .param("min", MIN_PASSWORD_CHARS));
    }
    if n > MAX_PASSWORD_CHARS {
        return Err(ApiError::bad("password_too_long", "passphrase is too long"));
    }
    Ok(())
}

/// 1-32 chars: letters, digits, '.', '_', '-'.
pub fn check_username(u: &str) -> Result<(), ApiError> {
    let ok = (1..=32).contains(&u.len())
        && u.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(ApiError::bad(
            "username_invalid",
            "username: 1-32 characters, letters, digits, '.', '_' or '-'",
        )
        .param("max", 32))
    }
}

pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex(&bytes)
}

pub fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

pub fn session_cookie(token: &str, max_age_secs: i64, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age_secs}{secure}")
}

pub fn read_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, v)| *k == COOKIE && !v.is_empty())
        .map(|(_, v)| v.to_string())
}

/// Rejects state-changing requests whose Origin is missing or not allowed.
pub fn check_origin(
    method: &Method,
    headers: &HeaderMap,
    allowed: &[String],
) -> Result<(), ApiError> {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return Ok(());
    }
    match headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        Some(o) if allowed.iter().any(|a| a == o) => Ok(()),
        Some(_) => Err(ApiError::forbidden("origin_not_allowed", "origin not allowed")),
        None => Err(ApiError::forbidden("origin_missing", "missing Origin header")),
    }
}

/// Sliding-window counters of failed logins, per client and per username.
#[derive(Default)]
pub struct LoginLimiter {
    clients: Failures,
    users: Failures,
}

#[derive(Default)]
struct Failures(HashMap<String, VecDeque<i64>>);

impl Failures {
    fn count(&mut self, key: &str, now: i64) -> usize {
        let Some(q) = self.0.get_mut(key) else {
            return 0;
        };
        while q.front().is_some_and(|t| *t <= now - FAILURE_WINDOW_SECS) {
            q.pop_front();
        }
        if q.is_empty() {
            self.0.remove(key);
            return 0;
        }
        q.len()
    }

    fn add(&mut self, key: &str, now: i64, max: usize) {
        if !self.0.contains_key(key) && self.0.len() >= MAX_TRACKED {
            self.0
                .retain(|_, q| q.back().is_some_and(|t| *t > now - FAILURE_WINDOW_SECS));
            if self.0.len() >= MAX_TRACKED
                && let Some(oldest) = self
                    .0
                    .iter()
                    .min_by_key(|(_, q)| q.back().copied().unwrap_or(0))
                    .map(|(k, _)| k.clone())
            {
                self.0.remove(&oldest);
            }
        }
        let q = self.0.entry(key.to_string()).or_default();
        q.push_back(now);
        // more than the limit is never needed to decide
        while q.len() > max {
            q.pop_front();
        }
    }
}

/// Usernames are compared without case; anything longer than a username is one bucket.
fn user_key(username: &str) -> String {
    username.chars().take(64).flat_map(char::to_lowercase).collect()
}

impl LoginLimiter {
    /// `client` is the client's key ([`crate::client_ip::client_key`]).
    pub fn blocked(&mut self, client: &str, username: &str, now: i64) -> bool {
        self.clients.count(client, now) >= MAX_FAILURES_PER_CLIENT
            || self.users.count(&user_key(username), now) >= MAX_FAILURES_PER_USER
    }

    pub fn fail(&mut self, client: &str, username: &str, now: i64) {
        self.clients.add(client, now, MAX_FAILURES_PER_CLIENT);
        self.users
            .add(&user_key(username), now, MAX_FAILURES_PER_USER);
    }
}

/// When a session that is used at `now` expires: `session_secs` later, but not after its
/// fixed end (sessions that began with Kutup sign-in have one).
pub fn sliding_expiry(now: i64, session_secs: i64, absolute: Option<i64>) -> i64 {
    let sliding = now + session_secs;
    absolute.map_or(sliding, |a| a.min(sliding))
}

/// Extractor: a logged-in, enabled user. Also enforces the Origin check.
pub struct CurrentUser {
    pub user: SessionUser,
    pub token_hash: String,
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        check_origin(&parts.method, &parts.headers, &st.cfg.allowed_origins)?;
        let token = read_cookie(&parts.headers).ok_or(ApiError::Unauthorized)?;
        let token_hash = hash_token(&token);
        let now = now();
        let user = db::session_user(&st.pool, &token_hash, now)
            .await?
            .ok_or(ApiError::Unauthorized)?;
        // sliding expiry, written at most once per hour; never past the session's fixed end
        if now - user.last_seen > 3600 {
            let until = sliding_expiry(now, st.session_secs(), user.absolute_expires_at);
            db::touch_session(&st.pool, &token_hash, now, until).await?;
        }
        Ok(CurrentUser { user, token_hash })
    }
}

/// Extractor: like [`CurrentUser`] but must be an admin.
pub struct AdminUser(pub CurrentUser);

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        let cu = CurrentUser::from_request_parts(parts, st).await?;
        if !cu.user.is_admin {
            return Err(ApiError::forbidden("admins_only", "admins only"));
        }
        Ok(AdminUser(cu))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn password_roundtrip() {
        let h = hash_password("correct horse").unwrap();
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("x", "not a hash"));
    }

    #[tokio::test]
    async fn unknown_user_never_verifies() {
        assert!(!verify_password_async("dummy passphrase for timing".into(), None).await);
    }

    #[test]
    fn username_and_password_rules() {
        assert!(check_username("alice.a_1-x").is_ok());
        assert!(check_username("").is_err());
        assert!(check_username("bad name").is_err());
        assert!(check_username(&"a".repeat(33)).is_err());
        assert!(check_new_password("short").is_err());
        assert!(check_new_password("long enough pass").is_ok());
    }

    #[test]
    fn tokens() {
        let t = new_token();
        assert_eq!(t.len(), 64);
        assert_ne!(t, new_token());
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn cookie_parsing() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; kutup_ai_chat_session=tok; b=2"),
        );
        assert_eq!(read_cookie(&h).as_deref(), Some("tok"));
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("kutup_ai_chat_session="),
        );
        assert_eq!(read_cookie(&h), None);
    }

    #[test]
    fn origin_rules() {
        let allowed = vec!["https://chat.example.com".to_string()];
        let mut h = HeaderMap::new();
        assert!(check_origin(&Method::GET, &h, &allowed).is_ok());
        assert!(check_origin(&Method::POST, &h, &allowed).is_err());
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert!(check_origin(&Method::POST, &h, &allowed).is_err());
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://chat.example.com"),
        );
        assert!(check_origin(&Method::DELETE, &h, &allowed).is_ok());
    }

    #[test]
    fn limiter_is_per_client_and_per_username() {
        let mut l = LoginLimiter::default();
        for _ in 0..MAX_FAILURES_PER_CLIENT {
            assert!(!l.blocked("192.0.2.1", "alice", 1000));
            l.fail("192.0.2.1", "alice", 1000);
        }
        assert!(l.blocked("192.0.2.1", "alice", 1000));
        assert!(l.blocked("192.0.2.1", "bob", 1000), "the client is blocked for every username");
        // nobody else is locked out: not alice from her own address, not other users
        assert!(!l.blocked("198.51.100.2", "alice", 1000));
        assert!(!l.blocked("198.51.100.2", "bob", 1000));
        assert!(!l.blocked("192.0.2.1", "alice", 1000 + FAILURE_WINDOW_SECS));

        // guessing one username from many addresses is slowed down as well
        let mut l = LoginLimiter::default();
        for i in 0..MAX_FAILURES_PER_USER {
            l.fail(&format!("203.0.113.{i}"), "Alice", 2000);
        }
        assert!(l.blocked("198.51.100.2", "alice", 2000));
        assert!(!l.blocked("198.51.100.2", "bob", 2000));
        assert!(!l.blocked("198.51.100.2", "alice", 2000 + FAILURE_WINDOW_SECS));
    }

    #[test]
    fn limiter_memory_is_bounded() {
        let mut l = LoginLimiter::default();
        for i in 0..MAX_TRACKED + 500 {
            l.fail(&format!("client-{i}"), &format!("user-{i}"), 1000 + i as i64 / 100);
        }
        assert!(l.clients.0.len() <= MAX_TRACKED && l.users.0.len() <= MAX_TRACKED);
        for _ in 0..1000 {
            l.fail("one", "one", 5000);
        }
        assert_eq!(l.clients.0["one"].len(), MAX_FAILURES_PER_CLIENT);
    }

    #[test]
    fn fixed_end_caps_the_sliding_expiry() {
        assert_eq!(sliding_expiry(100, 1000, None), 1100);
        assert_eq!(sliding_expiry(100, 1000, Some(5000)), 1100);
        assert_eq!(sliding_expiry(100, 1000, Some(500)), 500);
    }
}
