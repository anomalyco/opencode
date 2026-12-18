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

mod retain;
mod scope;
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
    /// The reader opened a thought fold; stays `Opening` until `until` so it glides open on `fold(k)`.
    OpenFold { until: f64 },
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

fn key_matches_parts(k: &str, a: &str, b: &str, c: &str) -> bool {
    k.strip_prefix(a).and_then(|r| r.strip_prefix(b)).is_some_and(|r| r.starts_with(c))
}

/// Every disclosure the reader toggled, by key; one not listed follows its default.
#[derive(Clone, Debug, Default)]
pub struct Disclosures(HashMap<String, Disclosure>, crate::fold::FoldMaskMap, scope::SessionScope, timers::Timers);

impl Disclosures {
    /// Narrow O(1) mutation stamp for `session` isolating unrelated resident tabs.
    #[inline]
    pub fn session_stamp(&self, session: &str) -> (u64, u64) { self.2.stamp(session) }
    /// O(1) global mutation counter bumped on every disclosure transition across all sessions/forks.
    #[inline] pub fn mutation_rev(&self) -> u64 { self.2.mutation_rev() }
    #[inline]
    pub fn has_session_scope(&self, session: &str) -> bool { self.2.has_session(session, &self.0, self.3.has_timed()) }
    pub fn forget_session(&mut self, session: &str) { self.2.forget_session(session, &mut self.0, &self.1, &mut self.3); }
    pub fn has_prunable_sessions(&self, keep: &dyn Fn(&str) -> bool) -> bool { self.2.has_prunable(keep, &self.0, self.3.has_timed()) }
    pub fn retain_sessions(&mut self, keep: &dyn Fn(&str) -> bool) { let _ = self.2.retain_sessions_with(keep, &mut self.0, &self.1, &mut self.3); }
    pub fn has_prunable_maintenance(&self, keep: &dyn Fn(&str) -> bool) -> bool { retain::has_prunable_maintenance(self, keep) }
    pub fn prune_maintenance(&mut self, keep: &dyn Fn(&str) -> bool) -> bool { retain::prune_maintenance(self, keep) }
    pub fn estimated_bytes(&self) -> usize { retain::estimated_bytes(self) }
    /// One transition of disclosure `key`.
    pub fn step(&mut self, key: &str, event: Event<'_>) -> Effects<Effect> { self.step_for(None, key, event) }
    /// Like [`Self::step`], attributing the change to `owner` for per-session memo isolation.
    pub fn step_for(&mut self, owner: Option<&str>, key: &str, event: Event<'_>) -> Effects<Effect> {
        scope::step_map(&mut self.0, &mut self.2, &mut self.3, owner, key, event)
    }

    pub fn get(&self, key: &str) -> Option<Disclosure> { self.0.get(key).cloned() }

    /// Allocation-free lookup for a key formed by concatenating `prefix` and `suffix`.
    pub fn get_prefixed(&self, prefix: &str, suffix: &str) -> Option<Disclosure> { self.get_parts(prefix, suffix, "") }

    #[inline]
    pub(crate) fn is_settled_open(&self, key: &str, default_open: bool) -> bool { self.0.get(key).map_or(default_open, |d| matches!(d, Disclosure::Open)) }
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
    pub fn contains(&self, key: &str) -> bool { self.0.get(key).is_some_and(Disclosure::open) }

    /// Frozen slice `(skip, end)` mounted while `key` is rising (or reversing shut from) its tail.
    pub fn opening_tail_range(&self, key: &str) -> Option<(usize, usize)> {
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
        match self.0.get(key) { Some(Disclosure::OpeningTail { until, skip, .. }) if *skip > 0 => Some(*until), _ => None }
    }
    /// Frozen exclusive upper bound while `key` is settling its withheld prefix (`0..end`).
    #[inline]
    pub fn settling_tail_end(&self, key: &str) -> Option<usize> {
        match self.0.get(key) { Some(Disclosure::SettlingTail { end, .. }) => Some(*end), _ => None }
    }
    /// True on the tracked settle commit immediately following [`Disclosure::OpeningTail`].
    #[inline]
    pub fn is_settling_tail(&self, key: &str) -> bool { self.settling_tail_end(key).is_some() }

    /// Whether any timed disclosure has reached its deadline at `now` (O(1) when none/cached).
    #[inline]
    pub fn has_due_timer(&self, now: f64) -> bool {
        self.next_due().is_some_and(|due| due <= now + 1e-9
            || self.0.values().any(|d| matches!(d, Disclosure::OpeningTail { .. })))
    }

    /// True when no disclosures have been toggled in any state.
    #[inline]
    pub fn none_touched(&self) -> bool {
        self.0.is_empty()
    }

    /// True when any script-file accordion (`tool:…-file-…/file:…`) is open or springing shut.
    pub fn any_script_file_active(&self) -> bool {
        !self.0.is_empty()
            && self.0.iter().any(|(k, d)| {
                (d.open() || matches!(d, Disclosure::Shutting { .. }))
                    && !k.starts_with(DIFF_GAP_PREFIX)
                    && k.contains("-file-")
                    && k.contains("/file:")
            })
    }

    /// Stamp of toggled keys starting with `prefix`.
    pub fn stamp(&self, prefix: &str) -> u64 { self.stamp_parts(prefix, "", "") }

    /// Order-independent stamp of touched disclosures whose key satisfies `pred`.
    pub(crate) fn stamp_matching(&self, mut pred: impl FnMut(&str) -> bool) -> u64 {
        if self.0.is_empty() { return 0; }
        use std::hash::{DefaultHasher, Hash, Hasher};
        self.0.iter().filter(|(k, _)| pred(k)).fold(0, |sum, (key, state)| {
            let mut h = DefaultHasher::new();
            (key, std::mem::discriminant(state)).hash(&mut h);
            sum.wrapping_add(h.finish())
        })
    }

    /// Like [`Self::stamp`] for concatenated `a + b + c` without allocating a temporary `String`.
    pub fn stamp_parts(&self, a: &str, b: &str, c: &str) -> u64 { self.stamp_matching(|k| key_matches_parts(k, a, b, c)) }

    /// Stamp of touched file-diff accordion disclosures (`*/file:*`, excluding diff gaps).
    pub(crate) fn file_diff_stamp(&self) -> u64 { self.stamp_matching(|k| !k.starts_with(DIFF_GAP_PREFIX) && k.contains("/file:")) }

    /// True when any touched disclosure matching `pred` is currently springing shut.
    pub(crate) fn any_shutting_matching(&self, mut pred: impl FnMut(&str) -> bool) -> bool {
        self.3.has_timed() && self.0.iter().any(|(k, st)| matches!(st, Disclosure::Shutting { .. }) && pred(k))
    }

    /// True when any key starting with `a + b + c` is currently springing shut.
    pub fn any_shutting_parts(&self, a: &str, b: &str, c: &str) -> bool {
        self.any_shutting_matching(|k| key_matches_parts(k, a, b, c))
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
        let was = self.contains(&key);
        self.step_for(owner, &key, Event::Open);
        self.set_fold_mask(&key, false, false);
        !was
    }
    /// `key` follows its default again; true when it was open.
    pub fn remove(&mut self, key: &str) -> bool { self.remove_for(None, key) }
    pub fn remove_for(&mut self, owner: Option<&str>, key: &str) -> bool {
        let was = self.contains(key);
        self.step_for(owner, key, Event::Forget);
        self.set_fold_mask(key, true, false);
        was
    }

    /// The keys the reader opened.
    pub fn iter(&self) -> impl Iterator<Item = &String> {
        self.0.iter().filter(|(_, d)| d.open()).map(|(k, _)| k)
    }

    /// How many the reader opened.
    pub fn len(&self) -> usize { self.iter().count() }

    pub fn is_empty(&self) -> bool { self.len() == 0 }

    /// Every disclosure the reader opened (`true`) or shut (`false`), for keeping across a
    /// restart; one springing shut counts as shut.
    pub fn touched(&self) -> impl Iterator<Item = (&String, bool)> {
        self.0.iter().map(|(k, d)| (k, d.open()))
    }

    /// Takes back what [`Disclosures::touched`] kept; what the reader toggled since stays.
    pub fn restore(&mut self, touched: impl IntoIterator<Item = (String, bool)>) {
        let mut any = false;
        for (k, open) in touched {
            if let std::collections::hash_map::Entry::Vacant(v) = self.0.entry(k) {
                let key = v.key().clone();
                v.insert(if open { Disclosure::Open } else { Disclosure::Shut });
                self.set_fold_mask(&key, !open, false);
                any = true;
            }
        }
        if any { self.2.note_global(); }
    }
    /// Keeps the toggled disclosures whose key passes `keep`.
    pub fn retain(&mut self, keep: impl FnMut(&String) -> bool) { self.retain_for(None, keep); }
    pub fn retain_for(&mut self, owner: Option<&str>, mut keep: impl FnMut(&String) -> bool) {
        let (mut removed, mut removed_timed) = (Vec::new(), false);
        self.0.retain(|k, d| if keep(k) { true } else { removed_timed |= d.due().is_some(); removed.push(k.clone()); false });
        if removed_timed { self.3.recompute(&self.0); }
        if !removed.is_empty() { self.2.retain_removed(owner, &removed); }
        self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(keep);
    }
    pub fn clear(&mut self) {
        self.0.clear();
        self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        self.2.clear();
        self.3.clear();
    }

    /// When the next fold finishes shutting or staged opening (O(1) when zero timed or cached).
    #[inline]
    fn next_due(&self) -> Option<f64> { self.3.earliest_due(&self.0) }
    #[inline]
    fn sync_wake(&self, now: Option<f64>, tx: &mut Tx) { self.3.sync_wake(now, self.next_due(), tx); }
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

#[inline(never)]
fn apply_tail_effect(ends: &crate::jump::Ends, active_sid: Option<&str>, tx: Option<&mut Tx>, effect: Effect) {
    match effect {
        Effect::WakeAt(_) => {}
        Effect::StartTail { session, group } => ends.recall.marks(&session).start_group_contact(&group),
        Effect::ClearTail { session, group, drop_contact } => {
            let Some(marks) = ends.recall.get(&session) else { return };
            marks.clear_tail_anchor(&group);
            if drop_contact { marks.clear_group_contact(&group); } else { marks.release_group_trigger(&group); }
        }
        Effect::SettleTail { session, group, rise } => {
            let Some(marks) = ends.recall.get(&session) else { return };
            let anchor = marks.take_tail_anchor(&session, &group, rise);
            let detached = active_sid == Some(&*session) && !ends.at_end(&session);
            if detached && marks.group_spans_sticky_top(&group) && let (Some(tx), Some(anchor)) = (tx, anchor) {
                // The first retained wrapper gains its predecessor's gap; anchor its inner content.
                marks.hold_group_trigger(&group);
                tx.keep_on_screen(format!("{}/content", crate::turns::group_step_path(&group, &anchor)));
            } else {
                marks.release_group_trigger(&group);
            }
        }
    }
}

fn apply_effects<S: TimelineHost>(s: &mut S, mut tx: Option<&mut Tx>, now: Option<f64>, effects: Effects<Effect>) {
    for effect in effects {
        match effect {
            Effect::WakeAt(_) => if let Some(tx) = tx.as_deref_mut() { s.expanded().sync_wake(now, tx); },
            other => apply_tail_effect(s.ends(), s.active_session_id(), tx.as_deref_mut(), other),
        }
    }
}

/// Opens `key` if the reader hadn't, else lets it follow its default (shut); true when it is now open.
pub fn toggle_expanded<S: TimelineHost>(s: &mut S, key: &str) -> bool {
    let opening = !s.expanded().contains(key);
    let sid = s.active_session_id().map(str::to_owned);
    let fx = s.expanded_mut().step_for(sid.as_deref(), key, if opening { Event::Open } else { Event::Forget });
    apply_effects(s, None, None, fx);
    s.expanded().set_fold_mask(key, !opening, false);
    opening
}

/// Whether disclosure `key` is open: as last opened or shut, else `default` (Timeline detail's
/// Collapse setting for shells, edits and thinking, as Desktop's `disclosure.value(id) ?? default`).
pub fn is_open<S: TimelineHost>(s: &S, key: &str, default: bool) -> bool {
    s.expanded().0.get(key).map_or(default, Disclosure::open)
}

/// Opens or shuts `key` whatever its default.
pub fn set_open<S: TimelineHost>(s: &mut S, key: &str, open: bool) { shut_or_open(s, key, open, true); }

/// Opens `key`, or shuts it for good when `default_open` says it would show open untouched.
fn shut_or_open<S: TimelineHost>(s: &mut S, key: &str, open: bool, default_open: bool) {
    let sid = s.active_session_id().map(str::to_owned);
    let fx = s.expanded_mut().step_for(sid.as_deref(), key, if open { Event::Open } else { Event::Shut { default_open } });
    apply_effects(s, None, None, fx);
    s.expanded().set_fold_mask(key, !open, false);
}

/// Spring disclosures only with Smooth Timeline and motion enabled.
pub fn springing<S: TimelineHost>(s: &S) -> bool {
    s.smooth_timeline() && !s.reduced_motion() && !s.software_decorative_reduced() && s.knobs().get(&FOLD_MOTION) < 0.5
}

#[inline(never)]
fn travel_in(ends: &crate::jump::Ends, active_id: Option<&str>, row: &str, hint: f32) -> f32 {
    let Some(marks) = active_id.and_then(|id| ends.recall.get(id)) else { return hint };
    let head = if row.starts_with("cmp-") { marks.header_height(&format!("{row}/bar")).unwrap_or(crate::compaction::WORDS) } else { 28.0 };
    // Less the header the row keeps while shut (`bar`'s drawn `over + WORDS + under`, else 28 pt).
    marks.height(row).map_or(hint, |h| (h - head).max(0.0))
}

/// Whether `header` targets a sticky header child inside `row` (`c-*/trigger`, `cm-*/bar`,
/// `r-*/head`, `tail-*/lane`) that Rune's `fold_hidden_above` + `give_way` can hold on close.
#[inline]
fn sticky_header(row: &str, header: &str) -> bool { header != row && header.contains('/') }

#[inline(never)]
fn sticky_header_stuck_in(ends: &crate::jump::Ends, active_id: Option<&str>, row: &str, header: &str) -> bool {
    sticky_header(row, header) && active_id.and_then(|id| ends.recall.get(id)).is_some_and(|m| m.is_header_stuck(header))
}

#[inline(never)]
fn sweeps_end_metrics(ends: &crate::jump::Ends, id: &str, row: &str, hint: f32) -> (f32, Option<f32>) {
    (travel_in(ends, Some(id), row, hint), ends.recall.get(id).and_then(|m| m.scrolled_above()))
}

/// Whether closing an open fold `row` at the timeline's pinned end would sweep rows above it by
/// more than `End sweep cap` in one spring. `hint` is the fallback body height when `row` has not
/// been measured yet. Bounded by how far the timeline is scrolled past its top (`scrolled_above`).
pub fn sweeps_end<S: TimelineHost>(s: &S, row: &str, hint: f32) -> bool {
    let Some(id) = s.active_session_id().filter(|id| s.ends().at_end(id)) else { return false };
    let cap = s.knobs().get(&FOLD_TRAVEL_CAP);
    let (dist, above) = sweeps_end_metrics(s.ends(), id, row, hint);
    if dist <= cap { return false; }
    if s.more_above(id) { return true; }
    // Closing at the pinned end only pulls rows above down as far as the timeline is scrolled past its top.
    above.map_or(dist, |a| dist.min(a)) > cap
}

/// The height a planned row is taken at when a caller knows only the row count: a 28 pt trigger
/// plus its 4 pt gap (`turns::ROW_MIN_H`).
const TAIL_ROW_H: f32 = 32.0;

/// Drawn viewport height of the active session when it is pinned to the timeline's end.
fn pinned_end_viewport<S: TimelineHost>(s: &S) -> Option<f32> {
    let id = s.active_session_id().filter(|id| s.ends().at_end(id))?;
    s.ends().recall.get(id)?.viewport_height().filter(|&vh| vh > 0.0)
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
pub(crate) fn tail_skip_by(vh: f32, rows: usize, mut row_h: impl FnMut(usize) -> f32) -> Option<usize> {
    /// Room kept below the viewport so the last row lands with its header pinned at the top.
    const STICK_BUFFER: f32 = 64.0;
    if !vh.is_finite() || vh <= 0.0 || rows <= 1 {
        return None;
    }
    let mut kept_h = 0.0;
    let mut kept = 0usize;
    for i in (0..rows).rev() {
        let h = row_h(i);
        kept_h += if h.is_finite() && h > 0.0 { h } else { TAIL_ROW_H };
        kept += 1;
        if kept_h >= vh + STICK_BUFFER {
            break;
        }
    }
    // Always keep at least the last row mounted, however tall it draws.
    let skip = rows.saturating_sub(kept.max(1));
    (skip > 0).then_some(skip)
}

/// A press handler that opens or shuts `key` on the fold's spring (`Timeline disclosures`),
/// as [`toggle`] flips it, for a disclosure with a default (`default_open`: whether it shows
/// open untouched). It reads the open state as it stands in the press, never from a render, so a
/// second press before the next frame lands where the reader meant, and a default-open
/// disclosure the reader shuts stays shut once its fold lands.
pub fn set<S: TimelineHost>(key: String, default_open: bool, hold: String) -> impl Fn(&mut S, &mut Tx) + 'static {
    set_with(key, default_open, hold, 0.0)
}

/// [`set`] with `hint`, fallback body height estimate when the open row has not been measured,
/// for the pinned-end collapse sweep cap.
pub fn set_with<S: TimelineHost>(key: String, default_open: bool, hold: String, hint: f32) -> impl Fn(&mut S, &mut Tx) + 'static {
    // The row its body draws in, for the pinned end's sweep cap (recall keeps its height).
    let measured = row_key(&key).unwrap_or_else(|| hold.clone());
    set_in_row(key, default_open, measured, hold, hint)
}

/// Like [`set_with`], naming the timeline row (`row`) that owns the folding height when the
/// disclosure key does not map 1:1 through [`row_key`] (for example, live thinking inside a
/// `tail-{turn}` row, a thought-only `c-*` group, or a nested `r-*` step inside an open group).
#[allow(clippy::too_many_arguments)]
fn apply_press_in_row<S: TimelineHost>(
    s: &mut S,
    tx: &mut Tx,
    key: &str,
    opening: bool,
    default_open: bool,
    row: &str,
    hold: &str,
    hint: f32,
) {
    let held = sticky_header_stuck_in(s.ends(), s.active_session_id(), row, hold);
    if springing(s) && (opening || held || !sweeps_end(s, row, hint)) {
        fold_to(s, key, opening, default_open);
        anchor_fold(s, tx, opening, row, hold, held);
    } else {
        tx.instant();
        shut_or_open(s, key, opening, default_open);
        anchor(s, tx, opening, hold, hold);
    }
}

pub fn set_in_row<S: TimelineHost>(key: String, default_open: bool, row: String, hold: String, hint: f32) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        let opening = !is_open(s, &key, default_open);
        apply_press_in_row(s, tx, &key, opening, default_open, &row, &hold, hint);
    }
}

