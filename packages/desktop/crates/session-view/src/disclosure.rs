//! Opening and closing a disclosure: Desktop's `DisclosureState` (`session-ui/src/components/
//! disclosure-machine.ts:23-36`) for every disclosure in the timeline, keyed by its key.
//!
//! A disclosure the reader never toggled isn't listed and follows its default (Desktop's
//! `touched: false`: `props.open ?? defaultOpen`, `disclosure-machine.ts:135`). Toggling one
//! makes it the reader's: [`Disclosure::Open`] or [`Disclosure::Shut`]. A fold (a tool group, a
//! Compacted summary) that shuts keeps what it showed laid out under its row's clip while the row
//! springs shut on its own 0.20 s spring (`Timeline disclosures`), then follows its default shut
//! again ([`Disclosure::Shutting`]). Nothing here paints: the row's height folds and its clip
//! reveals or hides what it holds, so a tall block never wipes a mask down the timeline (#1795,
//! #1809). Desktop's deferred body mounts (`DisclosureMount`) have no counterpart: Rune builds a
//! body in the frame it opens.

mod ops;
mod retain;
mod scope;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub mod split_bridge;
mod timers;

use std::collections::HashMap;
use std::sync::Arc;

use rune::machine::Effects;
use rune::{El, Spring, Transition, Tx, col};
use rune_knobs::{Group, Knob, Knobs};

use crate::TimelineHost;

/// A tool group folding open or shut, as a critically damped spring's duration: Kit asked for
/// 150-200 ms, ease out, no bounce. However long the group, only what shows of it moves.
pub const FOLD_SPEED: Knob = Knob::new("Fold speed", 0.08, 0.5, 0.20).step(0.01).about("Seconds a tool group takes to fold");

/// How deep a fold's bottom edge feathers while it moves, opening and shutting: soft enough
/// that lines dissolve into the rows below rather than being cut, crisp again once it lands.
pub const FOLD_FEATHER: Knob = Knob::new("Fold edge", 0.0, 64.0, 24.0).step(1.0).about("Points the moving edge fades over");

/// Prefix of expanded inline-diff unchanged-line gap keys stored in [`Disclosures`].
pub(crate) const DIFF_GAP_PREFIX: &str = "__diff_gap__:";

/// How a timeline disclosure opens and closes: on the fold spring, or at once.
pub const FOLD_MOTION: Knob = Knob::choice("Timeline disclosures", &["0.20 s spring", "Instant"], 0)
    .about("Spring for opening and closing timeline blocks")
    .hints(&["Smooth 0.20 s height spring", "Instant snap (no fold)"]);

/// Max pinned-end collapse travel before non-sticky folds snap shut (#1795, #1809). Sticky-header
/// folds cut offscreen height above the stuck header via `keep_on_screen` and always spring shut.
pub const FOLD_TRAVEL_CAP: Knob = Knob::new("End sweep cap", 200.0, 2000.0, 1000.0).step(40.0)
    .about("Max pinned-end collapse travel before snapping shut");

pub const GROUP: Group = Group::new("Tool groups", "tool-groups", &[FOLD_SPEED, FOLD_FEATHER, FOLD_MOTION, FOLD_TRAVEL_CAP]).under("Timeline");

/// One disclosure the reader toggled.
#[derive(Clone, Debug, PartialEq)]
pub enum Disclosure {
    /// `status: "open"`, touched.
    Open,
    /// Thought fold gliding open on `fold(k)` until `until`, then settling to `Open`.
    Opening { until: f64 },
    /// Staged tall-group open at the pinned end on `session`: mounts frozen `items[skip..end]`
    /// while rising, then settles via [`Disclosure::SettlingTail`] to [`Disclosure::Open`].
    OpeningTail { session: Arc<str>, until: f64, skip: usize, end: usize },
    /// One-commit tracked settle after [`Disclosure::OpeningTail`]: prepends withheld `0..end`
    /// rows inside `rows` with `El::instant_changes()`, then transitions to [`Disclosure::Open`].
    SettlingTail { session: Arc<str>, until: f64, end: usize },
    /// `status: "closed"`, touched: shut where its default shows it open.
    Shut,
    /// Springing shut under the row's clip until `until` (preserving any staged `skip..end` on
    /// mid-rise reversal), then following `default_open`.
    Shutting { until: f64, default_open: bool, skip: usize, end: usize },
}

