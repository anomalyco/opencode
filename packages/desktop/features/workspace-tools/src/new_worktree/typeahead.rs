//! The branch picker's search, as Desktop's typeahead machine runs it (`ui/src/forms/typeahead/machine.ts`):
//! a cached or empty query answers at once, a typed one waits for typing to pause (100 ms in
//! the branch picker, `selector.tsx:202`) and then asks the server. While one is pending the
//! rows narrow to what's typed, or stay on screen dimmed (`stale`) when nothing would remain,
//! so speculative rows never flash. Only the current query's failure is `Failed`; a request
//! that doesn't answer in 15 s fails (`TYPEAHEAD_REQUEST_TIMEOUT_MS`).

use rune::machine::Effects;
use rustc_hash::FxHashMap;

/// `delay={100}` in `new-session/workspace/selector.tsx`.
pub(crate) const DEBOUNCE: f64 = 0.1;
/// `TYPEAHEAD_REQUEST_TIMEOUT_MS`.
pub(crate) const TIMEOUT: f64 = 15.0;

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
    /// Latest dispatched request generation per query in the active open session; prevents an
    /// older reply arriving after a newer request settled from overwriting fresher cached rows.
    latest_gen: FxHashMap<String, u64>,
    /// Monotonic counter bumped on open, close, and every request dispatch.
    request_gen: u64,
    /// Generation of the active open session; replies with older generations are rejected.
    session_gen: u64,
}

impl Default for Typeahead {
    fn default() -> Self {
        Typeahead {
            phase: Phase::Ready,
            cache: FxHashMap::default(),
            shown: Vec::new(),
            stale: false,
            input: String::new(),
            latest_gen: FxHashMap::default(),
            request_gen: 0,
            session_gen: 0,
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
            && self.latest_gen.is_empty()
            && self.latest_gen.capacity() == 0
    }

    fn bump_gen(&mut self) -> u64 {
        self.request_gen = self.request_gen.wrapping_add(1);
        if self.request_gen == 0 {
            self.request_gen = 1;
        }
        self.request_gen
    }

    fn reset_session(&mut self) {
        self.phase = Phase::Ready;
        self.cache = FxHashMap::default();
        self.shown = Vec::new();
        self.stale = false;
        self.input = String::new();
        self.latest_gen = FxHashMap::default();
    }

    fn record_dispatched(&mut self, query: &str, generation: u64) {
        if let Some(slot) = self.latest_gen.get_mut(query) {
            *slot = generation;
        } else {
            self.latest_gen.insert(query.to_owned(), generation);
        }
    }

    pub(crate) fn accepts_reply(&self, query: &str, generation: u64, has_items: bool) -> bool {
        if !gen_at_least(generation, self.session_gen)
            || self.latest_gen.get(query).copied() != Some(generation)
        {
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
                        // Every open revalidates the list, keeping the last on screen meanwhile
                        // (`branch-machine.ts:159-172`).
                        let generation = self.bump_gen();
                        self.record_dispatched("", generation);
                        Effects::one(Effect::Request { query: String::new(), generation })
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
                if !gen_at_least(generation, self.session_gen)
                    || self.latest_gen.get(query).copied() != Some(generation)
                {
                    return Effects::none();
                }
                if matches!(&self.phase, Phase::Loading { query: q, generation: want, .. } if q == query && *want != generation) {
                    return Effects::none();
                }
                // Every latest-generation answer fills the cache; only the matching pending query settles the list.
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
                self.session_gen = self.bump_gen();
                Effects::none()
            }
        }
    }

    fn load(&mut self, query: String, now: f64) -> Effects<Effect> {
        let due = now + TIMEOUT;
        let generation = self.bump_gen();
        self.record_dispatched(&query, generation);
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
        total = total.saturating_add(
            self.latest_gen
                .capacity()
                .saturating_mul(size_of::<String>() + size_of::<u64>() + 1),
        );
        for k in self.latest_gen.keys() {
            total = total.saturating_add(k.capacity());
        }
        total
    }
}

/// Wraparound-safe ordering check that `a` is at least as recent as `b` (`a >= b` mod `2^64`).
fn gen_at_least(a: u64, b: u64) -> bool {
    a.wrapping_sub(b) < (u64::MAX / 2)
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
