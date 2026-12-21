//! A copy button's tick: pressing Copy turns its icon into a tick for a moment, as Desktop's
//! does, so the press shows it worked. The tick grows in on a short spring; both swaps back are
//! instant.
//!
//! Each button has its own feedback, as each Desktop copy button has its own
//! `CopyFeedbackState` (`session-ui/src/components/copy-machine.ts:7-10`): two buttons pressed
//! one after the other both show their ticks. Desktop's `copying` has no counterpart: Rune writes
//! the clipboard in the press, so a press goes straight to `copied`, and a press again restarts
//! its time (`copy.requested` from `copied`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::machine::Effects;
use rune::{El, Tx, WakeKey, row};

use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::palette::Pal;

/// `COPY_FEEDBACK_MS`: seconds the tick stays after Copy.
pub const SHOW: f64 = 2.0;
/// Seconds the tick takes to grow in.
pub const GROW: f32 = 0.15;
/// The tick's starting scale.
pub const FROM: f32 = 0.7;

/// Unique even ASCII `WakeKey` (`b"copy_tcp"`, LSB `0`) for copy-button tick expiry.
const COPIED_WAKE_KEY: WakeKey = WakeKey::new(0x636f_7079_5f74_6370);

/// One button's feedback; a button not listed is `idle`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Feedback {
    /// `copied`: the tick shows until `until` on the app clock (`schedule-reset`).
    Copied { until: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// `copy.requested` and `copy.succeeded`: the press wrote the clipboard at `now`; the tick
    /// shows for `secs`.
    Copied { now: f64, secs: f64 },
    /// `reset.due`: the clock reached `now`.
    Tick { now: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    WakeAt(f64),
}

/// Maximum interval in seconds between consecutive clicks in a triple-click sequence, matching
/// Rune's default `double_click_interval`.
const CLICK_INTERVAL: f64 = 0.5;
/// Maximum pointer drift in points between consecutive clicks, matching Rune's `CLICK_SLOP`.
const CLICK_SLOP: f32 = 4.0;

/// Explicit multi-click state machine for copying a section on triple-click while leaving
/// single-click caret placement, drag selection, and double-click word selection untouched.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ZoneClicks {
    #[default]
    Idle,
    One {
        key: String,
        at: f64,
        point: [f32; 2],
    },
    Two {
        key: String,
        at: f64,
        point: [f32; 2],
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClickEvent<'a> {
    PrimaryDown {
        key: &'a str,
        now: f64,
        point: [f32; 2],
    },
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickEffect {
    CopySection,
}

impl ZoneClicks {
    pub fn step(&mut self, event: ClickEvent<'_>) -> Effects<ClickEffect> {
        let near = |a: [f32; 2], b: [f32; 2], dt: f64| {
            (0.0..=CLICK_INTERVAL).contains(&dt) && (a[0] - b[0]).hypot(a[1] - b[1]) <= CLICK_SLOP
        };
        match event {
            ClickEvent::Reset => {
                *self = Self::Idle;
                Effects::none()
            }
            ClickEvent::PrimaryDown { key, now, point } => match self {
                Self::One { key: prev, at, point: p0 } if prev == key && near(*p0, point, now - *at) => {
                    *self = Self::Two { key: key.to_owned(), at: now, point };
                    Effects::none()
                }
                Self::Two { key: prev, at, point: p1 } if prev == key && near(*p1, point, now - *at) => {
                    *self = Self::Idle;
                    Effects::one(ClickEffect::CopySection)
                }
                _ => {
                    *self = Self::One { key: key.to_owned(), at: now, point };
                    Effects::none()
                }
            },
        }
    }
}

thread_local! {
    static EMPTY_KEYS: Rc<[String]> = Rc::from([]);
}

#[inline]
fn empty_keys() -> Rc<[String]> {
    EMPTY_KEYS.with(Rc::clone)
}

/// Every copy button showing its tick, by key, plus passive triple-click state for code/output zones.
pub struct Copied {
    ticks: HashMap<String, Feedback>,
    /// Owning session of each active tick key (empty while idle) for per-session memo stamps.
    owners: HashMap<String, String>,
    /// Cached sorted snapshot of active tick keys, rebuilt only when `ticks` membership changes.
    keys: Rc<[String]>,
    /// Precomputed order-independent hash stamp of all active tick keys.
    stamp: u64,
    /// Interior-mutable so clicks 1-2 and non-primary resets never bump `Tracked<Copied>`.
    clicks: RefCell<ZoneClicks>,
    /// Earliest copy-tick expiry deadline currently armed under `COPIED_WAKE_KEY`.
    armed_wake: Cell<Option<f64>>,
}

impl Default for Copied {
    fn default() -> Self {
        Self {
            ticks: HashMap::new(),
            owners: HashMap::new(),
            keys: empty_keys(),
            stamp: 0,
            clicks: RefCell::new(ZoneClicks::default()),
            armed_wake: Cell::new(None),
        }
    }
}

fn earliest_finite_due(copied: &Copied) -> Option<f64> {
    copied
        .ticks
        .values()
        .filter_map(|Feedback::Copied { until }| until.is_finite().then_some(*until))
        .reduce(f64::min)
}

fn sync_wake(copied: &Copied, due: Option<f64>, tx: &mut Tx) {
    if let Some(at) = due.filter(|d| d.is_finite()) {
        let clock = tx.clock();
        if copied.armed_wake.get().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) {
            return;
        }
        copied.armed_wake.set(Some(at));
        tx.wake_at_key(COPIED_WAKE_KEY, at);
        return;
    }
    if copied.armed_wake.take().is_some() {
        tx.cancel_wake(COPIED_WAKE_KEY);
    }
}

impl Copied {
    fn refresh_cache(&mut self) {
        if self.ticks.is_empty() {
            self.keys = empty_keys();
            self.stamp = 0;
            return;
        }
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut keys: Vec<String> = self.ticks.keys().cloned().collect();
        keys.sort();
        self.stamp = keys.iter().fold(0u64, |sum, key| {
            let mut h = DefaultHasher::new();
            key.hash(&mut h);
            sum.wrapping_add(h.finish())
        });
        self.keys = Rc::from(keys);
    }

    /// `transitionCopyFeedback` for button `key` (any key for [`Event::Tick`], which steps all).
    pub fn step(&mut self, key: &str, event: Event) -> Effects<Effect> {
        self.step_for(None, key, event)
    }

    /// Like [`Self::step`], attributing `Event::Copied` to `session` so another tab's active copy
    /// tick never invalidates unrelated resident sessions' memo keys.
    pub fn step_for(&mut self, session: Option<&str>, key: &str, event: Event) -> Effects<Effect> {
        match event {
            Event::Copied { now, secs } => {
                let until = now + secs;
                let existed = self.ticks.insert(key.to_owned(), Feedback::Copied { until }).is_some();
                match session {
                    Some(sid) => { self.owners.insert(key.to_owned(), sid.to_owned()); }
                    None => { self.owners.remove(key); }
                }
                if !existed {
                    self.refresh_cache();
                }
                Effects::one(Effect::WakeAt(until))
            }
            Event::Tick { now } => {
                let before = self.ticks.len();
                self.ticks.retain(|_, Feedback::Copied { until }| *until > now + 1e-9);
                if self.ticks.len() != before {
                    self.owners.retain(|k, _| self.ticks.contains_key(k));
                    self.refresh_cache();
                }
                let next = self.ticks.values().map(|Feedback::Copied { until }| *until).reduce(f64::min);
                next.map_or(Effects::none(), |due| Effects::one(Effect::WakeAt(due)))
            }
        }
    }

    /// Earliest expiry deadline across active copy ticks, if any (`NaN` if an entry has a `NaN`
    /// deadline so callers evict it immediately instead of waiting past it).
    pub fn next_due(&self) -> Option<f64> {
        let mut earliest: Option<f64> = None;
        for Feedback::Copied { until } in self.ticks.values() {
            if until.is_nan() {
                return Some(f64::NAN);
            }
            earliest = Some(earliest.map_or(*until, |cur| cur.min(*until)));
        }
        earliest
    }

    /// Whether zero copy ticks are currently active (O(1)).
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.ticks.is_empty()
    }

    /// Whether copy button `key` currently shows its tick.
    #[inline]
    pub fn contains(&self, key: &str) -> bool {
        !self.ticks.is_empty() && self.ticks.contains_key(key)
    }

    /// Order-independent hash stamp of active copy ticks owned by `session` (or unattributed).
    /// Returns `0` in O(1) when no copy tick is active.
    pub fn session_stamp(&self, session: &str) -> u64 {
        if self.ticks.is_empty() {
            return 0;
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { crate::jump::split_bridge::copied_session_stamp(self, session) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.session_stamp_impl(session) }
    }

    pub(crate) fn session_stamp_impl(&self, session: &str) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        self.ticks
            .keys()
            .filter(|k| self.owners.get(*k).is_none_or(|sid| sid == session))
            .fold(0u64, |sum, key| {
                let mut h = DefaultHasher::new();
                key.hash(&mut h);
                sum.wrapping_add(h.finish())
            })
    }
}