impl Disclosure {
    #[inline]
    pub(crate) fn open(&self) -> bool {
        matches!(self, Self::Open | Self::Opening { .. } | Self::OpeningTail { .. } | Self::SettlingTail { .. })
    }

    /// Whether this disclosure currently shows as open (including staged rise and settle).
    #[inline]
    pub fn is_open(self) -> bool { self.open() }

    pub(super) fn due(&self) -> Option<f64> {
        match self {
            Self::Opening { until } | Self::OpeningTail { until, .. } | Self::SettlingTail { until, .. } | Self::Shutting { until, .. } => Some(*until),
            Self::Open | Self::Shut => None,
        }
    }
}

/// `toggle.requested` and the fold's own timer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event<'a> {
    /// The reader opened it.
    Open,
    /// The reader opened a thought fold; stays `Opening` until `SettleOpen` or fallback `until` so it glides open on `fold(k)`.
    OpenFold { until: f64 },
    /// The opening thought fold settled on screen; promotes `Opening` to `Open` and clears its timer (no-op otherwise).
    SettleOpen,
    /// A tall group opens at the pinned end on `session`: rise frozen trailing rows
    /// (`items[skip..end]`) until `until`, then settle to full [`Disclosure::Open`].
    OpenTail { session: &'a str, until: f64, skip: usize, end: usize },
    /// The reader shut it; `default_open` is what it shows untouched.
    Shut { default_open: bool },
    /// A fold shuts: it springs shut until `until`.
    Fold { until: f64, default_open: bool },
    /// It follows its default again (a story resetting it).
    Forget,
    /// The app clock reached `now`: folds that finished shutting drop and staged opens settle.
    Tick { now: f64 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// A fold's body unmounts or finishes staged opening at this time on the app clock.
    WakeAt(f64),
    /// A staged tall-group open began rising: initialize its sticky-contact live tracks.
    StartTail { session: Arc<str>, group: String },
    /// A staged tall-group open finished rising: snap the full list in above the sticky header.
    SettleTail { session: Arc<str>, group: String, rise: u64 },
    /// Drops any saved `TailSight` and eases (`!drop_contact`) or clears (`drop_contact`) contact.
    ClearTail { session: Arc<str>, group: String, drop_contact: bool },
}

/// Order-independent per-entry stamp contribution matching `(key, discriminant(state))`.
#[inline]
pub(super) fn entry_hash(key: &str, state: &Disclosure) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    (key, std::mem::discriminant(state)).hash(&mut h);
    h.finish()
}

/// Every disclosure the reader toggled, by key; one not listed follows its default.
#[derive(Clone, Debug, Default)]
pub struct Disclosures(HashMap<String, Disclosure>, crate::fold::FoldMaskMap, scope::SessionScope, timers::Timers);

