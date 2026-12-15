//! The branch picker's search, as Desktop's typeahead machine runs it (`ui/src/forms/typeahead/machine.ts`):
//! a cached or empty query answers at once, a typed one waits for typing to pause (100 ms in
//! the branch picker, `selector.tsx:202`) and then asks the server. While one is pending the
//! rows narrow to what's typed, or stay on screen dimmed (`stale`) when nothing would remain,
//! so speculative rows never flash. Only the current query's failure is `Failed`; a request
//! that doesn't answer in 15 s fails (`TYPEAHEAD_REQUEST_TIMEOUT_MS`).

use std::cell::RefCell;
use std::collections::VecDeque;

use rune::machine::Effects;
use rustc_hash::FxHashMap;

/// `delay={100}` in `new-session/workspace/selector.tsx`.
pub(crate) const DEBOUNCE: f64 = 0.1;
/// `TYPEAHEAD_REQUEST_TIMEOUT_MS`.
pub(crate) const TIMEOUT: f64 = 15.0;
const MAX_IN_FLIGHT: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Phase {
    Ready,
    Failed,
    /// Waiting for typing to pause before asking for `query`.
    Debouncing { query: String, due: f64 },
    /// Asked for `query` under monotonic `generation`; it fails at `due`.
    Loading { query: String, due: f64, generation: u64 },
}

#[derive(Clone, Debug)]
pub(crate) struct Typeahead {
    pub phase: Phase,
    /// Each query's answer while the picker is open.
    cache: FxHashMap<String, Vec<String>>,
    pub shown: Vec<String>,
    pub stale: bool,
    /// The field's text, trimmed.
    input: String,
    /// Monotonic counter bumped on open, close, and every request dispatch.
    request_gen: u64,
    /// Generation of the active open session; replies with older generations are rejected.
    session_gen: u64,
    /// Bounded FIFO stamping outgoing `(directory, query)` reads with their dispatch generation.
    in_flight: RefCell<VecDeque<(String, String, u64)>>,
}

impl Default for Typeahead {
    fn default() -> Self {
        Typeahead {
            phase: Phase::Ready,
            cache: FxHashMap::default(),
            shown: Vec::new(),
            stale: false,
            input: String::new(),
            request_gen: 0,
            session_gen: 0,
            in_flight: RefCell::new(VecDeque::new()),
        }
    }
}

