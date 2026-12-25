//! Automatic sleep/wake orchestration for upstreams that support vLLM's sleep mode
//! (`POST /sleep?level=1` and `POST /wake_up`, e.g. vLLM v0.35+ `--enable-sleep-mode`).
//!
//! When an upstream sets `sleep_idle_secs > 0`, the background ticker puts it to sleep
//! once no requests are in flight and it has been idle for `sleep_idle_secs`. When a new
//! request arrives, [`SleepState::ensure_awake`] transparently wakes it before forwarding
//! and holds an [`InflightGuard`] until the request completes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tracing::{info, warn};

use crate::config::Upstream;
use crate::models::api_key;
use crate::upstreams::Registry;

const SLEEP_OP_TIMEOUT: Duration = Duration::from_secs(30);

pub struct SleepState {
    sleeping: AtomicBool,
    inflight: AtomicUsize,
    last_used: std::sync::Mutex<Instant>,
    op: tokio::sync::Mutex<()>,
}

/// Keeps an upstream marked busy (preventing auto-sleep) until dropped.
pub struct InflightGuard {
    state: Arc<SleepState>,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.state.touch();
        self.state.inflight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl SleepState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sleeping: AtomicBool::new(false),
            inflight: AtomicUsize::new(0),
            last_used: std::sync::Mutex::new(Instant::now()),
            op: tokio::sync::Mutex::new(()),
        })
    }

    pub fn is_sleeping(&self) -> bool {
        self.sleeping.load(Ordering::SeqCst)
    }

    pub fn inflight(&self) -> usize {
        self.inflight.load(Ordering::SeqCst)
    }

    pub fn idle_secs(&self) -> u64 {
        self.last_used.lock().unwrap().elapsed().as_secs()
    }

    pub fn touch(&self) {
        *self.last_used.lock().unwrap() = Instant::now();
    }

    /// Ensures the upstream is awake and returns an [`InflightGuard`] that prevents
    /// auto-sleep until the request finishes. If `up.sleep_group` is set, any awake
    /// sibling in the same group is put to sleep before waking `up`.
    pub async fn ensure_awake(
        self: &Arc<Self>,
        registry: &Registry,
        http: &reqwest::Client,
        up: &Upstream,
    ) -> Result<InflightGuard, String> {
        // Fast path: already awake and no awake sibling in the same sleep_group (zero lock contention).
        if !self.is_sleeping() && !has_awake_sibling(registry, up) {
            self.inflight.fetch_add(1, Ordering::SeqCst);
            if !self.is_sleeping() && !has_awake_sibling(registry, up) {
                self.touch();
                return Ok(InflightGuard {
                    state: Arc::clone(self),
                });
            }
            // Raced with sleep_now or a sibling woke up: undo and take the serialized path.
            self.inflight.fetch_sub(1, Ordering::SeqCst);
        }

        let _lock = self.op.lock().await;
        sleep_siblings(registry, http, up).await;
        if self.is_sleeping() {
            let url = format!("{}/wake_up", root_url(&up.base_url));
            let started = Instant::now();
            let mut req = http.post(&url).timeout(SLEEP_OP_TIMEOUT);
            if let Some(key) = api_key(up) {
                req = req.bearer_auth(key);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("failed to wake upstream {}: {e}", up.name))?;
            if !resp.status().is_success() {
                let status = resp.status();
                return Err(format!(
                    "upstream {} wake_up returned HTTP {}",
                    up.name,
                    status.as_u16()
                ));
            }
            self.sleeping.store(false, Ordering::SeqCst);
            info!(
                upstream = %up.name,
                wake_ms = started.elapsed().as_millis() as u64,
                "woke upstream"
            );
        }
        self.inflight.fetch_add(1, Ordering::SeqCst);
        self.touch();
        Ok(InflightGuard {
            state: Arc::clone(self),
        })
    }

    /// Explicitly wakes an upstream (e.g. from the admin API).
    pub async fn wake_now(&self, http: &reqwest::Client, up: &Upstream) -> Result<bool, String> {
        let _lock = self.op.lock().await;
        if !self.is_sleeping() {
            self.touch();
            return Ok(false);
        }
        let url = format!("{}/wake_up", root_url(&up.base_url));
        let started = Instant::now();
        let mut req = http.post(&url).timeout(SLEEP_OP_TIMEOUT);
        if let Some(key) = api_key(up) {
            req = req.bearer_auth(key);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("failed to wake upstream {}: {e}", up.name))?;
        if !resp.status().is_success() {
            return Err(format!(
                "upstream {} wake_up returned HTTP {}",
                up.name,
                resp.status().as_u16()
            ));
        }
        self.sleeping.store(false, Ordering::SeqCst);
        self.touch();
        info!(
            upstream = %up.name,
            wake_ms = started.elapsed().as_millis() as u64,
            "woke upstream"
        );
        Ok(true)
    }

    /// Puts an upstream to sleep if no requests are in flight. Returns `Ok(true)` if
    /// it transitioned to sleeping, `Ok(false)` if already asleep or busy.
    pub async fn sleep_now(&self, http: &reqwest::Client, up: &Upstream) -> Result<bool, String> {
        let _lock = self.op.lock().await;
        if self.is_sleeping() || self.inflight() > 0 {
            return Ok(false);
        }
        let level = up.sleep_level.clamp(1, 2);
        let url = format!("{}/sleep?level={level}", root_url(&up.base_url));
        let started = Instant::now();
        let mut req = http.post(&url).timeout(SLEEP_OP_TIMEOUT);
        if let Some(key) = api_key(up) {
            req = req.bearer_auth(key);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("failed to sleep upstream {}: {e}", up.name))?;
        if !resp.status().is_success() {
            return Err(format!(
                "upstream {} sleep returned HTTP {}",
                up.name,
                resp.status().as_u16()
            ));
        }
        self.sleeping.store(true, Ordering::SeqCst);
        info!(
            upstream = %up.name,
            level,
            sleep_ms = started.elapsed().as_millis() as u64,
            "put upstream to sleep"
        );
        Ok(true)
    }
}

