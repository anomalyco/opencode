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

use std::collections::HashMap;

use rune::machine::Effects;
use rune::{El, Spring, Transition, Tx, el};
use rune_knobs::{Group, Knob, Knobs};

use crate::TimelineHost;

/// A tool group folding open or shut, as a critically damped spring's duration: Kit asked for
/// 150-200 ms, ease out, no bounce. However long the group, only what shows of it moves.
pub const FOLD_SPEED: Knob = Knob::new("Fold speed", 0.08, 0.5, 0.20).step(0.01).about("Seconds a tool group takes to fold");

/// How deep a fold's bottom edge feathers while it moves, opening and shutting: soft enough
/// that lines dissolve into the rows below rather than being cut, crisp again once it lands.
pub const FOLD_FEATHER: Knob = Knob::new("Fold edge", 0.0, 64.0, 24.0).step(1.0).about("Points the moving edge fades over");

/// How a timeline disclosure opens and closes: on the fold spring, or at once.
pub const FOLD_MOTION: Knob = Knob::choice("Timeline disclosures", &["0.20 s spring", "Instant"], 0)
    .about("Spring for opening and closing timeline blocks")
    .hints(&["Smooth 0.20 s height spring", "Instant snap (no fold)"]);

/// How far closing a fold may sweep the transcript at the timeline's pinned end before it snaps
/// shut instead: ordinary visible groups (~1 viewport tall, including open shell consoles inside
/// them) fold shut smoothly on the spring, while multi-screen groups of forty+ tools snap cleanly
/// instead of pulling >1,000 pt down in a fifth of a second (#1795, #1809).
pub const FOLD_TRAVEL_CAP: Knob = Knob::new("End sweep cap", 200.0, 2000.0, 1000.0).step(40.0)
    .about("Max pinned-end collapse travel before snapping shut");

pub const GROUP: Group = Group::new("Tool groups", "tool-groups", &[FOLD_SPEED, FOLD_FEATHER, FOLD_MOTION, FOLD_TRAVEL_CAP]).under("Timeline");

/// One disclosure the reader toggled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Disclosure {
    /// `status: "open"`, touched.
    Open,
    /// A tall tool group rising open at the timeline's pinned end: only its trailing rows
    /// (`items[skip..]`, roughly one viewport tall) mount while the row rises smoothly to the top
    /// with the bottom pinned in place. At `until` on the app clock it settles to
    /// [`Disclosure::Open`] and prepends the earlier rows offscreen above the sticky header with
    /// zero movement on screen.
    OpeningTail { until: f64, skip: usize },
    /// `status: "closed"`, touched: shut where its default shows it open.
    Shut,
    /// A fold springing shut: what it showed stays mounted under the row's clip until `until`
    /// on the app clock, then it follows its default: shut, or open where the reader shut a
    /// disclosure that shows open untouched.
    Shutting { until: f64, default_open: bool },
}

impl Disclosure {
    /// Whether this disclosure currently shows as open (including a staged pinned-end rise).
    #[inline]
    pub fn is_open(self) -> bool {
        matches!(self, Disclosure::Open | Disclosure::OpeningTail { .. })
    }

    fn due(self) -> Option<f64> {
        match self {
            Disclosure::OpeningTail { until, .. } | Disclosure::Shutting { until, .. } => Some(until),
            Disclosure::Open | Disclosure::Shut => None,
        }
    }
}

/// `toggle.requested` and the fold's own timer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// The reader opened it.
    Open,
    /// A tall group opens at the pinned end: rise only its trailing rows (`items[skip..]`) until
    /// `until`, then settle to full [`Disclosure::Open`].
    OpenTail { until: f64, skip: usize },
    /// The reader shut it; `default_open` is what it shows untouched.
    Shut { default_open: bool },
    /// A fold shuts: it springs shut until `until`.
    Fold { until: f64, default_open: bool },
    /// It follows its default again (a story or test resetting it).
    Forget,
    /// The app clock reached `now`: folds that finished shutting drop and staged opens settle.
    Tick { now: f64 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// A fold's body unmounts or finishes staged opening at this time on the app clock.
    WakeAt(f64),
    /// A staged tall-group open finished rising: snap the full list in above the sticky header.
    SettleTail(String),
}

