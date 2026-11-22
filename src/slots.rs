//! Session slots with a fair queue, one scheduler per upstream.
//!
//! - At most `max` sessions hold a slot. A session id is the virtual key plus the
//!   client's `X-Session-Id` (one session per key when the header is absent).
//! - A session's requests run immediately while it holds a slot (also several at once).
//! - A slot is freed when its session has had no request running for `idle`.
//! - Other sessions wait in FIFO order; the queue has a maximum length and each waiter
//!   a timeout. A tick (and every finished request) hands free slots to the queue.
//! - A request that goes away (its client disconnected, its handler was dropped) leaves the
//!   queue at once, and gives back a slot it was granted but never used: [`Ticket`] and
//!   [`Lease`] clean up when dropped.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::oneshot;

#[derive(Debug, PartialEq, Eq)]
pub enum QueueError {
    /// Too many requests already waiting.
    Full,
    /// Waited longer than the queue timeout.
    Timeout,
}

struct Held {
    key_id: Option<i64>,
    in_flight: u32,
    since: Instant,
    last_active: Instant,
    /// A request of the session has run with this slot. False only between the moment a
    /// waiter is granted the slot and the moment it takes it; a slot that is given back
    /// before that is free at once (there is no warm cache to keep).
    used: bool,
}

struct Waiter {
    ticket: u64,
    session: String,
    key_id: Option<i64>,
    enqueued: Instant,
    tx: oneshot::Sender<()>,
}

#[derive(Default)]
struct State {
    held: HashMap<String, Held>,
    queue: VecDeque<Waiter>,
    next_ticket: u64,
}

pub struct Slots {
    pub name: String,
    max: AtomicUsize,
    idle_ms: AtomicU64,
    queue_max: AtomicUsize,
    state: Mutex<State>,
}

/// A running request. Dropping it marks the request finished (the session keeps its slot).
pub struct Lease {
    slots: Arc<Slots>,
    session: String,
}

impl Drop for Lease {
    fn drop(&mut self) {
        {
            let mut st = self.slots.state.lock().unwrap();
            if let Some(h) = st.held.get_mut(&self.session) {
                h.in_flight = h.in_flight.saturating_sub(1);
                h.last_active = Instant::now();
            }
        }
        self.slots.dispatch();
    }
}

/// A request that is waiting: its place in line, and the wait itself. Dropping it (before
/// [`Ticket::wait`] returned a lease) leaves the queue and gives back a slot granted meanwhile.
pub struct Ticket {
    slots: Arc<Slots>,
    ticket: u64,
    session: String,
    rx: oneshot::Receiver<()>,
    /// The granted slot was turned into a [`Lease`].
    taken: bool,
}

impl Ticket {
    /// 1-based place in the queue (0 once granted or gone).
    pub fn position(&self) -> usize {
        let st = self.slots.state.lock().unwrap();
        st.queue
            .iter()
            .position(|w| w.ticket == self.ticket)
            .map_or(0, |p| p + 1)
    }