/// A press handler that shuts `key` only: a nested rail's press (`nested_collapsible`), which
/// on a disclosure already shut does nothing rather than opening it (#460).
pub fn collapse<S: TimelineHost>(key: String, default_open: bool, hold: String) -> impl Fn(&mut S, &mut Tx) + 'static {
    let measured = row_key(&key).unwrap_or_else(|| hold.clone());
    collapse_in_row(key, default_open, measured, hold, 0.0)
}

/// Like [`collapse`], naming the timeline row (`row`) that owns the folding height and providing
/// a fallback body-height `hint` when `row` is not recorded in `recall::Marks` (such as nested
/// `r-*` thoughts inside an open `c-*` group or an unmeasured row).
pub fn collapse_in_row<S: TimelineHost>(key: String, default_open: bool, row: String, hold: String, hint: f32) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        if !is_open(s, &key, default_open) || is_shutting(s, &key) {
            return;
        }
        apply_press_in_row(s, tx, &key, false, default_open, &row, &hold, hint);
    }
}

/// The timeline row a disclosure's body draws in, where the row key is not its own: a thought
/// run's `r-{msg}-{index}` draws in row `th-{msg}-{index}`, a question's `question-{id}` in
/// `q-{id}`, a call's `tool:{id}` in `p-{id}`, a notice's `ev-{id}` in `n-{id}`. `None` where
/// the body draws inside another row (a tool in a group), whose height is measured only by its
/// own hint.
pub fn row_key(key: &str) -> Option<String> {
    let fit = |head: &str, next: &str| key.strip_prefix(head).map(|rest| format!("{next}{rest}"));
    fit("r-", "th-")
        .or_else(|| fit("question-", "q-"))
        .or_else(|| fit("tool:", "p-"))
        .or_else(|| fit("ev-", "n-"))
}

