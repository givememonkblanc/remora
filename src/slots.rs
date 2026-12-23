use crate::config::Model;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default)]
struct State {
    active: usize,
    running: HashMap<String, usize>,
    disabled: bool,
    queue: VecDeque<Ticket>,
    sequence: u64,
}

struct Ticket {
    id: u64,
    model: String,
    parallel: usize,
}

pub struct Pool {
    limit: usize,
    state: Mutex<State>,
    changed: Notify,
}

pub struct Permit {
    pool: Arc<Pool>,
    model: String,
    waiting: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub enum Rejection {
    Full,
    Expired,
    Unavailable,
}

impl State {
    fn ready(&self, limit: usize, m: &Model) -> bool {
        self.active < limit
            && self.running.get(&m.id).copied().unwrap_or(0) < m.parallel
            && self.eligible().is_none()
    }
    fn eligible(&self) -> Option<u64> {
        self.queue
            .iter()
            .find(|item| self.running.get(&item.model).copied().unwrap_or(0) < item.parallel)
            .map(|item| item.id)
    }
}

impl Pool {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            state: Mutex::default(),
            changed: Notify::new(),
        })
    }
    pub fn disable(&self) {
        self.state.lock().unwrap().disabled = true;
        self.changed.notify_waiters();
    }
    pub fn available(&self) -> bool {
        !self.state.lock().unwrap().disabled
    }
    pub fn busy(&self, m: &Model) -> bool {
        let s = self.state.lock().unwrap();
        s.disabled || !s.ready(self.limit, m)
    }
    pub fn metrics(&self, m: &Model) -> Value {
        let s = self.state.lock().unwrap();
        let mut data = json!({"active":s.running.get(&m.id).copied().unwrap_or(0),"parallel":m.parallel,
            "waiting":s.queue.iter().filter(|t|t.model==m.id).count(),"queue":m.queue});
        if let Some(id) = &m.allocation {
            data["allocation"] = json!(id);
            data["allocationActive"] = json!(s.active);
            data["allocationLimit"] = json!(self.limit);
            data["allocationAvailable"] = json!(!s.disabled);
        }
        data
    }
    pub async fn enter(self: &Arc<Self>, m: &Model) -> Result<Permit, Rejection> {
        let mut permit = {
            let mut s = self.state.lock().unwrap();
            if s.disabled {
                return Err(Rejection::Unavailable);
            }
            if s.ready(self.limit, m) {
                s.active += 1;
                *s.running.entry(m.id.clone()).or_default() += 1;
                return Ok(Permit {
                    pool: self.clone(),
                    model: m.id.clone(),
                    waiting: None,
                });
            }
            if s.queue.iter().filter(|t| t.model == m.id).count() >= m.queue {
                return Err(Rejection::Full);
            }
            s.sequence += 1;
            let id = s.sequence;
            s.queue.push_back(Ticket {
                id,
                model: m.id.clone(),
                parallel: m.parallel,
            });
            Permit {
                pool: self.clone(),
                model: m.id.clone(),
                waiting: Some(id),
            }
        };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(m.queue_ms);
        loop {
            // Register before checking capacity so a concurrent release cannot be missed.
            let changed = self.changed.notified();
            {
                let mut s = self.state.lock().unwrap();
                if s.disabled {
                    return Err(Rejection::Unavailable);
                }
                if s.active < self.limit && s.eligible() == permit.waiting {
                    s.queue.retain(|item| Some(item.id) != permit.waiting);
                    s.active += 1;
                    *s.running.entry(m.id.clone()).or_default() += 1;
                    permit.waiting = None;
                    self.changed.notify_waiters();
                    return Ok(permit);
                }
            }
            tokio::time::timeout_at(deadline, changed)
                .await
                .map_err(|_| Rejection::Expired)?;
        }
    }
}

// Dropping a queued HTTP future or streaming body releases exactly its own reservation.
impl Drop for Permit {
    fn drop(&mut self) {
        let mut s = self.pool.state.lock().unwrap();
        if let Some(id) = self.waiting {
            s.queue.retain(|t| t.id != id);
        } else {
            s.active -= 1;
            *s.running.get_mut(&self.model).unwrap() -= 1;
        }
        drop(s);
        self.pool.changed.notify_waiters();
    }
}