/// Passively observes a button-down inside zone `key` and copies `copy` on triple-click, calling
/// `tx.live_only()` on clicks 1 and 2 so view commits only run when the copied tick activates.
#[inline]
pub fn observe_zone_press<S: TimelineHost>(
    s: &mut S,
    key: &str,
    btn: rune::PointerButton,
    point: [f32; 2],
    copy: &str,
    tx: &mut Tx,
) {
    if btn != rune::PointerButton::Primary {
        ops::reset_zone_clicks(s.copied_state());
        tx.live_only();
        return;
    }
    if ops::observe_zone_primary(s.copied_state(), key, s.clock(), point) {
        tx.copy(copy.to_owned());
        mark_copied(s, key, tx);
        return;
    }
    tx.live_only();
}

/// Show feedback for button `key` in the active session of host `s` through `tx`.
#[inline]
pub fn mark_copied<S: TimelineHost>(s: &mut S, key: impl Into<String>, tx: &mut Tx) {
    let session = s.active_session_id().map(str::to_owned);
    mark_copied_for(s, session.as_deref(), &key.into(), tx);
}

/// Show feedback for button `key` on host `s` and schedule its reset through `tx`.
/// `session` identifies the displayed transcript, which can differ from the active
/// route. `None` is for buttons without an owning session.
#[inline]
pub(crate) fn mark_copied_for<S: TimelineHost>(s: &mut S, session: Option<&str>, key: &str, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    crate::jump::split_bridge::copied_mark(s, session, key, tx);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    ops::mark_copied(s, session, key, tx);
}