/// A disclosure's body in a wrapper that is always there: open, it lays the body out as it is,
/// and `closing` it takes no height while the body stays painted under the row's clip.
pub fn body_slot(body: El, closing: bool) -> El {
    let wrap = col().key("body-wrap").w_full();
    let wrap = if closing { wrap.h(0.0) } else { wrap };
    wrap.child(body)
}

/// A press handler that opens or shuts `key` without layout or growth motion, keeping `hold` in
/// place when scrolled up: a file diff, whose content mounts and unmounts directly under its
/// header rather than re-running its parent group's fold glide (#1362).
pub fn set_instant<S: TimelineHost>(key: String, default_open: bool, hold: String) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        let opening = !is_open(s, &key, default_open);
        tx.instant();
        shut_or_open(s, &key, opening, default_open);
        anchor(s, tx, opening, &hold, &hold);
    }
}

/// Steps the open session's follow state with a disclosure opening or shutting, `row` the
/// opened row and `header` the pressed one: at the end, nothing while opening and `header` when
/// `hold_at_end` asks Rune's `fold_hidden_above` + `give_way` to cut offscreen height above a
/// stuck header; scrolled up, `follow::step`.
#[inline(never)]
fn step_follow_disclosure(ends: &mut crate::jump::Ends, tx: &mut Tx, id: Option<&str>, opening: bool, row: &str, header: &str) {
    if let Some(crate::follow::Effect::Keep(key)) = ends.step(id, crate::follow::Event::Disclosure { opening, row, header }) {
        tx.keep_on_screen(key);
    }
}