impl Disclosures {
    /// Narrow O(1) mutation stamp for `session` isolating unrelated resident tabs.
    #[inline]
    pub fn session_stamp(&self, session: &str) -> (u64, u64) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { self.2.stamp(session) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::session_stamp(&self.2, session) }
    }
    /// O(1) global mutation counter bumped on every disclosure transition across all sessions/forks.
    #[inline]
    pub fn mutation_rev(&self) -> u64 {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { self.2.mutation_rev() }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::mutation_rev(&self.2) }
    }
    #[inline]
    pub fn has_session_scope(&self, session: &str) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { self.2.has_session(session, &self.0, self.3.has_timed()) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::has_session(self, session) }
    }
    pub fn forget_session(&mut self, session: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] self.2.forget_session(session, &mut self.0, &self.1, &mut self.3);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::forget_session(self, session);
    }
    pub fn has_prunable_sessions(&self, keep: &dyn Fn(&str) -> bool) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { self.2.has_prunable(keep, &self.0, self.3.has_timed()) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::has_prunable(self, keep) }
    }
    pub fn retain_sessions(&mut self, keep: &dyn Fn(&str) -> bool) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { let _changed = self.2.retain_sessions_with(keep, &mut self.0, &self.1, &mut self.3); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::retain_sessions(self, keep);
    }
    pub fn has_prunable_maintenance(&self, keep: &dyn Fn(&str) -> bool) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { retain::has_prunable_maintenance(self, keep) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::has_prunable_maint(self, keep) }
    }
    pub fn prune_maintenance(&mut self, keep: &dyn Fn(&str) -> bool) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { retain::prune_maintenance(self, keep) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::prune_maint(self, keep) }
    }
    pub fn estimated_bytes(&self) -> usize {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { retain::estimated_bytes(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::estimated_bytes(self) }
    }
    /// One transition of disclosure `key`.
    pub fn step(&mut self, key: &str, event: Event<'_>) -> Effects<Effect> { self.step_for(None, key, event) }
    /// Like [`Self::step`], attributing the change to `owner` for per-session memo isolation.
    pub fn step_for(&mut self, owner: Option<&str>, key: &str, event: Event<'_>) -> Effects<Effect> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { scope::step_map(&mut self.0, &mut self.2, &mut self.3, owner, key, event) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::step_for(self, owner, key, event) }
    }

    pub fn get(&self, key: &str) -> Option<Disclosure> { if self.0.is_empty() { return None; } self.0.get(key).cloned() }

    /// Allocation-free lookup for a key formed by concatenating `prefix` and `suffix`.
    pub fn get_prefixed(&self, prefix: &str, suffix: &str) -> Option<Disclosure> { self.get_parts(prefix, suffix, "") }

    #[inline]
    pub(crate) fn is_settled_open(&self, key: &str, default_open: bool) -> bool { if self.0.is_empty() { return default_open; } self.0.get(key).map_or(default_open, |d| matches!(d, Disclosure::Open)) }
    pub(crate) fn open_and_shutting_prefixed(&self, prefix: &str, suffix: &str, default_open: bool) -> (bool, bool) {
        let st = self.get_prefixed(prefix, suffix);
        let open = st.as_ref().map_or(default_open, |d| *d == Disclosure::Open);
        (open, matches!(st, Some(Disclosure::Shutting { .. })))
    }

    /// Allocation-free lookup for a key formed by concatenating `a`, `b`, and `c`.
    pub fn get_parts(&self, a: &str, b: &str, c: &str) -> Option<Disclosure> {
        if self.0.is_empty() { return None; }
        let total = a.len() + b.len() + c.len();
        let mut buf = [0u8; 128];
        if total <= buf.len() {
            let ab = a.len() + b.len();
            buf[..a.len()].copy_from_slice(a.as_bytes());
            buf[a.len()..ab].copy_from_slice(b.as_bytes());
            buf[ab..total].copy_from_slice(c.as_bytes());
            if let Ok(key) = std::str::from_utf8(&buf[..total]) {
                return self.0.get(key).cloned();
            }
        }
        let mut owned = String::with_capacity(total);
        owned.push_str(a);
        owned.push_str(b);
        owned.push_str(c);
        self.0.get(&owned).cloned()
    }

    /// Whether the reader opened `key`.
    pub fn contains(&self, key: &str) -> bool { !self.0.is_empty() && self.0.get(key).is_some_and(Disclosure::open) }

    /// Frozen slice `(skip, end)` mounted while `key` is rising (or reversing shut from) its tail.
    pub fn opening_tail_range(&self, key: &str) -> Option<(usize, usize)> {
        if self.0.is_empty() { return None; }
        match self.0.get(key) {
            Some(Disclosure::OpeningTail { skip, end, .. }) => Some((*skip, *end)),
            Some(Disclosure::Shutting { skip, end, .. }) if *skip > 0 => Some((*skip, *end)),
            _ => None,
        }
    }
    /// Leading row count withheld while `key` is rising (or reversing shut from) its trailing page.
    pub fn opening_tail_skip(&self, key: &str) -> Option<usize> { self.opening_tail_range(key).map(|(skip, _)| skip) }
    /// Rise deadline for `key` while in [`Disclosure::OpeningTail`] with a withheld prefix.
    pub(crate) fn opening_tail_until(&self, key: &str) -> Option<f64> {
        if self.0.is_empty() { return None; }
        match self.0.get(key) { Some(Disclosure::OpeningTail { until, skip, .. }) if *skip > 0 => Some(*until), _ => None }
    }
    /// Frozen exclusive upper bound while `key` is settling its withheld prefix (`0..end`).
    #[inline]
    pub fn settling_tail_end(&self, key: &str) -> Option<usize> {
        if self.0.is_empty() { return None; }
        match self.0.get(key) { Some(Disclosure::SettlingTail { end, .. }) => Some(*end), _ => None }
    }
    /// True on the tracked settle commit immediately following [`Disclosure::OpeningTail`].
    #[inline]
    pub fn is_settling_tail(&self, key: &str) -> bool { self.settling_tail_end(key).is_some() }

    /// Whether any timed disclosure has reached its deadline at `now` (O(1) when none/cached).
    #[inline]
    pub fn has_due_timer(&self, now: f64) -> bool {
        self.3.has_timed() && !self.0.is_empty() && self.next_due().is_some_and(|due| due <= now + 1e-9
            || self.0.values().any(|d| matches!(d, Disclosure::OpeningTail { .. })))
    }

    /// True when no disclosures have been toggled in any state.
    #[inline]
    pub fn none_touched(&self) -> bool {
        self.0.is_empty()
    }

    /// True when any script-file accordion (`tool:…-file-…/file:…`) is open or springing shut.
    #[inline]
    pub fn any_script_file_active(&self) -> bool { self.2.index.active_script_files > 0 }

    /// Stamp of toggled keys starting with `prefix`.
    pub fn stamp(&self, prefix: &str) -> u64 { self.stamp_parts(prefix, "", "") }

    /// Order-independent stamp of touched disclosures whose key satisfies `pred`.
    pub(crate) fn stamp_matching(&self, mut pred: impl FnMut(&str) -> bool) -> u64 {
        if self.0.is_empty() { return 0; }
        self.0.iter().filter(|(k, _)| pred(k)).fold(0, |sum, (key, state)| sum.wrapping_add(entry_hash(key, state)))
    }

    /// Like [`Self::stamp`] for concatenated `a + b + c` without allocating a temporary `String`.
    pub fn stamp_parts(&self, a: &str, b: &str, c: &str) -> u64 {
        if self.0.is_empty() { return 0; }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { self.2.index.stamp_parts(a, b, c) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::stamp_parts(&self.2, a, b, c) }
    }

    /// Stamp of touched file-diff accordion disclosures (`*/file:*`, excluding diff gaps).
    #[inline]
    pub(crate) fn file_diff_stamp(&self) -> u64 { self.2.index.file_diff_stamp }

    /// True when any touched disclosure matching `pred` is currently springing shut.
    pub(crate) fn any_shutting_matching(&self, mut pred: impl FnMut(&str) -> bool) -> bool {
        self.3.has_timed() && self.2.index.shutting_count > 0 && self.0.iter().any(|(k, st)| matches!(st, Disclosure::Shutting { .. }) && pred(k))
    }

    /// True when any key starting with `a + b + c` is currently springing shut.
    pub fn any_shutting_parts(&self, a: &str, b: &str, c: &str) -> bool {
        if !self.3.has_timed() || self.2.index.shutting_count == 0 { return false; }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { self.2.index.any_shutting_parts(a, b, c) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::any_shutting_parts(&self.2, a, b, c) }
    }

    /// True when any currently open disclosure key starts with `a + b + c`.
    #[inline]
    pub(crate) fn has_open_prefix_parts(&self, a: &str, b: &str, c: &str) -> bool {
        if self.2.index.open_count == 0 { return false; }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { self.2.index.has_open_prefix_parts(a, b, c) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::has_open_prefix_parts(&self.2, a, b, c) }
    }

    /// True when any currently open disclosure key ending with `:sh:{shell_id}` satisfies `pred`.
    #[inline]
    pub(crate) fn any_open_shell_key(&self, shell_id: &str, pred: impl FnMut(&str) -> bool) -> bool {
        if self.2.index.open_count == 0 || shell_id.is_empty() { return false; }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { self.2.index.any_open_shell_key(shell_id, pred) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { let mut pred = pred; split_bridge::any_open_shell_key(&self.2, shell_id, &mut pred) }
    }

    /// Live progress (`0.0` open, `1.0` folded shut)
    /// for a user prompt's bottom fade mask. Bounded to `FOLD_MASK_CAP` settled entries (active
    /// open/opening/shutting masks are never evicted).
    pub fn fold_mask(&self, key: &str, shut: bool) -> rune::Live<f32> {
        self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_or_insert(&self.0, key, shut)
    }

    /// Drives an existing fold-mask track for `key` toward `shut` (`1.0` shut, `0.0` open),
    /// springing when `animate` holds and snapping immediately otherwise.
    pub(crate) fn set_fold_mask(&self, key: &str, shut: bool, animate: bool) {
        self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner).set(key, shut, animate);
    }

    /// Opens `key`; true when it wasn't open.
    pub fn insert(&mut self, key: String) -> bool { self.insert_for(None, key) }
    pub fn insert_for(&mut self, owner: Option<&str>, key: String) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            let was = self.contains(&key);
            self.step_for(owner, &key, Event::Open);
            self.set_fold_mask(&key, false, false);
            !was
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::insert_for(self, owner, &key) }
    }
    /// `key` follows its default again; true when it was open.
    pub fn remove(&mut self, key: &str) -> bool { self.remove_for(None, key) }
    pub fn remove_for(&mut self, owner: Option<&str>, key: &str) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            let was = self.contains(key);
            self.step_for(owner, key, Event::Forget);
            self.set_fold_mask(key, true, false);
            was
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::remove_for(self, owner, key) }
    }

    /// The keys the reader opened.
    pub fn iter(&self) -> impl Iterator<Item = &String> {
        self.0.iter().filter(|(_, d)| d.open()).map(|(k, _)| k)
    }

    /// How many the reader opened.
    #[inline]
    pub fn len(&self) -> usize { self.2.index.open_count }

    pub fn is_empty(&self) -> bool { self.len() == 0 }

    /// Every disclosure the reader opened (`true`) or shut (`false`), for keeping across a
    /// restart; one springing shut counts as shut.
    pub fn touched(&self) -> impl Iterator<Item = (&String, bool)> {
        self.0.iter().map(|(k, d)| (k, d.open()))
    }

    /// Takes back what [`Disclosures::touched`] kept; what the reader toggled since stays.
    pub fn restore(&mut self, touched: impl IntoIterator<Item = (String, bool)>) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            let mut any = false;
            for (k, open) in touched {
                if let std::collections::hash_map::Entry::Vacant(v) = self.0.entry(k) {
                    let key = v.key().clone();
                    let state = if open { Disclosure::Open } else { Disclosure::Shut };
                    self.2.index.set_state(&key, &state);
                    v.insert(state);
                    self.set_fold_mask(&key, !open, false);
                    any = true;
                }
            }
            if any { self.2.note_global(); }
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let mut iter = touched.into_iter();
            let Some(first) = iter.next() else { return; };
            let mut items = Vec::with_capacity(iter.size_hint().0.saturating_add(1));
            items.push(first);
            items.extend(iter);
            split_bridge::restore(self, items);
        }
    }
    /// Keeps the toggled disclosures whose key passes `keep`.
    pub fn retain(&mut self, keep: impl FnMut(&String) -> bool) { self.retain_for(None, keep); }
    pub fn retain_for(&mut self, owner: Option<&str>, mut keep: impl FnMut(&String) -> bool) {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if self.0.is_empty() {
            split_bridge::retain_pending(&mut keep);
            self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(keep);
            return;
        }
        let (mut removed, mut removed_timed) = (Vec::new(), false);
        self.0.retain(|k, d| if keep(k) { true } else { removed_timed |= d.due().is_some(); removed.push(k.clone()); false });
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            if removed_timed { self.3.recompute(&self.0); }
            if !removed.is_empty() { self.2.retain_removed(owner, &removed); }
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if removed_timed || !removed.is_empty() { split_bridge::retain_cleanup(self, owner, &removed, removed_timed); }
        self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(keep);
    }
    pub fn clear(&mut self) {
        self.0.clear();
        self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { self.2.clear(); self.3.clear(); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::clear(&mut self.2, &mut self.3);
    }

    /// When the next fold finishes shutting or staged opening (O(1) when zero timed or cached).
    #[inline]
    fn next_due(&self) -> Option<f64> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { self.3.earliest_due(&self.0) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if !self.3.has_timed() || self.0.is_empty() { return None; } split_bridge::earliest_due(&self.3, &self.0) }
    }
    #[inline]
    fn sync_wake(&self, now: Option<f64>, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] self.3.sync_wake(now, self.next_due(), tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::sync_wake(&self.3, now, self.next_due(), tx);
    }
}