/// Strips a trailing `/` and `/v1` from an OpenAI base URL to get the server root
/// where vLLM exposes `/sleep` and `/wake_up`.
pub fn root_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    trimmed
        .strip_suffix("/v1")
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_string()
}

/// Returns true if any other upstream in the same `sleep_group` is currently awake.
fn has_awake_sibling(registry: &Registry, up: &Upstream) -> bool {
    let Some(group) = up.sleep_group.as_deref().filter(|g| !g.is_empty()) else {
        return false;
    };
    registry.list().iter().any(|other| {
        other.up.name != up.name
            && other.up.sleep_group.as_deref() == Some(group)
            && !other.sleep.is_sleeping()
    })
}

/// Puts awake siblings in the same `sleep_group` to sleep before waking `up`.
async fn sleep_siblings(registry: &Registry, http: &reqwest::Client, up: &Upstream) {
    let Some(group) = up.sleep_group.as_deref().filter(|g| !g.is_empty()) else {
        return;
    };
    for other in registry.list() {
        if other.up.name == up.name {
            continue;
        }
        if other.up.sleep_group.as_deref() == Some(group) && !other.sleep.is_sleeping() {
            if let Err(err) = other.sleep.sleep_now(http, &other.up).await {
                warn!(
                    upstream = %other.up.name,
                    group,
                    error = %err,
                    "failed to sleep sibling before wake"
                );
            }
        }
    }
}

/// Queries `GET /is_sleeping` once so the gateway knows if an upstream was already asleep on start.
async fn sync_initial_state(registry: &Registry, http: &reqwest::Client) {
    for e in registry.list() {
        if e.up.sleep_idle_secs == 0 && e.up.sleep_group.is_none() {
            continue;
        }
        let url = format!("{}/is_sleeping", root_url(&e.up.base_url));
        let mut req = http.get(&url).timeout(Duration::from_secs(5));
        if let Some(key) = api_key(&e.up) {
            req = req.bearer_auth(key);
        }
        if let Ok(resp) = req.send().await
            && resp.status().is_success()
            && let Ok(v) = resp.json::<serde_json::Value>().await
            && v["is_sleeping"].as_bool() == Some(true)
        {
            e.sleep.sleeping.store(true, Ordering::SeqCst);
            info!(upstream = %e.up.name, "upstream is already sleeping");
        }
    }
}