fn anchor_fold<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str, hold_at_end: bool) {
    // Disclosure is a no-op in Following (follow::step). Avoid mutating Tracked<Ends> at the end.
    if s.active_session_id().is_some_and(|id| s.ends().at_end(id)) {
        if !opening && hold_at_end { tx.keep_on_screen(header.to_owned()); }
        return;
    }
    let id = s.active_session_id().map(str::to_owned);
    step_follow_disclosure(s.ends_mut(), tx, id.as_deref(), opening, row, header);
}

pub fn anchor<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    anchor_fold(s, tx, opening, row, header, false);
}

/// [`anchor`] for a disclosure that must hold its row's top even at the timeline's end: a long
/// prompt or a clamped quote opening keeps its first line where the reader pressed it (`fold.rs`,
/// `user_quotes`), so only its body grows below and its start stays put. Closing, the end holds
/// as it always does.
pub fn anchor_grow<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    let id = s.active_session_id().map(str::to_owned);
    if id.as_deref().is_some_and(|id| s.ends().at_end(id)) {
        if opening { tx.keep_on_screen(row.to_owned()); }
        return;
    }
    step_follow_disclosure(s.ends_mut(), tx, id.as_deref(), opening, row, header);
}

/// Whether fold `key` (a tool group, a Compacted summary) is springing shut, what it showed
/// still laid out under the clip.
pub fn is_shutting<S: TimelineHost>(s: &S, key: &str) -> bool {
    matches!(s.expanded().get(key), Some(Disclosure::Shutting { .. }))
}