impl Extend<String> for Disclosures {
    fn extend<I: IntoIterator<Item = String>>(&mut self, keys: I) {
        for k in keys {
            self.insert(k);
        }
    }
}

/// The tool group row's own spring (`El::fold_glide`).
pub fn fold(k: &Knobs) -> Spring {
    Spring::new(k.get(&FOLD_SPEED), 0.0)
}

/// What a disclosure shows open (a tool's output, a thought, an event list, a question's
/// answers): mounted and unmounted directly without a reveal transition, so toggling large
/// sections never animates or scrolls the timeline.
pub fn reveal(_k: &Knobs, content: El) -> El {
    content.transition(Transition::none())
}

/// How long a shut tool group keeps its steps mounted, for the row to fold shut over them:
/// twice the spring's duration, when under a twentieth of a point is left to go.
pub fn shut_secs(k: &Knobs) -> f64 {
    2.0 * crate::knobs::secs(k, &FOLD_SPEED)
}

/// How long a staged tall-group open rises its trailing page before prepending the earlier rows
/// offscreen above the sticky header: twice `ROW_GROWTH`'s duration, when under a twentieth of a
/// point is left to go.
pub fn open_tail_secs(k: &Knobs) -> f64 {
    2.0 * crate::knobs::secs(k, &crate::knobs::ROW_GROWTH)
}