const FOLD_MASK_CAP: usize = 256;

#[derive(Clone, Debug)]
struct FoldMask {
    progress: rune::Live<f32>,
    offset: rune::Live<[f32; 2]>,
    travel: f32,
    seq: u64,
}

#[derive(Debug, Default)]
struct FoldMaskStore {
    entries: HashMap<String, FoldMask>,
    next_seq: u64,
}

type FoldMaskMap = std::sync::Arc<std::sync::Mutex<FoldMaskStore>>;

/// Every disclosure the reader toggled, by key; one not listed follows its default.
#[derive(Clone, Debug, Default)]
pub struct Disclosures(HashMap<String, Disclosure>, FoldMaskMap);

impl Disclosures {
    /// One transition of disclosure `key`.
    pub fn step(&mut self, key: &str, event: Event) -> Effects<Effect> {
        match event {
            Event::Open => {
                self.0.insert(key.to_owned(), Disclosure::Open);
                Effects::none()
            }
            Event::OpenTail { until, skip } => {
                self.0.insert(key.to_owned(), Disclosure::OpeningTail { until, skip });
                Effects::one(Effect::WakeAt(until))
            }
            Event::Shut { default_open: true } => {
                self.0.insert(key.to_owned(), Disclosure::Shut);
                Effects::none()
            }
            Event::Shut { default_open: false } | Event::Forget => {
                self.0.remove(key);
                Effects::none()
            }
            Event::Fold { until, default_open } => {
                self.0.insert(key.to_owned(), Disclosure::Shutting { until, default_open });
                Effects::one(Effect::WakeAt(until))
            }
            Event::Tick { now } => {
                let mut effects = Effects::none();
                let settled_opens: Vec<(String, usize)> = self
                    .0
                    .iter()
                    .filter_map(|(k, d)| match d {
                        Disclosure::OpeningTail { until, skip } if *until <= now + 1e-9 => Some((k.clone(), *skip)),
                        _ => None,
                    })
                    .collect();
                for (k, skip) in settled_opens {
                    self.0.insert(k.clone(), Disclosure::Open);
                    if skip > 0 {
                        effects.push(Effect::SettleTail(k));
                    }
                }
                // A fold the reader shut follows its default (shut) again; one that shut a
                // disclosure showing open untouched stays the reader's shut, so it does not
                // spring back open a fifth of a second later.
                let landed: Vec<(String, bool)> = self
                    .0
                    .iter()
                    .filter_map(|(k, d)| match d {
                        Disclosure::Shutting { until, default_open } if *until <= now + 1e-9 => Some((k.clone(), *default_open)),
                        _ => None,
                    })
                    .collect();
                for (k, default_open) in landed {
                    if default_open {
                        self.0.insert(k, Disclosure::Shut);
                    } else {
                        self.0.remove(&k);
                    }
                }
                if let Some(due) = self.next_due() {
                    effects.push(Effect::WakeAt(due));
                }
                effects
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<Disclosure> {
        self.0.get(key).copied()
    }

    /// Allocation-free lookup for a key formed by concatenating `prefix` and `suffix`.
    pub fn get_prefixed(&self, prefix: &str, suffix: &str) -> Option<Disclosure> {
        self.get_parts(prefix, suffix, "")
    }

    /// Allocation-free lookup for a key formed by concatenating `a`, `b`, and `c`.
    pub fn get_parts(&self, a: &str, b: &str, c: &str) -> Option<Disclosure> {
        if self.0.is_empty() {
            return None;
        }
        let total = a.len() + b.len() + c.len();
        let mut buf = [0u8; 128];
        if total <= buf.len() {
            let ab = a.len() + b.len();
            buf[..a.len()].copy_from_slice(a.as_bytes());
            buf[a.len()..ab].copy_from_slice(b.as_bytes());
            buf[ab..total].copy_from_slice(c.as_bytes());
            if let Ok(key) = std::str::from_utf8(&buf[..total]) {
                return self.0.get(key).copied();
            }
        }
        let mut owned = String::with_capacity(total);
        owned.push_str(a);
        owned.push_str(b);
        owned.push_str(c);
        self.0.get(&owned).copied()
    }

    /// Whether the reader opened `key`.
    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some_and(Disclosure::is_open)
    }

    /// Leading row count withheld while `key` is rising its trailing page at the pinned end.
    pub fn opening_tail_skip(&self, key: &str) -> Option<usize> {
        match self.get(key) {
            Some(Disclosure::OpeningTail { skip, .. }) => Some(skip),
            _ => None,
        }
    }

    /// True when no disclosures have been toggled in any state.
    #[inline]
    pub fn none_touched(&self) -> bool {
        self.0.is_empty()
    }

    /// Single-pass order-independent stamp of all touched disclosures (including `OpeningTail::skip`).
    pub(crate) fn all_stamp(&self) -> u64 {
        if self.0.is_empty() { return 0; }
        use std::hash::{DefaultHasher, Hash, Hasher};
        let sum = self.0.iter().fold(0u64, |acc, (k, d)| {
            let mut h = DefaultHasher::new();
            (k, std::mem::discriminant(d), match d { Disclosure::OpeningTail { skip, .. } => *skip, _ => 0 }).hash(&mut h);
            acc.wrapping_add(h.finish())
        });
        let mut h = DefaultHasher::new(); (self.0.len(), sum).hash(&mut h); h.finish()
    }

    /// Stamp of toggled keys starting with `prefix`.
    pub fn stamp(&self, prefix: &str) -> u64 { self.stamp_parts(prefix, "", "") }

    /// Like [`Self::stamp`] for concatenated `a + b + c` without allocating a temporary `String`.
    pub fn stamp_parts(&self, a: &str, b: &str, c: &str) -> u64 {
        if self.0.is_empty() { return 0; }
        use std::hash::{DefaultHasher, Hash, Hasher};
        self.0.iter()
            .filter(|(k, _)| k.strip_prefix(a).and_then(|r| r.strip_prefix(b)).is_some_and(|r| r.starts_with(c)))
            .fold(0, |sum, (key, state)| {
                let mut h = DefaultHasher::new();
                (key, std::mem::discriminant(state)).hash(&mut h);
                sum.wrapping_add(h.finish())
            })
    }

    /// True when any key starting with `a + b + c` is currently springing shut.
    pub fn any_shutting_parts(&self, a: &str, b: &str, c: &str) -> bool {
        !self.0.is_empty()
            && self.0.iter().any(|(key, state)| {
                matches!(state, Disclosure::Shutting { .. })
                    && key
                        .strip_prefix(a)
                        .and_then(|r| r.strip_prefix(b))
                        .is_some_and(|r| r.starts_with(c))
            })
    }

    /// Live progress (`0.0` open, `1.0` folded shut) and vertical expand travel offset tracks
    /// for a user prompt's bottom fade mask. Bounded to `FOLD_MASK_CAP` settled entries (active
    /// open/opening/shutting masks are never evicted).
    pub fn fold_mask(&self, key: &str, shut: bool, travel: f32) -> (rune::Live<f32>, rune::Live<[f32; 2]>) {
        let mut store = self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        store.next_seq = store.next_seq.wrapping_add(1);
        let seq = store.next_seq;
        let entry = store.entries.entry(key.to_owned()).or_insert_with(|| FoldMask {
            progress: rune::Live::new(if shut { 1.0 } else { 0.0 }),
            offset: rune::Live::new([0.0, if shut { 0.0 } else { travel }]),
            travel,
            seq,
        });
        entry.travel = travel;
        entry.seq = seq;
        let out = (entry.progress.clone(), entry.offset.clone());
        while store.entries.len() > FOLD_MASK_CAP {
            let victim = store.entries.iter()
                .filter(|(k, _)| k.as_str() != key && matches!(self.0.get(k.as_str()), None | Some(Disclosure::Shut)))
                .min_by_key(|(_, e)| e.seq)
                .map(|(k, _)| k.clone());
            let Some(victim) = victim else { break };
            store.entries.remove(&victim);
        }
        out
    }

    /// Drives an existing fold-mask track for `key` toward `shut` (`1.0` shut, `0.0` open),
    /// springing when `animate` holds and snapping immediately otherwise.
    pub(crate) fn set_fold_mask(&self, key: &str, shut: bool, animate: bool) {
        let mut store = self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let seq = store.next_seq.wrapping_add(1);
        if let Some(entry) = store.entries.get_mut(key) {
            entry.seq = seq;
            let target = if shut { 1.0 } else { 0.0 };
            if animate {
                entry.progress.set(target);
                if shut { entry.offset.snap([0.0, 0.0]); } else { entry.offset.set([0.0, entry.travel]); }
            } else {
                entry.progress.snap(target);
                entry.offset.snap([0.0, if shut { 0.0 } else { entry.travel }]);
            }
            store.next_seq = seq;
        }
    }

    /// Opens `key`; true when it wasn't open.
    pub fn insert(&mut self, key: String) -> bool {
        let was = self.contains(&key);
        self.step(&key, Event::Open);
        self.set_fold_mask(&key, false, false);
        !was
    }

    /// `key` follows its default again; true when it was open.
    pub fn remove(&mut self, key: &str) -> bool {
        let was = self.contains(key);
        self.step(key, Event::Forget);
        self.set_fold_mask(key, true, false);
        was
    }

    /// The keys the reader opened.
    pub fn iter(&self) -> impl Iterator<Item = &String> {
        self.0.iter().filter(|(_, d)| d.is_open()).map(|(k, _)| k)
    }

    /// How many the reader opened.
    pub fn len(&self) -> usize {
        self.iter().count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every disclosure the reader opened (`true`) or shut (`false`), for keeping across a
    /// restart; one springing shut counts as shut.
    pub fn touched(&self) -> impl Iterator<Item = (&String, bool)> {
        self.0.iter().map(|(k, d)| (k, d.is_open()))
    }

    /// Takes back what [`Disclosures::touched`] kept; what the reader toggled since stays.
    pub fn restore(&mut self, touched: impl IntoIterator<Item = (String, bool)>) {
        for (k, open) in touched {
            if let std::collections::hash_map::Entry::Vacant(v) = self.0.entry(k) {
                let key = v.key().clone();
                v.insert(if open { Disclosure::Open } else { Disclosure::Shut });
                self.set_fold_mask(&key, !open, false);
            }
        }
    }

    /// Keeps the toggled disclosures whose key passes `keep`.
    pub fn retain(&mut self, mut keep: impl FnMut(&String) -> bool) {
        self.0.retain(|k, _| keep(k));
        let mut store = self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        store.entries.retain(|k, entry| {
            let kept = keep(k);
            if !kept {
                entry.progress.snap(1.0);
                entry.offset.snap([0.0, 0.0]);
            }
            kept
        });
    }

    pub fn clear(&mut self) {
        self.0.clear();
        let mut store = self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in store.entries.values() {
            entry.progress.snap(1.0);
            entry.offset.snap([0.0, 0.0]);
        }
        store.entries.clear();
    }

    /// When the next fold finishes shutting or staged opening.
    fn next_due(&self) -> Option<f64> {
        self.0.values().filter_map(|d| d.due()).reduce(f64::min)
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

/// Opens `key` if the reader hadn't, else lets it follow its default (shut); true when it is now
/// open.
pub fn toggle_expanded<S: TimelineHost>(s: &mut S, key: &str) -> bool {
    let opening = !s.expanded().contains(key);
    s.expanded_mut().step(key, if opening { Event::Open } else { Event::Forget });
    s.expanded().set_fold_mask(key, !opening, false);
    opening
}

/// Whether disclosure `key` is open: as last opened or shut, else `default` (Timeline detail's
/// Collapse setting for shells, edits and thinking, as Desktop's `disclosure.value(id) ?? default`).
pub fn is_open<S: TimelineHost>(s: &S, key: &str, default: bool) -> bool {
    match s.expanded().get(key) {
        Some(d) => d.is_open(),
        None => default,
    }
}

/// Opens or shuts `key` whatever its default.
pub fn set_open<S: TimelineHost>(s: &mut S, key: &str, open: bool) {
    shut_or_open(s, key, open, true);
}

/// Opens `key`, or shuts it for good when `default_open` says it would show open untouched, and
/// takes the reader's state back to `default_open` otherwise.
fn shut_or_open<S: TimelineHost>(s: &mut S, key: &str, open: bool, default_open: bool) {
    s.expanded_mut().step(key, if open { Event::Open } else { Event::Shut { default_open } });
    s.expanded().set_fold_mask(key, !open, false);
}

/// Whether timeline disclosures spring open and shut: the `Timeline disclosures` knob says so
/// and the reader hasn't asked for reduced motion.
pub fn springing<S: TimelineHost>(s: &S) -> bool {
    !s.reduced_motion() && s.knobs().get(&FOLD_MOTION) < 0.5
}

/// How far closing an open fold `row` would travel across the transcript: its drawn body height
/// from the last frame, or `hint` when the row has not been measured yet. Read from the mounted
/// row's drawn rect (`recall::Marks`, written by `drawn_rect_into`), which answers in a press
/// handler where `rune::memo::layout_with` is always `None`.
fn travel<S: TimelineHost>(s: &S, row: &str, hint: f32) -> f32 {
    if s.expanded().opening_tail_skip(row).is_some_and(|skip| skip > 0) {
        return hint;
    }
    let drawn = s.active_session_id().and_then(|id| s.ends().recall.marks(id).height(row));
    match drawn {
        // Less the 28 pt header the row keeps while shut (`turns::group`, `compaction`).
        Some(h) => (h - 28.0).max(0.0),
        None => hint,
    }
}

/// Whether closing an open fold `row` at the timeline's pinned end would sweep rows above it by
/// more than `End sweep cap` in one spring. `hint` is the fallback body height when `row` has not
/// been measured yet. Bounded by how far the timeline is scrolled past its top (`scrolled_above`).
pub fn sweeps_end<S: TimelineHost>(s: &S, row: &str, hint: f32) -> bool {
    let Some(id) = s.active_session_id().filter(|id| s.ends().at_end(id)) else {
        return false;
    };
    let cap = s.knobs().get(&FOLD_TRAVEL_CAP);
    let dist = travel(s, row, hint);
    if dist <= cap {
        return false;
    }
    if s.more_above(id) {
        return true;
    }
    // Closing at the pinned end only pulls rows above down as far as the timeline is scrolled
    // past its top: in a short or barely-overflowing session, collapsing a fold sweeps little
    // or nothing above it and still folds smoothly on its spring.
    let sweep = s.ends().recall.marks(id).scrolled_above().map_or(dist, |above| dist.min(above));
    sweep > cap
}

/// Leading planned-row count to withhold while a tall group rises open at the timeline's pinned
/// end (`anchorTo: "end"`, `packages/app/src/session/timeline/virtualizer.tsx:401-403`). Keeping
/// only roughly one viewport of trailing rows mounted lets the group rise smoothly up from the
/// pinned bottom without sweeping thousands of points through the viewport; once the rise lands
/// with the header stuck at the top, the withheld rows prepend offscreen above it.
fn pinned_tail_skip<S: TimelineHost>(s: &S, rows: usize) -> Option<usize> {
    const ROW_MIN_H: f32 = 32.0;
    const STICK_BUFFER: f32 = 64.0;
    let id = s.active_session_id().filter(|id| s.ends().at_end(id))?;
    let vh = s.ends().recall.marks(id).viewport_height()?;
    let keep = ((vh + STICK_BUFFER) / ROW_MIN_H).ceil().max(1.0) as usize;
    rows.checked_sub(keep).filter(|&skip| skip > 0)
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
pub fn set_in_row<S: TimelineHost>(key: String, default_open: bool, row: String, hold: String, hint: f32) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        let open = is_open(s, &key, default_open);
        let opening = !open;
        if springing(s) && !(open && sweeps_end(s, &row, hint)) {
            fold_to(s, &key, opening, default_open);
            // Keep following the end while pinned (`anchorTo: "end"`,
            // `packages/app/src/session/timeline/virtualizer.tsx:401-403`).
            anchor(s, tx, opening, &row, &hold);
        } else {
            tx.instant();
            shut_or_open(s, &key, opening, default_open);
            anchor(s, tx, opening, &hold, &hold);
        }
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
        if springing(s) && !sweeps_end(s, &row, hint) {
            fold_to(s, &key, false, default_open);
            anchor(s, tx, false, &hold, &hold);
        } else {
            tx.instant();
            shut_or_open(s, &key, false, default_open);
            anchor(s, tx, false, &hold, &hold);
        }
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
    let wrap = el().key("body-wrap").w_full();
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
/// opened row and `header` the pressed one, and makes the hold it asks for: none at the
/// timeline's end, where the end holds; scrolled up, the row or header (`follow::step`).
pub fn anchor<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    // Disclosure is a no-op in Following (follow::step). Taking the mutable Tracked
    // Ends anyway invalidates every region that read the scroll position.
    if s.active_session_id().is_some_and(|id| s.ends().at_end(id)) { return; }
    let id = s.active_session_id().map(str::to_owned);
    if let Some(crate::follow::Effect::Keep(key)) = s.ends_mut().step(id.as_deref(), crate::follow::Event::Disclosure { opening, row, header }) {
        tx.keep_on_screen(key);
    }
}

/// [`anchor`] for a disclosure that must hold its row's top even at the timeline's end: a long
/// prompt or a clamped quote opening keeps its first line where the reader pressed it (`fold.rs`,
/// `user_quotes`), so only its body grows below and its start stays put. Closing, the end holds
/// as it always does.
pub fn anchor_grow<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    let id = s.active_session_id().map(str::to_owned);
    if id.as_deref().is_some_and(|id| s.ends().at_end(id)) {
        if opening {
            // Hold `row`'s top across the fold; if growing pushes the transcript's end below the
            // viewport, Rune's `keep_on_screen` detaches `stick_bottom` and emits `AtBottom(false)`.
            // If it still fits at the end, `Ends` stays `Following` in sync with `at_bottom`.
            tx.keep_on_screen(row.to_owned());
        }
        return;
    }
    if let Some(crate::follow::Effect::Keep(key)) = s.ends_mut().step(id.as_deref(), crate::follow::Event::Disclosure { opening, row, header }) {
        tx.keep_on_screen(key);
    }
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
    let event = if opening { Event::Open } else { Event::Fold { until: s.clock() + shut_secs(s.knobs()), default_open } };
    // The fold's own wake comes from `poll`, which runs after every event.
    let _ = s.expanded_mut().step(key, event);
    s.expanded().set_fold_mask(key, !opening, true);
    opening
}

/// Flips fold `key`, a timeline row that folds on its own spring (`RowSpec::wrap`); true when it
/// is now open. Shutting, it keeps what it shows mounted until `poll` drops it, so the row's
/// clip folds it away, and a press mid-motion springs back from there (never an instant snap,
/// #460).
pub fn flip_fold<S: TimelineHost>(s: &mut S, key: &str) -> bool {
    let opening = !s.expanded().contains(key);
    fold_to(s, key, opening, false)
}

/// Flips `key` as one of its presses does: on the fold's spring, unless reduced motion or
/// `Timeline disclosures` says Instant, or closing it at the timeline's pinned end would sweep
/// more than `End sweep cap` (that snaps cleanly instead, so the transcript never rides its
/// whole height in a fifth of a second). `header`, the pressed trigger, holds as [`anchor`]
/// says: scrolled up, opening holds `row` and closing holds `header`; at the pinned end,
/// opening stays pinned and smoothly follows the bottom (`anchorTo: "end"`,
/// `packages/app/src/session/timeline/virtualizer.tsx:401-403`). `hint`: fallback body height
/// estimate when the open row has not been measured, for the pinned-end collapse sweep check.
/// Returns whether `key` is now open.
pub fn press_fold<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str, row: &str, header: &str, hint: f32) -> bool {
    let open = s.expanded().contains(key);
    if springing(s) && !(open && sweeps_end(s, row, hint)) {
        let opening = flip_fold(s, key);
        anchor(s, tx, opening, row, header);
        opening
    } else {
        tx.instant();
        let opening = toggle_expanded(s, key);
        anchor(s, tx, opening, row, header);
        opening
    }
}

/// Opens or shuts tool group `key` (`turns::group`), the row folding on its own spring and the
/// timeline holding as [`anchor`] says: scrolled up, the group's row keeps its top and the steps
/// push the rows below down; at its end, the end stays pinned and the header rises smoothly up as
/// the steps open (`anchorTo: "end"`, `packages/app/src/session/timeline/virtualizer.tsx:401-403`).
/// One pressed half under the top edge keeps its row's top there, and the header, sticky once
/// open, stops at the edge with its steps under it (p277).
pub fn toggle_group<S: TimelineHost>(key: String) -> impl Fn(&mut S, &mut Tx) + 'static {
    toggle_group_with(key, 0.0)
}

/// [`toggle_group`] with `hint`, fallback body height estimate when the open row has not been
/// measured, for the pinned-end collapse sweep cap.
pub fn toggle_group_with<S: TimelineHost>(key: String, hint: f32) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        press_fold(s, tx, &key, &key, &format!("{key}/trigger"), hint);
    }
}