/// A press handler that flips `key` on the fold's spring (`Timeline disclosures`). `hold`, the
/// pressed trigger, holds as [`anchor`] says.
pub fn toggle<S: TimelineHost>(key: String, hold: String) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        press_fold(s, tx, &key, &hold, &hold, 0.0);
    }
}

/// Sets fold `key` open (`opening`) or springing shut, the reader's state landing when it has
/// shut: a disclosure shutting a fifth of a second later follows `default_open` if its own
/// press opened it. Returns whether `key` is now open.
fn fold_to<S: TimelineHost>(s: &mut S, key: &str, opening: bool, default_open: bool) -> bool {
    let event = if opening && key.starts_with("r-") { Event::OpenFold { until: s.clock() + crate::knobs::secs(s.knobs(), &FOLD_SPEED) } } else if opening { Event::Open } else { Event::Fold { until: s.clock() + shut_secs(s.knobs()), default_open } };
    // The fold's own wake comes from `poll`, which runs after every event.
    let sid = s.active_session_id().map(str::to_owned);
    let fx = s.expanded_mut().step_for(sid.as_deref(), key, event);
    apply_effects(s, None, None, fx);
    s.expanded().set_fold_mask(key, !opening, true);
    opening
}

/// Flips fold `key`, a timeline row that folds on its own spring (`RowSpec::wrap`); true when it
/// is now open. Shutting keeps what showed mounted until `poll` drops it (#460).
pub fn flip_fold<S: TimelineHost>(s: &mut S, key: &str) -> bool {
    let opening = !s.expanded().contains(key);
    fold_to(s, key, opening, false)
}