    /// Waits until a slot is granted or `timeout` passes.
    pub async fn wait(mut self, timeout: Duration) -> Result<Lease, QueueError> {
        match tokio::time::timeout(timeout, &mut self.rx).await {
            Ok(Ok(())) => {
                if let Some(h) = self.slots.state.lock().unwrap().held.get_mut(&self.session) {
                    h.used = true;
                }
                self.taken = true;
                Ok(Lease {
                    slots: self.slots.clone(),
                    session: self.session.clone(),
                })
            }
            // dropping the ticket leaves the queue
            _ => Err(QueueError::Timeout),
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if self.taken {
            return;
        }
        let gave_back = {
            let mut st = self.slots.state.lock().unwrap();
            st.queue.retain(|w| w.ticket != self.ticket);
            // granted, but the request went away (or timed out in the same instant)
            let granted = self.rx.try_recv().is_ok();
            if granted && let Some(h) = st.held.get_mut(&self.session) {
                h.in_flight = h.in_flight.saturating_sub(1);
                if h.in_flight == 0 && !h.used {
                    st.held.remove(&self.session);
                }
            }
            granted
        };
        if gave_back {
            self.slots.dispatch();
        }
    }
}

/// Either a slot right away, or a place in the queue.
pub enum Entry {
    Ready(Lease),
    Queued(Ticket),
}

#[derive(Debug, Serialize)]
pub struct HeldView {
    pub session: String,
    pub key_id: Option<i64>,
    pub in_flight: u32,
    pub held_secs: u64,
    pub idle_secs: u64,
    /// Seconds until the slot is freed if the session stays idle (None while a request runs).
    pub frees_in_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct QueueView {
    pub session: String,
    pub key_id: Option<i64>,
    pub waited_secs: u64,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub upstream: String,
    pub max_sessions: usize,
    pub idle_secs: u64,
    pub held: Vec<HeldView>,
    pub queue: Vec<QueueView>,
}

impl Slots {
    pub fn new(name: &str, max: usize, idle: Duration, queue_max: usize) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            max: AtomicUsize::new(max),
            idle_ms: AtomicU64::new(idle.as_millis() as u64),
            queue_max: AtomicUsize::new(queue_max),
            state: Mutex::new(State::default()),
        })
    }

    /// New limits for an edited upstream; sessions holding a slot keep it.
    pub fn reconfigure(&self, max: usize, idle: Duration, queue_max: usize) {
        self.max.store(max, Relaxed);
        self.idle_ms.store(idle.as_millis() as u64, Relaxed);
        self.queue_max.store(queue_max, Relaxed);
        self.dispatch();
    }

    fn max(&self) -> usize {
        self.max.load(Relaxed)
    }

    fn idle(&self) -> Duration {
        Duration::from_millis(self.idle_ms.load(Relaxed))
    }

    /// Takes a slot for `session` if it holds one or one is free and nobody is waiting;
    /// otherwise joins the queue.
    pub fn enter(
        self: &Arc<Self>,
        session: &str,
        key_id: Option<i64>,
    ) -> Result<Entry, QueueError> {
        let now = Instant::now();
        let mut st = self.state.lock().unwrap();
        if let Some(h) = st.held.get_mut(session) {
            h.in_flight += 1;
            h.last_active = now;
            h.used = true;
            return Ok(Entry::Ready(Lease {
                slots: self.clone(),
                session: session.into(),
            }));
        }
        self.expire(&mut st, now);
        if st.held.len() < self.max() && st.queue.is_empty() {
            st.held.insert(
                session.into(),
                Held {
                    key_id,
                    in_flight: 1,
                    since: now,
                    last_active: now,
                    used: true,
                },
            );
            return Ok(Entry::Ready(Lease {
                slots: self.clone(),
                session: session.into(),
            }));
        }
        if st.queue.len() >= self.queue_max.load(Relaxed) {
            return Err(QueueError::Full);
        }
        let (tx, rx) = oneshot::channel();
        st.next_ticket += 1;
        let ticket = st.next_ticket;
        st.queue.push_back(Waiter {
            ticket,
            session: session.into(),
            key_id,
            enqueued: now,
            tx,
        });
        Ok(Entry::Queued(Ticket {
            slots: self.clone(),
            ticket,
            session: session.into(),
            rx,
            taken: false,
        }))
    }

    /// Frees idle slots and hands free slots to waiting requests, in order.
    pub fn dispatch(&self) {
        let now = Instant::now();
        let mut st = self.state.lock().unwrap();
        self.expire(&mut st, now);
        let mut i = 0;
        while i < st.queue.len() {
            let session = st.queue[i].session.clone();
            let already = st.held.contains_key(&session);
            // waiters of a session that already holds a slot go first; others need a free slot,
            // and only the first of those may take it (FIFO)
            if !already
                && (st.held.len() >= self.max()
                    || st
                        .queue
                        .iter()
                        .take(i)
                        .any(|w| !st.held.contains_key(&w.session)))
            {
                i += 1;
                continue;
            }
            let w = st.queue.remove(i).expect("index checked");
            let key_id = w.key_id;
            let h = st.held.entry(session.clone()).or_insert(Held {
                key_id,
                in_flight: 0,
                since: now,
                last_active: now,
                used: false,
            });
            h.in_flight += 1;
            h.last_active = now;
            if w.tx.send(()).is_err() {
                // the waiter is gone (a dropped ticket leaves the queue itself; this is the
                // instant in between)
                if let Some(h) = st.held.get_mut(&session) {
                    h.in_flight -= 1;
                    if h.in_flight == 0 && !h.used {
                        st.held.remove(&session);
                    }
                }
            }
        }
    }

    fn expire(&self, st: &mut State, now: Instant) {
        st.held
            .retain(|_, h| h.in_flight > 0 || now.duration_since(h.last_active) < self.idle());
    }

    /// Frees a session's slot now if no request of it is running (admin action).
    pub fn release(&self, session: &str) -> bool {
        let freed = {
            let mut st = self.state.lock().unwrap();
            match st.held.get(session) {
                Some(h) if h.in_flight == 0 => st.held.remove(session).is_some(),
                _ => false,
            }
        };
        if freed {
            self.dispatch();
        }
        freed
    }

    pub fn status(&self) -> Status {
        let now = Instant::now();
        let mut st = self.state.lock().unwrap();
        self.expire(&mut st, now);
        let mut held: Vec<HeldView> = st
            .held
            .iter()
            .map(|(s, h)| {
                let idle = now.duration_since(h.last_active).as_secs();
                HeldView {
                    session: s.clone(),
                    key_id: h.key_id,
                    in_flight: h.in_flight,
                    held_secs: now.duration_since(h.since).as_secs(),
                    idle_secs: if h.in_flight > 0 { 0 } else { idle },
                    frees_in_secs: (h.in_flight == 0)
                        .then(|| self.idle().as_secs().saturating_sub(idle)),
                }
            })
            .collect();
        held.sort_by_key(|h| std::cmp::Reverse(h.held_secs));
        let queue = st
            .queue
            .iter()
            .map(|w| QueueView {
                session: w.session.clone(),
                key_id: w.key_id,
                waited_secs: now.duration_since(w.enqueued).as_secs(),
            })
            .collect();
        Status {
            upstream: self.name.clone(),
            max_sessions: self.max(),
            idle_secs: self.idle().as_secs(),
            held,
            queue,
        }
    }
}

