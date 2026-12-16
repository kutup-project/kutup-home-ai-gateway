//! The live list of upstreams: the config file's, then those added in the admin UI.
//! Each has its session slots; editing an upstream keeps its slots (and their sessions).

use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::config::Upstream;
use crate::sleep::SleepState;
use crate::slots::Slots;

pub struct Entry {
    pub up: Upstream,
    pub slots: Arc<Slots>,
    pub sleep: Arc<SleepState>,
}

#[derive(Clone, Default)]
pub struct Registry(Arc<RwLock<Vec<Arc<Entry>>>>);

impl Registry {
    pub fn list(&self) -> Vec<Arc<Entry>> {
        self.0.read().unwrap().clone()
    }

    pub fn get(&self, name: &str) -> Option<Arc<Entry>> {
        self.0
            .read()
            .unwrap()
            .iter()
            .find(|e| e.up.name.eq_ignore_ascii_case(name))
            .cloned()
    }

    /// Adds an upstream, or replaces the one with the same name (keeping its slots).
    pub fn upsert(&self, up: Upstream) {
        let mut list = self.0.write().unwrap();
        let idle = Duration::from_secs(up.session_idle_secs);
        match list
            .iter()
            .position(|e| e.up.name.eq_ignore_ascii_case(&up.name))
        {
            Some(i) => {
                let slots = list[i].slots.clone();
                let sleep = list[i].sleep.clone();
                slots.reconfigure(up.max_sessions, idle, up.queue_max);
                list[i] = Arc::new(Entry { up, slots, sleep });
            }
            None => {
                let slots = Slots::new(&up.name, up.max_sessions, idle, up.queue_max);
                let sleep = SleepState::new();
                list.push(Arc::new(Entry { up, slots, sleep }));
            }
        }
    }

    /// Removes an upstream; requests already running finish normally.
    pub fn remove(&self, name: &str) -> bool {
        let mut list = self.0.write().unwrap();
        let before = list.len();
        list.retain(|e| !e.up.name.eq_ignore_ascii_case(name));
        list.len() != before
    }
}