/// [`toggle_group_with`] for a virtualized tool group of `rows` planned items: opening at the
/// pinned end rises only the last viewportful of items smoothly from the pinned bottom, then
/// settles the earlier items offscreen above the sticky header with zero movement on screen.
pub fn toggle_group_rows<S: TimelineHost>(key: String, hint: f32, rows: usize) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        let open = s.expanded().contains(&key);
        if springing(s) && !open && let Some(skip) = pinned_tail_skip(s, rows) {
            let until = s.clock() + open_tail_secs(s.knobs());
            let _ = s.expanded_mut().step(&key, Event::OpenTail { until, skip });
            // Land the sticky header's opaque `bg_base` fill immediately so steps rising under it
            // never bleed through if it sticks on the first frame.
            tx.color_motion(Spring::NONE);
            return;
        }
        press_fold(s, tx, &key, &key, &format!("{key}/trigger"), hint);
    }
}

/// Collapses tool group `key` if it is currently open (`nested-rail.ts`): pressing a nested rail
/// mid-fold is a no-op rather than re-opening it (#460).
pub fn collapse_group<S: TimelineHost>(key: String) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        if !s.expanded().contains(&key) || is_shutting(s, &key) {
            return;
        }
        press_fold(s, tx, &key, &key, &format!("{key}/trigger"), 0.0);
    }
}