/// Runs `dispatch` every couple of seconds so idle slots are handed on without new traffic.
pub fn spawn_ticker(registry: crate::upstreams::Registry) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tick.tick().await;
            for e in registry.list() {
                e.slots.dispatch();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(e: Entry) -> Lease {
        match e {
            Entry::Ready(l) => l,
            Entry::Queued(_) => panic!("expected a slot"),
        }
    }

    fn queued(e: Entry) -> Ticket {
        match e {
            Entry::Queued(t) => t,
            Entry::Ready(_) => panic!("expected to wait"),
        }
    }

    #[tokio::test]
    async fn sessions_keep_slots_and_others_queue_in_order() {
        let s = Slots::new("u", 2, Duration::from_millis(200), 10);
        let a = ready(s.enter("a", Some(1)).unwrap());
        let _b = ready(s.enter("b", Some(2)).unwrap());
        // a session that holds a slot gets more requests through immediately
        let a2 = ready(s.enter("a", Some(1)).unwrap());
        drop(a2);
        // full: c and d wait, in order
        let c = queued(s.enter("c", None).unwrap());
        let d = queued(s.enter("d", None).unwrap());
        assert_eq!((c.position(), d.position()), (1, 2));

        // a finishes, but keeps its slot while idle time has not passed
        drop(a);
        s.dispatch();
        assert_eq!(c.position(), 1);

        // after the idle time a's slot goes to c (first in line), not d
        tokio::time::sleep(Duration::from_millis(250)).await;
        s.dispatch();
        let c_lease = c.wait(Duration::from_secs(1)).await.unwrap();
        assert_eq!(d.position(), 1);
        let st = s.status();
        assert_eq!(st.held.len(), 2);
        assert!(st.held.iter().any(|h| h.session == "c" && h.in_flight == 1));
        drop(c_lease);
        let _ = d;
    }

    #[tokio::test]
    async fn queue_limit_timeout_and_release() {
        let s = Slots::new("u", 1, Duration::from_secs(600), 1);
        let a = ready(s.enter("a", None).unwrap());
        let b = queued(s.enter("b", None).unwrap());
        assert_eq!(s.enter("c", None).err(), Some(QueueError::Full));
        assert_eq!(
            b.wait(Duration::from_millis(50)).await.err(),
            Some(QueueError::Timeout)
        );
        assert!(
            s.status().queue.is_empty(),
            "a timed-out waiter leaves the queue"
        );

        // an admin can free an idle slot; a running one cannot be freed
        assert!(!s.release("a"));
        drop(a);
        let w = queued(s.enter("w", None).unwrap());
        assert!(s.release("a"));
        assert!(w.wait(Duration::from_secs(1)).await.is_ok());
    }

    #[tokio::test]
    async fn same_session_waiter_skips_the_line() {
        let s = Slots::new("u", 1, Duration::from_secs(600), 10);
        let a = ready(s.enter("a", None).unwrap());
        let other = queued(s.enter("x", None).unwrap());
        // "a" holds the slot, so its next request runs even though x waits
        let a2 = ready(s.enter("a", None).unwrap());
        drop((a, a2));
        assert_eq!(
            other.position(),
            1,
            "x still waits: a keeps the slot while idle"
        );
    }

    #[tokio::test]
    async fn a_dropped_waiter_leaves_the_queue() {
        let s = Slots::new("u", 1, Duration::from_secs(600), 2);
        let a = ready(s.enter("a", None).unwrap());
        // two requests wait; their handlers are cancelled (clients disconnected)
        let b = queued(s.enter("b", None).unwrap());
        let c = queued(s.enter("c", None).unwrap());
        assert_eq!(s.enter("d", None).err(), Some(QueueError::Full));
        let waiting = tokio::spawn(b.wait(Duration::from_secs(600)));
        tokio::task::yield_now().await;
        waiting.abort();
        let _ = waiting.await;
        drop(c);
        assert!(s.status().queue.is_empty(), "cancelled waiters do not fill the queue");
        // so the queue has room again, and the next one gets the slot when it is free
        let d = queued(s.enter("d", None).unwrap());
        assert_eq!(d.position(), 1);
        drop(a);
        assert!(s.release("a"));
        let lease = d.wait(Duration::from_secs(1)).await.unwrap();
        assert_eq!(s.status().held.len(), 1);
        drop(lease);
    }

    #[tokio::test]
    async fn a_slot_granted_to_a_waiter_that_left_goes_to_the_next() {
        let s = Slots::new("u", 1, Duration::from_secs(600), 10);
        let a = ready(s.enter("a", None).unwrap());
        let b = queued(s.enter("b", None).unwrap());
        let c = queued(s.enter("c", None).unwrap());
        drop(a);
        assert!(s.release("a"));
        // b was granted the slot but goes away before taking it
        assert!(s.status().held.iter().any(|h| h.session == "b" && h.in_flight == 1));
        drop(b);
        // not held idle for ten minutes: c runs now
        let lease = c.wait(Duration::from_millis(200)).await.expect("c gets the slot");
        let st = s.status();
        assert_eq!((st.held.len(), st.held[0].session.as_str()), (1, "c"));
        drop(lease);

        // a session that already used its slot keeps it when one of its waiters leaves
        let s = Slots::new("u", 1, Duration::from_secs(600), 10);
        let a = ready(s.enter("a", None).unwrap());
        let x = queued(s.enter("x", None).unwrap());
        drop(a);
        assert!(s.release("a"));
        let x1 = x.wait(Duration::from_secs(1)).await.unwrap();
        drop(x1);
        assert_eq!(s.status().held[0].session, "x", "x keeps its slot while idle");
    }

    #[tokio::test]
    async fn a_timed_out_waiter_frees_what_it_was_granted() {
        let s = Slots::new("u", 1, Duration::from_secs(600), 10);
        let a = ready(s.enter("a", None).unwrap());
        let b = queued(s.enter("b", None).unwrap());
        assert_eq!(b.wait(Duration::from_millis(20)).await.err(), Some(QueueError::Timeout));
        drop(a);
        assert!(s.release("a"));
        assert!(s.status().held.is_empty() && s.status().queue.is_empty());
    }
}