/// Flips `key` on the fold's spring unless reduced motion / Instant is set, or closing a
/// non-sticky fold at the pinned end exceeds `End sweep cap`. Sticky-header folds hold `header`
/// so Rune cuts offscreen height above the stuck header and glides only what shows shut.
pub fn press_fold<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str, row: &str, header: &str, hint: f32) -> bool {
    let open = s.expanded().contains(key);
    let staged_tail = open && s.expanded().opening_tail_skip(key).is_some_and(|skip| skip > 0);
    let held = !staged_tail && sticky_header_stuck_in(s.ends(), s.active_session_id(), row, header);
    if springing(s) && !(open && !held && !staged_tail && sweeps_end(s, row, hint)) {
        let opening = flip_fold(s, key);
        anchor_fold(s, tx, opening, row, header, held);
        opening
    } else {
        tx.instant();
        let opening = toggle_expanded(s, key);
        anchor(s, tx, opening, row, header);
        opening
    }
}

/// Opens or shuts tool group `key` (`turns::group`) on the fold spring (p277).
pub fn toggle_group<S: TimelineHost>(key: String) -> impl Fn(&mut S, &mut Tx) + 'static {
    toggle_group_with(key, 0.0)
}

/// [`toggle_group`] with `hint`, fallback body height estimate for the pinned-end sweep cap.
pub fn toggle_group_with<S: TimelineHost>(key: String, hint: f32) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        press_fold(s, tx, &key, &key, &format!("{key}/trigger"), hint);
    }
}