/// Periodically checks upstreams with `sleep_idle_secs > 0` and puts idle ones to sleep.
pub fn spawn_ticker(registry: Registry, http: reqwest::Client) {
    tokio::spawn(async move {
        sync_initial_state(&registry, &http).await;
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        loop {
            tick.tick().await;
            for e in registry.list() {
                if e.up.sleep_idle_secs == 0 {
                    continue;
                }
                if !e.sleep.is_sleeping()
                    && e.sleep.inflight() == 0
                    && e.sleep.idle_secs() >= e.up.sleep_idle_secs
                    && let Err(err) = e.sleep.sleep_now(&http, &e.up).await
                {
                    warn!(upstream = %e.up.name, error = %err, "auto-sleep failed");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, routing::post};
    use std::sync::atomic::AtomicUsize;

    fn test_upstream(base_url: String) -> Upstream {
        Upstream {
            name: "ocr".into(),
            kind: crate::config::UpstreamKind::Openai,
            base_url,
            api_key_env: None,
            max_sessions: 1,
            session_idle_secs: 0,
            queue_max: 4,
            queue_timeout_secs: 10,
            read_timeout_secs: 10,
            context_lengths: Default::default(),
            sleep_idle_secs: 60,
            sleep_level: 1,
            sleep_group: None,
            default_alias: false,
            default_reasoning_effort: None,
            id: None,
            api_key: None,
        }
    }

    #[test]
    fn root_url_strips_v1_and_slashes() {
        assert_eq!(root_url("http://10.17.17.20:8081/v1"), "http://10.17.17.20:8081");
        assert_eq!(root_url("http://10.17.17.20:8081/v1/"), "http://10.17.17.20:8081");
        assert_eq!(root_url("http://10.17.17.20:8081/"), "http://10.17.17.20:8081");
        assert_eq!(root_url("http://10.17.17.20:8081"), "http://10.17.17.20:8081");
    }

    #[tokio::test]
    async fn sleep_wake_and_inflight_guard() {
        let sleeps = Arc::new(AtomicUsize::new(0));
        let wakes = Arc::new(AtomicUsize::new(0));
        let s_cnt = sleeps.clone();
        let w_cnt = wakes.clone();
        let app = Router::new()
            .route(
                "/sleep",
                post(move || {
                    let s_cnt = s_cnt.clone();
                    async move {
                        s_cnt.fetch_add(1, Ordering::SeqCst);
                        StatusCode::OK
                    }
                }),
            )
            .route(
                "/wake_up",
                post(move || {
                    let w_cnt = w_cnt.clone();
                    async move {
                        w_cnt.fetch_add(1, Ordering::SeqCst);
                        StatusCode::OK
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let http = reqwest::Client::new();
        let up = test_upstream(format!("http://{addr}/v1"));
        let state = SleepState::new();

        // Put to sleep while idle.
        assert!(state.sleep_now(&http, &up).await.unwrap());
        assert!(state.is_sleeping());
        assert_eq!(sleeps.load(Ordering::SeqCst), 1);

        // Second sleep is a no-op.
        assert!(!state.sleep_now(&http, &up).await.unwrap());
        assert_eq!(sleeps.load(Ordering::SeqCst), 1);

        let registry = Registry::default();
        // ensure_awake transparently wakes and holds an inflight guard.
        let guard = state.ensure_awake(&registry, &http, &up).await.unwrap();
        assert!(!state.is_sleeping());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(state.inflight(), 1);

        // While a request is in flight, sleep_now refuses.
        assert!(!state.sleep_now(&http, &up).await.unwrap());
        assert!(!state.is_sleeping());

        // Dropping the guard allows sleeping again.
        drop(guard);
        assert_eq!(state.inflight(), 0);
        assert!(state.sleep_now(&http, &up).await.unwrap());
        assert!(state.is_sleeping());

        // Manual wake_now wakes it back up.
        assert!(state.wake_now(&http, &up).await.unwrap());
        assert!(!state.is_sleeping());
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }
}