/// Whether copy button `key` shows its tick (`poll` evicts expired entries before view, so view
/// memos never read the 60 Hz frame clock).
#[inline]
pub fn is_copied<S: TimelineHost>(s: &S, key: &str) -> bool {
    ops::is_copied(s.copied_state(), key)
}

/// Allocation-free check for a copy key composed of `prefix` + `suffix`.
#[inline]
pub fn is_copied_prefixed<S: TimelineHost>(s: &S, prefix: &str, suffix: &str) -> bool {
    ops::is_copied_prefixed(s.copied_state(), prefix, suffix)
}

/// Order-independent hash stamp of all active copy ticks in O(1) without allocating or hashing.
#[inline]
pub fn stamp<S: TimelineHost>(s: &S) -> u64 {
    ops::stamp(s.copied_state())
}

/// Order-independent hash stamp of active copy ticks whose key contains `needle`.
#[inline]
pub fn stamp_containing<S: TimelineHost>(s: &S, needle: &str) -> u64 {
    ops::stamp_containing(s.copied_state(), needle)
}

/// The copy buttons showing their ticks now, in order (`poll` evicts expired entries before view).
#[inline]
pub fn current<S: TimelineHost>(s: &S) -> Vec<String> {
    ops::current(s.copied_state())
}

/// Shared O(1) snapshot of the copy buttons showing their ticks now (`poll` evicts expired entries
/// before view), avoiding per-token `Vec<String>` clones across streaming Markdown rebuilds.
#[inline]
pub fn shared<S: TimelineHost>(s: &S) -> Rc<[String]> {
    ops::shared(s.copied_state())
}