/// Drops the bodies of folds that have finished shutting, settles staged tall-group opens once
/// their trailing page finishes rising, and wakes for the next timer.
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    // Every poll comes here: the disclosures are written only when one finished shutting or rising.
    let landed = s.expanded().0.values().any(|d| d.due().is_some_and(|until| until <= now + 1e-9));
    if !landed {
        if let Some(due) = s.expanded().next_due() {
            tx.wake_at(due);
        }
        return false;
    }
    let effects = s.expanded_mut().step("", Event::Tick { now });
    let active = s.active_session_id().map(str::to_owned);
    let detached = active.as_deref().is_some_and(|id| !s.ends().at_end(id));
    for effect in effects {
        match effect {
            Effect::WakeAt(due) => tx.wake_at(due),
            Effect::SettleTail(group_key) => {
                // Prepend the earlier rows offscreen above the sticky header with no height spring:
                // while pinned, stick-bottom advances the offset by the exact prepended height;
                // if the reader scrolled up mid-rise, anchor the first visible tail item in place.
                tx.instant();
                if let Some(id) = active.as_deref()
                    && let Some(anchor) = s.ends().recall.marks(id).take_tail_anchor(&group_key)
                    && detached
                {
                    tx.keep_on_screen(anchor);
                }
            }
        }
    }
    true
}