pub(crate) enum Event<'a> {
    /// The picker opens on the parent's list (`initial`): `None` while it loads.
    Opened { initial: Option<&'a [String]>, failed: bool, now: f64 },
    /// The field's text is now `input` (`input.changed`).
    Input { input: &'a str, now: f64 },
    Tick { now: f64 },
    /// The parent's opening list changed (`initial.synced`): an open picker on the empty query
    /// shows it, unless its own request for it is on the way.
    Synced(&'a [String]),
    /// The server's branches for `query` stamped with `generation`; `None` when it failed.
    Answered { query: &'a str, generation: u64, items: Option<Vec<String>> },
    /// The popover closed: drop cached queries, shown rows, input text, and pending timers.
    Closed,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Effect {
    WakeAt(f64),
    Request { query: String, generation: u64 },
}

impl Typeahead {
    pub fn pending(&self) -> bool {
        matches!(self.phase, Phase::Debouncing { .. } | Phase::Loading { .. })
    }

    pub fn failed(&self) -> bool {
        self.phase == Phase::Failed
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.phase == Phase::Ready
            && !self.stale
            && self.cache.is_empty()
            && self.cache.capacity() == 0
            && self.shown.is_empty()
            && self.shown.capacity() == 0
            && self.input.is_empty()
            && self.input.capacity() == 0
    }

    fn bump_gen(&mut self) -> u64 {
        self.request_gen = self.request_gen.wrapping_add(1).max(1);
        self.request_gen
    }

    fn reset_session(&mut self) {
        self.phase = Phase::Ready;
        self.cache = FxHashMap::default();
        self.shown = Vec::new();
        self.stale = false;
        self.input = String::new();
    }

    pub(crate) fn next_revalidation_gen(&mut self) -> u64 {
        self.bump_gen()
    }

    pub(crate) fn record_request(&self, directory: String, query: String, generation: u64) {
        let mut q = self.in_flight.borrow_mut();
        while q.len() >= MAX_IN_FLIGHT {
            q.pop_front();
        }
        q.push_back((directory, query, generation));
    }

    pub(crate) fn take_reply_gen(&self, directory: &str, query: &str) -> u64 {
        let mut q = self.in_flight.borrow_mut();
        let popped = q
            .iter()
            .position(|(d, s, _)| d == directory && s == query)
            .and_then(|pos| q.remove(pos))
            .map(|(_, _, g)| g);
        if q.is_empty() && q.capacity() > 0 {
            *q = VecDeque::new();
        }
        popped.unwrap_or_else(|| match self.phase {
            Phase::Loading { generation, .. } => generation,
            _ => self.request_gen,
        })
    }

    pub(crate) fn accepts_reply(&self, query: &str, generation: u64, has_items: bool) -> bool {
        if generation < self.session_gen {
            return false;
        }
        match &self.phase {
            Phase::Loading { query: q, generation: want, .. } if q == query => generation == *want,
            _ => has_items,
        }
    }

    pub fn step(&mut self, event: Event<'_>) -> Effects<Effect> {
        match event {
            Event::Opened { initial, failed, now } => {
                self.reset_session();
                self.session_gen = self.bump_gen();
                match initial {
                    Some(_) if failed => {
                        self.phase = Phase::Failed;
                        Effects::none()
                    }
                    Some(items) => {
                        items.clone_into(&mut self.shown);
                        self.cache.insert(String::new(), items.to_vec());
                        Effects::none()
                    }
                    None => self.load(String::new(), now),
                }
            }
            Event::Input { input, now } => {
                let next = input.trim();
                if next == self.input {
                    return Effects::none();
                }
                next.clone_into(&mut self.input);
                if self.input.capacity() > 4096 && self.input.len() < 512 {
                    self.input.shrink_to(512);
                }
                if let Some(cached) = self.cache.get(next) {
                    self.shown.clone_from(cached);
                    if self.shown.capacity() > 256 && self.shown.len() < 64 {
                        self.shown.shrink_to(64);
                    }
                    (self.stale, self.phase) = (false, Phase::Ready);
                    return Effects::none();
                }
                let lower = next.to_lowercase();
                let narrowed: Vec<String> = self.shown.iter().filter(|b| contains_lowered(b.as_str(), &lower)).cloned().collect();
                if narrowed.is_empty() {
                    self.stale = !self.shown.is_empty();
                } else {
                    (self.shown, self.stale) = (narrowed, false);
                }
                if next.is_empty() {
                    return self.load(String::new(), now);
                }
                let due = now + DEBOUNCE;
                self.phase = Phase::Debouncing { query: next.to_owned(), due };
                Effects::one(Effect::WakeAt(due))
            }
            Event::Tick { now } => match &self.phase {
                Phase::Debouncing { query, due } if now + 1e-9 >= *due => {
                    let query = query.clone();
                    self.load(query, now)
                }
                Phase::Loading { due, .. } if now + 1e-9 >= *due => {
                    (self.shown, self.stale, self.phase) = (Vec::new(), false, Phase::Failed);
                    Effects::none()
                }
                _ => Effects::none(),
            },
            Event::Synced(items) => {
                if self.input.is_empty() && !matches!(self.phase, Phase::Loading { .. }) {
                    self.cache.insert(String::new(), items.to_vec());
                    items.clone_into(&mut self.shown);
                    if self.shown.capacity() > 256 && self.shown.len() < 64 {
                        self.shown.shrink_to(64);
                    }
                    (self.stale, self.phase) = (false, Phase::Ready);
                }
                Effects::none()
            }
            Event::Answered { query, generation, items } => {
                if generation < self.session_gen {
                    return Effects::none();
                }
                if matches!(&self.phase, Phase::Loading { query: q, generation: want, .. } if q == query && *want != generation) {
                    return Effects::none();
                }
                // Every current-session answer fills the cache; only the matching pending query settles the list.
                if let Some(items) = &items {
                    self.cache.insert(query.to_owned(), items.clone());
                }
                if !matches!(&self.phase, Phase::Loading { query: q, generation: want, .. } if q == query && *want == generation) {
                    return Effects::none();
                }
                match items {
                    Some(items) => (self.shown, self.stale, self.phase) = (items, false, Phase::Ready),
                    None => (self.shown, self.stale, self.phase) = (Vec::new(), false, Phase::Failed),
                }
                Effects::none()
            }
            Event::Closed => {
                self.reset_session();
                let _ = self.bump_gen();
                Effects::none()
            }
        }
    }

    fn load(&mut self, query: String, now: f64) -> Effects<Effect> {
        let due = now + TIMEOUT;
        let generation = self.bump_gen();
        self.phase = Phase::Loading { query: query.clone(), due, generation };
        Effects::two(Effect::Request { query, generation }, Effect::WakeAt(due))
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .cache
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<Vec<String>>() + 1)
            .saturating_add(self.shown.capacity().saturating_mul(size_of::<String>()))
            .saturating_add(self.input.capacity());
        if let Phase::Debouncing { query, .. } | Phase::Loading { query, .. } = &self.phase {
            total = total.saturating_add(query.capacity());
        }
        for (k, v) in &self.cache {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(v.capacity().saturating_mul(size_of::<String>()));
            for item in v {
                total = total.saturating_add(item.capacity());
            }
        }
        for item in &self.shown {
            total = total.saturating_add(item.capacity());
        }
        if let Ok(q) = self.in_flight.try_borrow() {
            total = total.saturating_add(q.capacity().saturating_mul(size_of::<(String, String, u64)>()));
            for (d, s, _) in q.iter() {
                total = total.saturating_add(d.capacity()).saturating_add(s.capacity());
            }
        }
        total
    }
}

/// `hay.to_lowercase().contains(lower)`, where `lower` is already lowercased. An ASCII branch
/// name against an ASCII query matches in place with `eq_ignore_ascii_case` instead of
/// allocating a lowercase copy per row; anything else keeps the Unicode lowercase.
fn contains_lowered(hay: &str, lower: &str) -> bool {
    if !(hay.is_ascii() && lower.is_ascii()) {
        return hay.to_lowercase().contains(lower);
    }
    let needle = lower.as_bytes();
    needle.is_empty() || hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}
