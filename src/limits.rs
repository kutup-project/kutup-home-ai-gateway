//! Per-key limits, enforced at admission.
//!
//! Usage is known only when a request ends, so checking the log alone lets any number of
//! requests through at once. Here a request is admitted and its share is reserved in one
//! step: a request is refused when the key's logged usage in a window **plus what its requests
//! in flight have reserved** reaches the limit. A reservation is one request and an estimate
//! of its tokens (see [`estimate_tokens`]); it is given back in the same step that writes the
//! request's log row, so usage is never counted twice and never missing in between.

use std::collections::HashMap;
use std::future::Future;

use sqlx::SqlitePool;
use tokio::sync::Mutex;

use crate::db::{self, VirtualKey};

/// Estimated tokens of `bytes` of text or JSON: one token per 4 bytes, rounded up.
///
/// Used where the upstream gave no usage: to reserve for a request that is starting (the
/// request body, plus `max_tokens` when the client set it), and to charge a request that ended
/// without a usage report (request body for the prompt, the text sent back for the completion).
pub fn estimate_tokens(bytes: usize) -> i64 {
    i64::try_from(bytes.div_ceil(4)).unwrap_or(i64::MAX)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct InFlight {
    requests: i64,
    tokens: i64,
}

/// What requests in flight have reserved, per key.
#[derive(Default)]
pub struct Ledger {
    in_flight: Mutex<HashMap<i64, InFlight>>,
}

/// One admitted request's share; give it back with [`Ledger::settle`].
#[derive(Debug)]
pub struct Reservation {
    key_id: i64,
    tokens: i64,
}

#[derive(Debug)]
pub enum Refused {
    /// A limit of the key is reached.
    Limit {
        limit: i64,
        kind: &'static str,
        window: &'static str,
    },
    Database(sqlx::Error),
}

impl Ledger {
    /// Admits a request of `key` and reserves `tokens` for it, or refuses it.
    pub async fn admit(
        &self,
        pool: &SqlitePool,
        key: &VirtualKey,
        tokens: i64,
        now_ms: i64,
    ) -> Result<Reservation, Refused> {
        let tokens = tokens.max(0);
        // held across the read and the reservation: admissions happen one at a time
        let mut in_flight = self.in_flight.lock().await;
        let l = &key.limits;
        let limited = [
            l.hour_tokens,
            l.day_tokens,
            l.week_tokens,
            l.month_tokens,
            l.hour_requests,
            l.day_requests,
            l.week_requests,
            l.month_requests,
        ]
        .iter()
        .any(Option::is_some);
        if limited {
            let u = db::key_usage(pool, key.id, now_ms)
                .await
                .map_err(Refused::Database)?;
            let f = in_flight.get(&key.id).copied().unwrap_or_default();
            let checks = [
                ("hour", "tokens", l.hour_tokens, u.hour.tokens, f.tokens),
                ("hour", "requests", l.hour_requests, u.hour.requests, f.requests),
                ("day", "tokens", l.day_tokens, u.day.tokens, f.tokens),
                ("day", "requests", l.day_requests, u.day.requests, f.requests),
                ("week", "tokens", l.week_tokens, u.week.tokens, f.tokens),
                ("week", "requests", l.week_requests, u.week.requests, f.requests),
                ("30 days", "tokens", l.month_tokens, u.month.tokens, f.tokens),
                ("30 days", "requests", l.month_requests, u.month.requests, f.requests),
            ];
            for (window, kind, limit, used, reserved) in checks {
                if let Some(limit) = limit
                    && used.saturating_add(reserved) >= limit
                {
                    return Err(Refused::Limit {
                        limit,
                        kind,
                        window,
                    });
                }
            }
        }
        let e = in_flight.entry(key.id).or_default();
        e.requests += 1;
        e.tokens = e.tokens.saturating_add(tokens);
        Ok(Reservation {
            key_id: key.id,
            tokens,
        })
    }

    /// Runs `write` (which records the request's real usage) and gives the reservation back,
    /// as one step with respect to admissions.
    pub async fn settle<T>(&self, r: Reservation, write: impl Future<Output = T>) -> T {
        let mut in_flight = self.in_flight.lock().await;
        let out = write.await;
        if let Some(e) = in_flight.get_mut(&r.key_id) {
            e.requests -= 1;
            e.tokens = (e.tokens - r.tokens).max(0);
            if e.requests <= 0 {
                in_flight.remove(&r.key_id);
            }
        }
        out
    }

    #[cfg(test)]
    pub async fn reserved(&self, key_id: i64) -> (i64, i64) {
        let f = self
            .in_flight
            .lock()
            .await
            .get(&key_id)
            .copied()
            .unwrap_or_default();
        (f.requests, f.tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{KeyLimits, KeyUpdate, NewLog};

    async fn key_with(pool: &SqlitePool, limits: KeyLimits) -> VirtualKey {
        let id = db::create_key(pool, "k", "hash", "kag-k", 1, None)
            .await
            .unwrap()
            .unwrap();
        db::update_key(
            pool,
            id,
            KeyUpdate {
                name: None,
                enabled: None,
                allowed_models: None,
                limits: Some(&limits),
                note: None,
                log_bodies: None,
                expires_at: None,
            },
        )
        .await
        .unwrap();
        db::get_key(pool, id).await.unwrap().unwrap()
    }

    fn row(key: &VirtualKey, at: i64, prompt: i64, completion: i64) -> NewLog {
        NewLog {
            key_id: Some(key.id),
            upstream: "local".into(),
            model: "m".into(),
            endpoint: "chat/completions".into(),
            started_at: at,
            status: 200,
            counted: true,
            prompt_tokens: Some(prompt),
            completion_tokens: Some(completion),
            ..Default::default()
        }
    }

    #[test]
    fn estimates() {
        assert_eq!(estimate_tokens(0), 0);
        assert_eq!(estimate_tokens(1), 1);
        assert_eq!(estimate_tokens(4), 1);
        assert_eq!(estimate_tokens(4001), 1001);
    }

    #[tokio::test]
    async fn parallel_requests_cannot_pass_a_request_limit() {
        let pool = db::test_pool().await;
        let key = key_with(
            &pool,
            KeyLimits {
                hour_requests: Some(2),
                ..Default::default()
            },
        )
        .await;
        let ledger = Ledger::default();
        let now = 10_000_000;
        // nothing is logged yet, but the requests in flight count
        let a = ledger.admit(&pool, &key, 10, now).await.unwrap();
        let b = ledger.admit(&pool, &key, 10, now).await.unwrap();
        let refused = ledger.admit(&pool, &key, 10, now).await.unwrap_err();
        assert!(
            matches!(refused, Refused::Limit { limit: 2, kind: "requests", window: "hour" }),
            "{refused:?}"
        );
        // one fails upstream (not counted): its place is free again
        ledger
            .settle(a, async {
                let failed = NewLog {
                    status: 502,
                    counted: false,
                    ..row(&key, now, 0, 0)
                };
                db::insert_log(&pool, &failed).await.unwrap()
            })
            .await;
        let c = ledger.admit(&pool, &key, 10, now).await.unwrap();
        // both succeed: the limit is reached by what is logged, nothing stays reserved
        for r in [b, c] {
            ledger
                .settle(r, async { db::insert_log(&pool, &row(&key, now, 5, 5)).await.unwrap() })
                .await;
        }
        assert_eq!(ledger.reserved(key.id).await, (0, 0));
        assert!(ledger.admit(&pool, &key, 10, now).await.is_err());
        // an hour later the window has moved on
        assert!(ledger.admit(&pool, &key, 10, now + 3_601_000).await.is_ok());
    }

    #[tokio::test]
    async fn token_reservations_are_settled_with_real_usage() {
        let pool = db::test_pool().await;
        let key = key_with(
            &pool,
            KeyLimits {
                day_tokens: Some(1_000),
                ..Default::default()
            },
        )
        .await;
        let ledger = Ledger::default();
        let now = 10_000_000;
        let a = ledger.admit(&pool, &key, 600, now).await.unwrap();
        let b = ledger.admit(&pool, &key, 300, now).await.unwrap();
        assert_eq!(ledger.reserved(key.id).await, (2, 900));
        // 900 reserved of 1000: there is room left, so one more starts; then it is full
        let c = ledger.admit(&pool, &key, 200, now).await.unwrap();
        assert!(matches!(
            ledger.admit(&pool, &key, 1, now).await,
            Err(Refused::Limit { limit: 1_000, kind: "tokens", window: "day" })
        ));
        // the first one used far less than reserved: the difference is free again
        ledger
            .settle(a, async { db::insert_log(&pool, &row(&key, now, 40, 10)).await.unwrap() })
            .await;
        assert_eq!(ledger.reserved(key.id).await, (2, 500));
        let d = ledger.admit(&pool, &key, 100, now).await.unwrap();
        for r in [b, c, d] {
            ledger
                .settle(r, async { db::insert_log(&pool, &row(&key, now, 300, 100)).await.unwrap() })
                .await;
        }
        // 50 + 3 * 400 logged
        assert!(ledger.admit(&pool, &key, 1, now).await.is_err());
    }

    #[tokio::test]
    async fn keys_without_limits_are_not_held_back() {
        let pool = db::test_pool().await;
        let key = key_with(&pool, KeyLimits::default()).await;
        let ledger = Ledger::default();
        let mut all = Vec::new();
        for _ in 0..50 {
            all.push(ledger.admit(&pool, &key, i64::MAX / 4, 1).await.unwrap());
        }
        for r in all {
            ledger.settle(r, async {}).await;
        }
        assert_eq!(ledger.reserved(key.id).await, (0, 0));
    }
}