/// Opens or shuts a virtualized tool group on the fold spring, evaluating `tail_range(s, vh)`
/// lazily inside the press only when opening a closed, non-shutting group at the pinned end.
pub(crate) fn press_group_lazy<S: TimelineHost>(
    s: &mut S, tx: &mut Tx, session: Option<&str>, key: &str, hint: f32, tail_range: impl FnOnce(&S, f32) -> Option<(usize, usize)>,
) {
    let open = s.expanded().contains(key);
    if springing(s) && !open {
        let range = if is_shutting(s, key) {
            s.expanded().opening_tail_range(key)
        } else {
            pinned_end_viewport(s).and_then(|vh| tail_range(s, vh))
        };
        let owner = session.map(str::to_owned).or_else(|| s.active_session_id().map(str::to_owned));
        if let (Some((skip, end)), Some(sid)) = (range.filter(|&(n, _)| n > 0), owner.as_deref()) {
            let now = s.clock();
            let until = now + open_tail_secs(s.knobs());
            let fx = s.expanded_mut().step_for(Some(sid), key, Event::OpenTail { session: sid, until, skip, end });
            apply_effects(s, Some(tx), Some(now), fx);
            // Land the sticky header's opaque `bg_base` fill immediately so rising steps never bleed.
            tx.color_motion(Spring::NONE);
            return;
        }
    }
    press_fold(s, tx, key, key, &format!("{key}/trigger"), hint);
}

