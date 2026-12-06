//! Changed files' diffs (Desktop's `turn-diffs.ts`): each finished run's diff, read from
//! `GET /api/session/:id/diff?from=<the run's first prompt>` when its row first asks, kept in
//! a bounded LRU cache (`READY_CAP`) and re-read on Retry or after eviction.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use serde_json::Value;
use session_view::turn_diff::State as View;

use crate::App;

const READY_CAP: usize = 16;

enum State {
    Loading,
    Ready { diffs: Vec<Value>, seq: Cell<u64> },
    Failed,
}

/// By session and first prompt.
#[derive(Default)]
pub struct TurnDiffs {
    states: HashMap<(String, String), State>,
    seq: Cell<u64>,
    /// Asked for while drawing, read on the next poll.
    wanted: RefCell<Vec<(String, String)>>,
    waker: Option<rune::Waker>,
}

impl TurnDiffs {
    fn next_seq(&self) -> u64 {
        let next = self.seq.get().wrapping_add(1);
        self.seq.set(next);
        next
    }

    fn insert_ready(&mut self, key: (String, String), mut diffs: Vec<Value>) {
        diffs.shrink_to_fit();
        let seq = Cell::new(self.next_seq());
        self.states.insert(key, State::Ready { diffs, seq });
        while self.states.values().filter(|s| matches!(s, State::Ready { .. })).count() > READY_CAP {
            let oldest = self
                .states
                .iter()
                .filter_map(|(k, s)| match s { State::Ready { seq, .. } => Some((k, seq.get())), _ => None })
                .min_by_key(|&(_, seq)| seq)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => { self.states.remove(&k); }
                None => break,
            }
        }
    }

    pub fn view(&self, session: &str, from: &str) -> View<'_> {
        match self.states.get(&(session.to_owned(), from.to_owned())) {
            Some(State::Ready { diffs, seq }) => {
                seq.set(self.next_seq());
                View::Ready(diffs)
            }
            Some(State::Failed) => View::Failed,
            Some(State::Loading) => View::Loading,
            None => {
                self.wanted.borrow_mut().push((session.to_owned(), from.to_owned()));
                if let Some(w) = &self.waker {
                    w();
                }
                View::Loading
            }
        }
    }

    pub fn set_waker(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    pub fn retry(&mut self, session: &str, from: &str) {
        self.states.remove(&(session.to_owned(), from.to_owned()));
    }

    pub fn has_any(&self, pred: &dyn Fn(&str) -> bool) -> bool {
        self.states.keys().any(|(session, _)| pred(session))
    }

    pub fn retain(&mut self, keep: &dyn Fn(&str) -> bool) {
        self.states.retain(|(session, _), _| keep(session));
    }

    pub fn forget(&mut self, session: &str) {
        self.states.retain(|(s, _), _| s != session);
    }
}

impl App {
    /// Starts reading the diffs drawing asked for; true when one landed or failed at once.
    pub fn poll_turn_diffs(&mut self) -> bool {
        let wanted = std::mem::take(&mut *self.turn_diffs.wanted.borrow_mut());
        let mut changed = false;
        for key in wanted {
            if self.turn_diffs.states.contains_key(&key) {
                continue;
            }
            if !matches!(*self.source, crate::Source::Live { .. }) {
                self.turn_diffs.states.insert(key, State::Failed);
                changed = true;
                continue;
            }
            self.turn_diffs.states.insert(key.clone(), State::Loading);
            let path = format!("/api/session/{}/diff?from={}", crate::switcher::encode(&key.0), crate::switcher::encode(&key.1));
            self.job(move |server| {
                let loaded = match server.get_within(&path, std::time::Duration::from_secs(30)) {
                    Ok(mut v) => v
                        .get_mut("data")
                        .and_then(Value::as_array_mut)
                        .map(std::mem::take)
                        .or_else(|| v.as_array_mut().map(std::mem::take)),
                    Err(_) => None,
                };
                Box::new(move |s: &mut App, _| match loaded {
                    Some(diffs) => s.turn_diffs.insert_ready(key, diffs),
                    None => { s.turn_diffs.states.insert(key, State::Failed); }
                })
            });
        }
        changed
    }
}