/// Opens `key` if the reader hadn't, else lets it follow its default (shut); true when it is now open.
#[inline]
pub fn toggle_expanded<S: TimelineHost>(s: &mut S, key: &str) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::toggle_expanded(s, key) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::toggle_expanded(s, key) }
}

/// Whether disclosure `key` is open: as last opened or shut, else `default` (Timeline detail's
/// Collapse setting for shells, edits and thinking, as Desktop's `disclosure.value(id) ?? default`).
#[inline]
pub fn is_open<S: TimelineHost>(s: &S, key: &str, default: bool) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::is_open(s, key, default) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { let map = &s.expanded().0; if map.is_empty() { return default; } map.get(key).map_or(default, Disclosure::open) }
}

/// Opens or shuts `key` whatever its default.
#[inline]
pub fn set_open<S: TimelineHost>(s: &mut S, key: &str, open: bool) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] ops::set_open(s, key, open);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::set_open(s, key, open);
}

/// Promotes an opening thought fold (`Disclosure::Opening`) to [`Disclosure::Open`] once its
/// row growth settles, clearing its fallback timer; no-op for other states.
#[inline]
pub fn settle_open<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] ops::settle_open(s, tx, key);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] if s.expanded().has_timed() { split_bridge::settle_open(s, tx, key); }
}