/// Shared O(1) empty copy-tick key slice for Markdown call sites without code blocks.
#[inline]
pub fn empty() -> Rc<[String]> {
    empty_keys()
}

/// The button's glyph, `size` pt in `color`: the copy icon, or the tick growing in.
#[inline]
pub fn glyph<S: TimelineHost>(s: &S, key: &str, size: f32, color: rune::Color) -> El {
    ops::glyph(s.copied_state(), key, size, color)
}

/// [`glyph`] with `copy` as the resting icon.
#[inline]
pub fn glyph_of<S: TimelineHost>(s: &S, key: &str, size: f32, color: rune::Color, copy: &'static rune::Icon) -> El {
    ops::glyph_of(s.copied_state(), key, size, color, copy)
}

/// Shared 24 pt ghost copy icon button: shows `"Copied"` with `help_open(done)` while `done`
/// holds, else `idle_label`, and on press copies the text yielded by `copy(s)` and marks
/// `copy_key(&copied)` copied (deferring key hashing/formatting until pressed).
#[allow(clippy::too_many_arguments)]
pub(crate) fn icon_button_lazy<S: TimelineHost>(
    p: &Pal,
    slot_key: &'static str,
    done: bool,
    idle_label: &'static str,
    help_above: bool,
    glyph: El,
    copy: impl Fn(&mut S) -> Option<String> + 'static,
    copy_key: impl Fn(&str) -> String + 'static,
) -> El {
    icon_button_face(p, slot_key, done, idle_label, help_above, glyph).on_press(
        move |s: &mut S, tx: &mut Tx| {
            if let Some(copied) = copy(s) {
                let key = copy_key(&copied);
                tx.copy(copied);
                mark_copied(s, key, tx);
            }
        },
    )
}

#[inline(never)]
fn icon_button_face(
    p: &Pal,
    slot_key: &'static str,
    done: bool,
    idle_label: &'static str,
    help_above: bool,
    glyph: El,
) -> El {
    let label = if done {
        opencode_i18n::t!("ui.message.copied")
    } else {
        idle_label
    };
    let b = row()
        .key(slot_key)
        .role("button")
        .label(label)
        .help(label)
        .help_open(done)
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(glyph);
    if help_above { b.help_above() } else { b }
}