/// [`toggle_group_with`] for a virtualized tool group of `rows` planned items.
pub fn toggle_group_rows<S: TimelineHost>(key: String, hint: f32, rows: usize) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        press_group_lazy(s, tx, None, &key, hint, |_, vh| tail_skip_by(vh, rows, |_| TAIL_ROW_H).map(|skip| (skip, rows)));
    }
}

/// Collapses tool group `key` if it is currently open (`nested-rail.ts`, #460).
pub fn collapse_group<S: TimelineHost>(key: String) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        if !s.expanded().contains(&key) || is_shutting(s, &key) {
            return;
        }
        press_fold(s, tx, &key, &key, &format!("{key}/trigger"), 0.0);
    }
}

#[inline(never)]
fn poll_check_due(expanded: &Disclosures, ends: &crate::jump::Ends, now: f64, tx: &mut Tx) -> bool {
    let Some(due) = expanded.next_due() else {
        expanded.3.sync_wake(Some(now), None, tx);
        return false;
    };
    // drawn_rect_into follows springs every frame. on_drawn_layout only
    // reports once they rest, which is too late to brake at the sticky line.
    for (key, d) in &expanded.0 {
        if let Disclosure::OpeningTail { session, .. } = d && let Some(m) = ends.recall.get(session) {
            m.sample_group_trigger(key);
        }
    }
    if now + 1e-9 < due {
        expanded.3.sync_wake(Some(now), Some(due), tx);
        return false;
    }
    true
}

/// Drops the bodies of folds that have finished shutting, settles staged tall-group opens once
/// their trailing page finishes rising, and reconciles the keyed timer wake in O(1).
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    if !poll_check_due(s.expanded(), s.ends(), now, tx) { return false; }
    let effects = s.expanded_mut().step("", Event::Tick { now });
    apply_effects(s, Some(tx), Some(now), effects);
    s.expanded().sync_wake(Some(now), tx);
    true
}