/// Finishes a closing `Shutting` disclosure on the frame its fold row lands (no-op otherwise).
#[inline]
pub fn settle_shut<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::settle_shut(s, tx, key) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { s.expanded().has_timed() && split_bridge::settle_shut(s, tx, key) }
}

/// Spring disclosures only with Smooth Timeline and motion enabled.
#[inline]
pub fn springing<S: TimelineHost>(s: &S) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::springing(s) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { s.smooth_timeline() && !s.reduced_motion() && !s.software_decorative_reduced() && s.knobs().get(&FOLD_MOTION) < 0.5 }
}

/// Whether closing an open fold `row` at the timeline's pinned end would sweep rows above it by
/// more than `End sweep cap` in one spring. `hint` is the fallback body height when `row` has not
/// been measured yet. Bounded by how far the timeline is scrolled past its top (`scrolled_above`).
#[inline]
pub fn sweeps_end<S: TimelineHost>(s: &S, row: &str, hint: f32) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::sweeps_end(s, row, hint) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::sweeps_end(s, row, hint) }
}

/// Leading planned-row count to withhold while a tall group of `rows` items rises open at the
/// timeline's pinned end (`anchorTo: "end"`, `packages/app/src/session/timeline/virtualizer.tsx:401-403`).
///
/// Walks `row_h(i)` backwards from the last row (`rows - 1`) and stops once the trailing rows
/// cover `vh + STICK_BUFFER`, keeping only that viewportful mounted during the 0.20 s rise so tall
/// Code Mode blocks, consoles, and open diffs never sweep thousands of points through the screen.
/// Estimates lean low so the kept tail always reaches the top rather than landing short and
/// jumping when earlier rows prepend on `SettleTail`, and at least the final row always stays
/// mounted (`skip <= rows - 1`) however tall it draws.
#[inline]
pub(crate) fn tail_skip_by(vh: f32, rows: usize, mut row_h: impl FnMut(usize) -> f32) -> Option<usize> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::tail_skip_by(vh, rows, &mut row_h) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::tail_skip_by(vh, rows, &mut row_h) }
}

#[inline]
fn measured_row(key: &str, hold: &str) -> String {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::measured_row(key, hold) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::measured_row(key, hold) }
}

/// A press handler that opens or shuts `key` on the fold's spring (`Timeline disclosures`),
/// as [`toggle`] flips it, for a disclosure with a default (`default_open`: whether it shows
/// open untouched). It reads the open state as it stands in the press, never from a render, so a
/// second press before the next frame lands where the reader meant, and a default-open
/// disclosure the reader shuts stays shut once its fold lands.
#[inline]
pub fn set<S: TimelineHost>(key: String, default_open: bool, hold: String) -> impl Fn(&mut S, &mut Tx) + 'static { set_with(key, default_open, hold, 0.0) }