/// Shared 24 pt ghost copy icon button: shows `"Copied"` with `help_open(done)` while `done`
/// holds, else `idle_label`, and marks `copy_key` copied whenever `copy(s)` yields text.
#[allow(clippy::too_many_arguments)]
pub(crate) fn icon_button_with<S: TimelineHost>(
    p: &Pal,
    slot_key: &'static str,
    copy_key: String,
    done: bool,
    idle_label: &'static str,
    help_above: bool,
    glyph: El,
    copy: impl Fn(&mut S) -> Option<String> + 'static,
) -> El {
    icon_button_lazy::<S>(
        p,
        slot_key,
        done,
        idle_label,
        help_above,
        glyph,
        copy,
        move |_| copy_key.clone(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn icon_button<S: TimelineHost>(
    p: &Pal,
    slot_key: &'static str,
    copy_key: String,
    done: bool,
    idle_label: &'static str,
    help_above: bool,
    glyph: El,
    text: String,
) -> El {
    icon_button_with::<S>(p, slot_key, copy_key, done, idle_label, help_above, glyph, move |_| Some(text.clone()))
}

/// Drops the ticks whose time is up, and wakes for the next.
#[inline]
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    let copied = s.copied_state();
    if copied.is_empty() {
        if copied.armed_wake.get().is_some() {
            sync_wake(copied, None, tx);
        }
        return false;
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { crate::jump::split_bridge::copied_poll(s, now, tx) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::poll(s, now, tx) }
}

/// Apply `key`'s feedback for `session` on host `s` through `tx` once the browser code is loaded.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn mark_copied_split<S: TimelineHost>(s: &mut S, session: Option<&str>, key: &str, tx: &mut Tx) {
    ops::mark_copied(s, session, key, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn apply_pending_copy<S: TimelineHost>(
    s: &mut S,
    key: &str,
    session: Option<&str>,
    until: f64,
    tx: &mut Tx,
) -> bool {
    let now = s.clock();
    let secs = until - now;
    if !secs.is_finite() || secs <= 0.0 {
        return false;
    }
    let copied = s.copied_state_mut();
    let _effects = copied.step_for(session, key, Event::Copied { now, secs });
    let next = earliest_finite_due(copied);
    sync_wake(copied, next, tx);
    true
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn poll_split<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    ops::poll(s, now, tx)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn tick_glyph_split(size: f32, color: rune::Color) -> El {
    ops::tick_glyph(size, color)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn stamp_containing_split(copied: &Copied, needle: &str) -> u64 {
    ops::stamp_containing_impl(copied, needle)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn is_copied_prefixed_split(copied: &Copied, prefix: &str, suffix: &str) -> bool {
    ops::is_copied_prefixed_impl(copied, prefix, suffix)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn current_split(copied: &Copied) -> Vec<String> {
    ops::current_impl(copied)
}

mod ops {
    use std::rc::Rc;

    use rune::{El, LiveRegion, Spring, SpringPair, Transition, Tx, icon};
    use rune_theme_opencode::icons as ic;

    use super::{ClickEffect, ClickEvent, Copied, Event, FROM, GROW, SHOW, earliest_finite_due, sync_wake};
    use crate::TimelineHost;

    /// Dyn-compatible host boundary for stateful copy helpers so `copied_state_mut` is only
    /// touched when a tick is written or expired.
    pub(super) trait CopiedOps: 'static {
        fn copied_state(&self) -> &Copied;
        fn copied_state_mut(&mut self) -> &mut Copied;
        fn clock(&self) -> f64;
    }

    const _: Option<&dyn CopiedOps> = None;

    impl<S: TimelineHost> CopiedOps for S {
        fn copied_state(&self) -> &Copied {
            <S as TimelineHost>::copied_state(self)
        }
        fn copied_state_mut(&mut self) -> &mut Copied {
            <S as TimelineHost>::copied_state_mut(self)
        }
        fn clock(&self) -> f64 {
            <S as TimelineHost>::clock(self)
        }
    }

    #[inline(never)]
    pub(super) fn reset_zone_clicks(copied: &Copied) {
        let _effects = copied.clicks.borrow_mut().step(ClickEvent::Reset);
    }

    #[inline(never)]
    pub(super) fn observe_zone_primary(copied: &Copied, key: &str, now: f64, point: [f32; 2]) -> bool {
        let effects = copied
            .clicks
            .borrow_mut()
            .step(ClickEvent::PrimaryDown { key, now, point });
        let mut copied_now = false;
        for ClickEffect::CopySection in effects {
            copied_now = true;
        }
        copied_now
    }

    /// Record a copy of `key` for `session` in host `s` and announce it through `tx`.
    #[inline(never)]
    pub(super) fn mark_copied(s: &mut dyn CopiedOps, session: Option<&str>, key: &str, tx: &mut Tx) {
        let event = Event::Copied { now: s.clock(), secs: SHOW };
        let copied = s.copied_state_mut();
        let _effects = copied.step_for(session, key, event);
        let next = earliest_finite_due(copied);
        sync_wake(copied, next, tx);
        tx.announce(opencode_i18n::t!("ui.message.copied"), LiveRegion::Polite);
    }

    #[inline(never)]
    pub(super) fn is_copied(copied: &Copied, key: &str) -> bool {
        copied.contains(key)
    }

    #[inline(never)]
    pub(super) fn is_copied_prefixed(copied: &Copied, prefix: &str, suffix: &str) -> bool {
        if copied.is_empty() {
            return false;
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { crate::jump::split_bridge::copied_is_copied_prefixed(copied, prefix, suffix) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { is_copied_prefixed_impl(copied, prefix, suffix) }
    }

    #[inline(never)]
    pub(super) fn is_copied_prefixed_impl(copied: &Copied, prefix: &str, suffix: &str) -> bool {
        let len = prefix.len() + suffix.len();
        copied.ticks.keys().any(|k| k.len() == len && k.starts_with(prefix) && k.ends_with(suffix))
    }

    #[inline(never)]
    pub(super) fn stamp(copied: &Copied) -> u64 {
        copied.stamp
    }

    #[inline(never)]
    pub(super) fn stamp_containing(copied: &Copied, needle: &str) -> u64 {
        if copied.keys.is_empty() {
            return 0;
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { crate::jump::split_bridge::copied_stamp_containing(copied, needle) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { stamp_containing_impl(copied, needle) }
    }

    #[inline(never)]
    pub(super) fn stamp_containing_impl(copied: &Copied, needle: &str) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        copied.keys.iter().filter(|k| k.contains(needle)).fold(0u64, |sum, key| {
            let mut h = DefaultHasher::new();
            key.hash(&mut h);
            sum.wrapping_add(h.finish())
        })
    }

    #[inline(never)]
    pub(super) fn current(copied: &Copied) -> Vec<String> {
        if copied.keys.is_empty() {
            return Vec::new();
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { crate::jump::split_bridge::copied_current(copied) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { current_impl(copied) }
    }

    #[inline(never)]
    pub(super) fn current_impl(copied: &Copied) -> Vec<String> {
        copied.keys.to_vec()
    }

    #[inline(never)]
    pub(super) fn shared(copied: &Copied) -> Rc<[String]> {
        Rc::clone(&copied.keys)
    }

    #[inline(never)]
    pub(super) fn glyph(copied: &Copied, key: &str, size: f32, color: rune::Color) -> El {
        glyph_of(copied, key, size, color, &ic::OUTLINE_COPY)
    }

    #[inline(never)]
    pub(super) fn glyph_of(
        copied: &Copied,
        key: &str,
        size: f32,
        color: rune::Color,
        copy: &'static rune::Icon,
    ) -> El {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if is_copied(copied, key)
            && let Some(tick) = crate::jump::split_bridge::copied_tick_glyph(size, color)
        {
            return tick;
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        if is_copied(copied, key) {
            return tick_glyph(size, color);
        }
        icon(copy, size).key("copy-glyph").color(color).transition(Transition::none())
    }

    #[inline(never)]
    pub(super) fn tick_glyph(size: f32, color: rune::Color) -> El {
        icon(&ic::CHECK, size).key("tick").color(color).transition(grow())
    }

    fn grow() -> Transition {
        let enter = Spring::new(GROW, 0.0);
        Transition::asymmetric(
            Transition::scale(FROM).combined(Transition::opacity()).allow_small_scale(),
            Transition::none(),
        )
        .springs(SpringPair::new(enter, Spring::NONE))
    }

    #[inline(never)]
    pub(super) fn poll(s: &mut dyn CopiedOps, now: f64, tx: &mut Tx) -> bool {
        let copied = s.copied_state();
        let Some(due) = copied.next_due() else {
            sync_wake(copied, None, tx);
            return false;
        };
        if due.is_finite() && now + 1e-9 < due {
            sync_wake(copied, Some(due), tx);
            return false;
        }
        let before = copied.ticks.len();
        let copied = s.copied_state_mut();
        let _effects = copied.step("", Event::Tick { now });
        let next = earliest_finite_due(copied);
        sync_wake(copied, next, tx);
        copied.ticks.len() != before
    }
}