/// [`set`] with `hint`, fallback body height estimate when the open row has not been measured,
/// for the pinned-end collapse sweep cap.
#[inline]
pub fn set_with<S: TimelineHost>(key: String, default_open: bool, hold: String, hint: f32) -> impl Fn(&mut S, &mut Tx) + 'static {
    let measured = measured_row(&key, &hold);
    set_in_row(key, default_open, measured, hold, hint)
}

/// Like [`set_with`], naming the timeline row (`row`) that owns the folding height when the
/// disclosure key does not map 1:1 through [`row_key`] (for example, live thinking inside a
/// `tail-{turn}` row, a thought-only `c-*` group, or a nested `r-*` step inside an open group).
#[inline]
pub fn set_in_row<S: TimelineHost>(key: String, default_open: bool, row: String, hold: String, hint: f32) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] ops::set_in_row(s, tx, &key, default_open, &row, &hold, hint);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::set_in_row(s, tx, &key, split_bridge::RowToggle { default_open, row: &row, hold: &hold, hint });
    }
}

/// A press handler that shuts `key` only: a nested rail's press (`nested_collapsible`), which
/// on a disclosure already shut does nothing rather than opening it (#460).
#[inline]
pub fn collapse<S: TimelineHost>(key: String, default_open: bool, hold: String) -> impl Fn(&mut S, &mut Tx) + 'static {
    let measured = measured_row(&key, &hold);
    collapse_in_row(key, default_open, measured, hold, 0.0)
}

/// Like [`collapse`], naming the timeline row (`row`) that owns the folding height and providing
/// a fallback body-height `hint` when `row` is not recorded in `recall::Marks` (such as nested
/// `r-*` thoughts inside an open `c-*` group or an unmeasured row).
#[inline]
pub fn collapse_in_row<S: TimelineHost>(key: String, default_open: bool, row: String, hold: String, hint: f32) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] ops::collapse_in_row(s, tx, &key, default_open, &row, &hold, hint);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::collapse_in_row(s, tx, &key, split_bridge::RowToggle { default_open, row: &row, hold: &hold, hint });
    }
}

/// Formats the canonical thought disclosure key (`r-{msg}-{index}`, including when `msg` is
/// empty) into a stack buffer (falling back to the heap past 256 bytes) and passes it to `f`.
#[inline]
pub(crate) fn with_thought_key<R>(msg: &str, index: usize, f: impl FnOnce(&str) -> R) -> R {
    let mut idx_buf = [0u8; 32];
    let idx = opencode_ui::virtual_key::format_index_key(b"-", index, &mut idx_buf);
    opencode_ui::virtual_key::with_stack_key_parts(&["r-", msg, idx.as_ref()], f)
}

/// The timeline row a disclosure's body draws in, where the row key is not its own: a thought
/// run's `r-{msg}-{index}` draws in row `th-{msg}-{index}`, a question's `question-{id}` in
/// `q-{id}`, a call's `tool:{id}` in `p-{id}`, a notice's `ev-{id}` in `n-{id}`. `None` where
/// the body draws inside another row (a tool in a group), whose height is measured only by its
/// own hint.
#[inline]
pub fn row_key(key: &str) -> Option<String> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::row_key(key) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::row_key(key) }
}

/// A disclosure's body in a wrapper that is always there: open, it lays the body out as it is,
/// and `closing` it takes no height while the body stays painted under the row's clip.
pub fn body_slot(body: El, closing: bool) -> El {
    let wrap = col().key("body-wrap").w_full();
    let wrap = if closing { wrap.h(0.0) } else { wrap };
    wrap.child(body)
}

/// Steps the open session's follow state with a disclosure opening or shutting, `row` the
/// opened row and `header` the pressed one: at the end, nothing; scrolled up, `follow::step`.
#[inline]
pub fn anchor<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] ops::anchor(s, tx, opening, row, header);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::anchor(s, tx, split_bridge::AnchorArgs { opening, row, header }, false);
}

/// [`anchor`] for a disclosure that must hold its row's top even at the timeline's end: a long
/// prompt or a clamped quote opening keeps its first line where the reader pressed it (`fold.rs`,
/// `user_quotes`), so only its body grows below and its start stays put. Closing, the end holds
/// as it always does.
#[inline]
pub fn anchor_grow<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] ops::anchor_grow(s, tx, opening, row, header);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::anchor(s, tx, split_bridge::AnchorArgs { opening, row, header }, true);
}

/// Whether fold `key` (a tool group, a Compacted summary) is springing shut, what it showed
/// still laid out under the clip.
#[inline]
pub fn is_shutting<S: TimelineHost>(s: &S, key: &str) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::is_shutting(s, key) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { let d = s.expanded(); d.has_timed() && !d.0.is_empty() && matches!(d.0.get(key), Some(Disclosure::Shutting { .. })) }
}

/// A press handler that flips `key` on the fold's spring (`Timeline disclosures`). `hold`, the
/// pressed trigger, holds as [`anchor`] says.
#[inline]
pub fn toggle<S: TimelineHost>(key: String, hold: String) -> impl Fn(&mut S, &mut Tx) + 'static { move |s: &mut S, tx: &mut Tx| { let _open = press_fold(s, tx, &key, &hold, &hold, 0.0); } }

/// Flips fold `key`, a timeline row that folds on its own spring (`RowSpec::wrap`); true when it
/// is now open. Shutting keeps what showed mounted until `poll` drops it (#460).
#[inline]
pub fn flip_fold<S: TimelineHost>(s: &mut S, key: &str) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::flip_fold(s, key) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::flip_fold(s, key) }
}

/// Flips `key` on the fold's spring unless reduced motion / Instant is set, or closing a
/// non-sticky fold at the pinned end exceeds `End sweep cap`. Sticky-header folds hold `header`
/// so Rune cuts offscreen height above the stuck header and glides only what shows shut.
#[inline]
pub fn press_fold<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str, row: &str, header: &str, hint: f32) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::press_fold(s, tx, key, row, header, hint) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::press_fold(s, tx, split_bridge::FoldPress { key, row, header, hint }) }
}

/// Opens or shuts tool group `key` (`turns::group`) on the fold spring (p277).
#[inline]
pub fn toggle_group<S: TimelineHost>(key: String) -> impl Fn(&mut S, &mut Tx) + 'static { toggle_group_with(key, 0.0) }

/// [`toggle_group`] with `hint`, fallback body height estimate for the pinned-end sweep cap.
#[inline]
pub fn toggle_group_with<S: TimelineHost>(key: String, hint: f32) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] ops::press_group_fold(s, tx, &key, hint);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::press_group_fold(s, tx, &key, hint);
    }
}

/// Opens or shuts a virtualized tool group on the fold spring, evaluating `tail_range(s, vh)`
/// lazily inside the press only when opening a closed, non-shutting group at the pinned end.
#[inline]
pub(crate) fn press_group_lazy<S: TimelineHost>(
    s: &mut S, tx: &mut Tx, session: Option<&str>, key: &str, hint: f32, tail_range: impl FnOnce(&S, f32) -> Option<(usize, usize)>,
) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        let range = match ops::plan_group_open(s, key) {
            ops::GroupTailPlan::Fold => None,
            ops::GroupTailPlan::Ready(range) => Some(range),
            ops::GroupTailPlan::Measure(vh) => tail_range(s, vh),
        };
        ops::finish_group_press(s, tx, session, key, hint, range);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let Some(plan) = split_bridge::plan_group_open(s, session, key, hint) else { return; };
        let range = match plan {
            ops::GroupTailPlan::Fold => None,
            ops::GroupTailPlan::Ready(range) => Some(range),
            ops::GroupTailPlan::Measure(vh) => tail_range(s, vh),
        };
        split_bridge::finish_group_press(s, tx, session, key, hint, range);
    }
}

/// [`toggle_group_with`] for a virtualized tool group of `rows` planned items.
#[inline]
pub fn toggle_group_rows<S: TimelineHost>(key: String, hint: f32, rows: usize) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] ops::toggle_group_rows(s, tx, &key, hint, rows);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::toggle_group_rows(s, tx, &key, hint, rows);
    }
}

/// Collapses tool group `key` if it is currently open (`nested-rail.ts`, #460).
#[inline]
pub fn collapse_group<S: TimelineHost>(key: String) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] ops::collapse_group(s, tx, &key);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] split_bridge::collapse_group(s, tx, &key);
    }
}

/// Drops the bodies of folds that have finished shutting, settles staged tall-group opens once
/// their trailing page finishes rising, and reconciles the keyed timer wake in O(1).
#[inline]
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { ops::poll(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::poll(s, now, tx) }
}
