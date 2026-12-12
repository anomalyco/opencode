//! Where each session's timeline was being read, so switching back lands on it again, as
//! Desktop keeps a session's detached timeline alive (`session/timeline/cache.ts`).
//!
//! The timeline writes where it last drew its viewport and each row, and which rows showed, at
//! no cost to a scroll (`El::drawn_rect_into`, `El::on_visible_rows`). The place is the first
//! row showing under the viewport's top and how far above that top it starts, so what lands
//! below it while you're away doesn't move what you were reading.
mod bytes;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use rustc_hash::FxHashMap;

static NEXT_MARK_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_MARKS_ID: AtomicU64 = AtomicU64::new(1);

use rune::{El, Live};

/// Each session's last drawn timeline.
#[derive(Default)]
pub struct Recall {
    marks: RefCell<FxHashMap<String, Rc<Marks>>>,
}

/// How many row handles a timeline keeps once it grows past [`ROWS_MAX`]: the newest it drew.
const ROWS_KEPT: usize = 256;
/// The row handles a timeline holds before it lets the oldest go.
const ROWS_MAX: usize = 2 * ROWS_KEPT;
/// Bounded sticky-header mark cache per session (only open sticky disclosures insert).
const STICKY_KEPT: usize = 128;
const STICKY_MAX: usize = 2 * STICKY_KEPT;

thread_local! {
    static CURRENT_MARKS: RefCell<Option<Rc<Marks>>> = const { RefCell::new(None) };
}

/// Restores the previously building timeline's [`Marks`] on drop.
pub(crate) struct CurrentGuard(Option<Rc<Marks>>);

impl Drop for CurrentGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        CURRENT_MARKS.with(|slot| *slot.borrow_mut() = prev);
    }
}

/// Scopes `marks` as the currently building timeline's [`Marks`] so nested disclosures bind to
/// the displayed session rather than `active_session_id()`.
pub(crate) fn enter(marks: Rc<Marks>) -> CurrentGuard {
    let prev = CURRENT_MARKS.with(|slot| slot.borrow_mut().replace(marks));
    CurrentGuard(prev)
}

/// Tracks a sticky disclosure header on the currently building timeline's [`Marks`], if any.
pub(crate) fn track_sticky_header(header_key: &str, inset: f32, header: El) -> (Option<El>, El) {
    let marks = CURRENT_MARKS.with(|slot| slot.borrow().clone());
    match marks {
        Some(m) => {
            let (anchor, tracked) = m.sticky_header(header_key, inset, header);
            (Some(anchor), tracked)
        }
        None => (None, header),
    }
}

/// Drawn rects of a sticky disclosure header and its non-sticky in-flow anchor (at the header's
/// natural top), plus its `sticky_top` inset.
const GROUP_CAP_MAX: f32 = 64.0;

struct StickyMark {
    id: u64,
    contact: Option<Rc<GroupContact>>,
    anchor: Live<[f32; 4]>,
    header: Live<[f32; 4]>,
    inset: Cell<f32>,
    touched: u64,
}

/// Only the sticky trigger rounds the corner; its list rides the original fold.
pub(super) struct GroupContact {
    id: u64,
    rising: Cell<Option<f32>>,
    shift: Live<[f32; 2]>,
    cap: Live<f32>,
}

impl GroupContact {
    fn sample(&self, y: f32, top: f32) {
        let Some(prev) = self.rising.get() else { return };
        // We see the previous presentation. Round the hard sticky
        // corner over two strides either side of contact.
        let stride = (prev - y).clamp(0.0, 40.0);
        let distance = (y - top - stride).abs();
        let radius = 2.0 * stride;
        let lift = if distance < radius {
            let d = radius - distance;
            (d * d / (4.0 * radius)).min(GROUP_CAP_MAX)
        } else {
            0.0
        };
        self.rising.set(Some(y));
        let _ = self.shift.snap([0.0, lift]);
        let _ = self.cap.snap(lift / GROUP_CAP_MAX);
    }
}

/// Each row's drawn rect, and when it was last built or shown (`touched`).
type RowMarks = FxHashMap<String, RowMark>;

/// The step a staged tall-group rise last showed, and the rise it belongs to.
struct TailSight {
    session: String,
    group: String,
    skip: usize,
    rise: u64,
    generation: u64,
    /// First visible step below sticky chrome (preferring wholly visible over overlapping).
    step: Option<String>,
}

struct RowMark {
    id: u64,
    // Never replaced or zeroed: reading anchors always see the last presented rect.
    drawn: Live<[f32; 4]>,
    target: Live<[f32; 4]>,
    touched: u64,
    shape: Option<u64>,
}

/// One timeline's last drawn frame.
pub struct Marks {
    id: u64,
    view: Live<[f32; 4]>,
    stack: Live<[f32; 4]>,
    header_h: Cell<f32>,
    at_top: Cell<bool>,
    /// The step a staged `OpeningTail` group shows under the sticky chrome, recorded from the
    /// rows the frame actually draws, so settling holds a visible step (never the first planned
    /// key, which may sit above the header or be unmounted).
    tail_sight: RefCell<Option<TailSight>>,
    /// Bumped whenever a group's staged rise starts afresh (a new skip, deadline, or session), so a
    /// sight from an earlier rise can never settle the current one.
    tail_generation: Cell<u64>,
    /// Each row's drawn rect, and when it was last built or shown (`touched`), so the rows a
    /// virtual list still mounts above and below the viewport keep theirs.
    rows: RefCell<RowMarks>,
    /// Open sticky disclosure headers (outer and nested) paired with their natural-top anchors.
    sticky: RefCell<FxHashMap<String, StickyMark>>,
    touched: Cell<u64>,
    /// Monotonic counter bumped only when an already-seeded row mark's shape rotates. Live layout
    /// rect updates, new mark insertions, and LRU evictions deliberately do NOT bump this counter
    /// so scrolling never triggers `VirtualList::invalidate_generation()` storms; cold/restored
    /// lists still seed from `Marks::height_for` on mount.
    resting_gen: Cell<u64>,
    visible: RefCell<Vec<String>>,
    /// The scrollport's direct root facts from its last build ([`ScrollFacts`]).
    facts: Cell<ScrollFacts>,
    /// Opt-in perf probe baseline: `stack` top under `view` top on the last probed frame (`NaN`
    /// until probed), so the probe reads movement from rects the frame already wrote.
    probe_top: Cell<f32>,
}

/// Direct structural facts of a timeline scrollport, one bit each, written once per build
/// (`timeline::timeline`) and read only by the desktop's opt-in fast-scroll veto probe. They name
/// what the scrollport *has*, never whether a retained fast path would pass: capture-only
/// predicates (painted coverage, emitted instances, effects) are not observable here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollFacts(pub u16);

impl ScrollFacts {
    /// `ScrollSpec { stick_bottom: true }` on the scrollport root.
    pub const STICK_BOTTOM: u16 = 1;
    /// A configured `ScrollFade` (the bottom fade, with or without a header).
    pub const FADE: u16 = 1 << 1;
    /// The identity header: a sticky child under the viewport, with a top fade below it.
    pub const STICKY_HEADER: u16 = 1 << 2;
    /// An `on_scroll_offset` observer on the scrollport root (paging and message nav).
    pub const ROOT_OBSERVER: u16 = 1 << 3;
    /// An `on_visible_rows` observer on the row stack.
    pub const ROWS_OBSERVER: u16 = 1 << 4;
    /// The row stack is built eagerly (`EAGER_ROWS`), not as a virtual list.
    pub const EAGER_LIST: u16 = 1 << 5;
    /// No row list at all (loading, or a partial output preview).
    pub const NO_LIST: u16 = 1 << 6;
    /// A nested scroller inside the scrollport (the partial output preview).
    pub const NESTED_SCROLLER: u16 = 1 << 7;
    /// Older messages still to land above (the `above` spacer is mounted).
    pub const MORE_ABOVE: u16 = 1 << 8;
    /// Stationary session identity header sits over the timeline's top (wide mode, `top > 0.0`).
    pub const IDENTITY_HEADER: u16 = 1 << 9;
    /// `STICK_BOTTOM` is certified by `rune#6503` threshold bounds when detached from bottom.
    pub const CERTIFIED_STICK_BOTTOM: u16 = 1 << 10;
    /// `ROWS_OBSERVER` (`on_visible_rows`) returns `false` and is certified quiet by `rune#6503`.
    pub const CERTIFIED_ROWS_OBSERVER: u16 = 1 << 11;
    /// The timeline mask protects a floating pill lane above the composer.
    pub const ACTIVITY_LANE: u16 = 1 << 12;
    /// Set on every build, so an unbuilt scrollport is never read as "no blockers".
    pub const BUILT: u16 = 1 << 15;

    /// Structural facts of `timeline::timeline` / `timeline::timeline_with_top`'s scrollport:
    /// truthfully records every installed feature (`STICK_BOTTOM`, `ROWS_OBSERVER`,
    /// `IDENTITY_HEADER` vs legacy `STICKY_HEADER`) alongside `rune#6503` certification bits so
    /// `timeline_veto` separates installed-and-certified features from remaining blockers.
    pub fn timeline(
        header: bool,
        sticky_header: bool,
        list: Option<bool>,
        nested: bool,
        more_above: bool,
    ) -> Self {
        let flag = |on: bool, bit: u16| if on { bit } else { 0 };
        Self(
            Self::BUILT
                | Self::STICK_BOTTOM
                | Self::CERTIFIED_STICK_BOTTOM
                | flag(header && !sticky_header, Self::IDENTITY_HEADER)
                | flag(sticky_header, Self::STICKY_HEADER)
                | flag(list.is_some(), Self::ROWS_OBSERVER | Self::CERTIFIED_ROWS_OBSERVER)
                | flag(list == Some(true), Self::EAGER_LIST)
                | flag(list.is_none(), Self::NO_LIST)
                | flag(nested, Self::NESTED_SCROLLER)
                | flag(more_above, Self::MORE_ABOVE),
        )
    }

    #[inline]
    pub const fn has(self, bit: u16) -> bool {
        self.0 & bit != 0
    }
}

/// One opt-in probe reading of a timeline that moved inside its viewport since the last probe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollProbe {
    pub facts: ScrollFacts,
    /// Points the rows moved inside the viewport (positive: content moved down).
    pub moved: f32,
    /// The rows' bottom stands at the viewport's bottom (following the end).
    pub at_bottom: bool,
}

impl Recall {
    pub fn marks(&self, session: &str) -> Rc<Marks> {
        let mut marks = self.marks.borrow_mut();
        if let Some(existing) = marks.get(session) {
            return existing.clone();
        }
        let created = Rc::new(Marks {
            id: NEXT_MARKS_ID.fetch_add(1, Ordering::Relaxed),
            view: Live::new([0.0; 4]),
            stack: Live::new([0.0; 4]),
            header_h: Cell::new(0.0),
            at_top: Cell::new(false),
            tail_sight: RefCell::default(),
            tail_generation: Cell::new(0),
            rows: RefCell::default(),
            sticky: RefCell::default(),
            touched: Cell::new(0),
            resting_gen: Cell::new(0),
            visible: RefCell::default(),
            facts: Cell::new(ScrollFacts::default()),
            probe_top: Cell::new(f32::NAN),
        });
        marks.insert(session.to_owned(), created.clone());
        created
    }

    pub(crate) fn get(&self, session: &str) -> Option<Rc<Marks>> {
        self.marks.borrow().get(session).cloned()
    }

    /// Clears transient sticky-contact tracks and staged `tail_sight` on `session` if retained.
    pub fn clear_contacts(&self, session: &str) {
        if let Some(m) = self.get(session) { m.clear_contacts(); }
    }

    pub(crate) fn clear_closed_contacts(&self, keep: &dyn Fn(&str) -> bool) {
        for (id, m) in self.marks.borrow().iter() {
            if !keep(id) { m.clear_contacts(); }
        }
    }

    /// Row `key` and where its top stood below the viewport's top (negative when above it):
    /// the first row showing on `session`'s last drawn frame.
    pub fn place(&self, session: &str) -> Option<(String, f32)> {
        self.drawn_place(session).map(|(key, row_y, view_y)| (key, row_y - view_y))
    }

    /// The same reading place in window coordinates. When the viewport itself moves, a new
    /// viewport can put the row back at that y, not merely the same distance below its new top.
    pub fn screen_place(&self, session: &str) -> Option<(String, f32)> {
        self.drawn_place(session).map(|(key, row_y, _)| (key, row_y))
    }

    fn drawn_place(&self, session: &str) -> Option<(String, f32, f32)> {
        let marks = self.marks.borrow().get(session)?.clone();
        let [_, top, _, h] = marks.view.get();
        if h <= 0.0 { return None; }
        let rows = marks.rows.borrow();
        marks.visible.borrow().iter().find_map(|key| {
            let [_, y, _, h] = rows.get(key)?.drawn.get();
            (h > 0.0 && y + h > top + 0.5).then(|| (key.clone(), y, top))
        })
    }

    /// Current vertical scroll offset of `session`'s timeline from quiet `drawn_rect_into` rects.
    pub fn scroll_offset(&self, session: &str) -> Option<f32> {
        let marks = self.marks.borrow().get(session)?.clone();
        marks.scroll_offset()
    }

    pub fn forget(&self, session: &str) {
        self.marks.borrow_mut().remove(session);
    }

    /// The sessions with a drawn timeline.
    pub fn sessions(&self) -> Vec<String> {
        self.marks.borrow().keys().cloned().collect()
    }

    pub fn retain(&self, keep: &dyn Fn(&str) -> bool) {
        self.marks.borrow_mut().retain(|id, _| keep(id));
    }

    /// Opt-in perf probe over this window's drawn timelines: calls `moved` for each one whose
    /// rows moved inside its viewport since the last probe, and returns how many did. Reads only
    /// the rects the frame already wrote (no tree walk); skipped while the map is borrowed.
    pub fn probe_scroll(&self, moved: &mut dyn FnMut(ScrollProbe)) -> u32 {
        let Ok(marks) = self.marks.try_borrow() else {
            return 0;
        };
        let mut n = 0;
        for m in marks.values() {
            if let Some(p) = m.probe_scroll() {
                n += 1;
                moved(p);
            }
        }
        n
    }

    /// Forgets every probe baseline, so the next probe only sets them (a fresh capture interval).
    pub fn reset_scroll_probe(&self) {
        if let Ok(marks) = self.marks.try_borrow() {
            for m in marks.values() {
                m.probe_top.set(f32::NAN);
            }
        }
    }
}

impl Marks {
    pub fn view(&self, el: El) -> El {
        el.drawn_rect_into(&self.view)
    }

    /// Records the timeline growth stack's presented rect on each drawn frame.
    pub fn stack(&self, el: El) -> El {
        el.drawn_rect_into(&self.stack)
    }

    /// Does a composer launch cross any floating pills on this scrollport?
    pub(crate) fn has_activity_lane(&self) -> bool {
        self.facts.get().has(ScrollFacts::ACTIVITY_LANE)
    }

    /// Records the scrollport's direct root facts from this build ([`ScrollFacts::timeline`]).
    #[inline]
    pub fn set_scroll_facts(&self, facts: ScrollFacts) {
        self.facts.set(facts);
    }

    /// How far the rows moved inside the viewport since the last probe (at least a quarter
    /// point), updating the baseline. `None` before both rects draw and on the first probe.
    fn probe_scroll(&self) -> Option<ScrollProbe> {
        let [_, vy, _, vh] = self.view.get();
        let [_, sy, _, sh] = self.stack.get();
        if vh <= 0.0 || sh <= 0.0 {
            self.probe_top.set(f32::NAN);
            return None;
        }
        let top = sy - vy;
        let prev = self.probe_top.replace(top);
        let moved = top - prev;
        if moved.is_nan() || moved.abs() < 0.25 {
            return None;
        }
        Some(ScrollProbe {
            facts: self.facts.get(),
            moved,
            at_bottom: sy + sh <= vy + vh + 0.5,
        })
    }

    /// Records the sticky session header height (`HEADER_H` or `0.0` in narrow mode) above `stack`.
    pub fn set_header(&self, h: f32) {
        self.header_h.set(h);
    }

    /// Records whether row 0 is in the visible range (guaranteeing virtualized `before == 0`).
    pub fn set_at_top(&self, at_top: bool) {
        self.at_top.set(at_top);
    }

    /// Quiet vertical scroll offset read from the last drawn `view` and `stack` rects
    /// (`(vy + header_h - sy).max(0.0)`), or `None` before both rects draw.
    pub fn scroll_offset(&self) -> Option<f32> {
        let [_, vy, _, vh] = self.view.get();
        let [_, sy, _, sh] = self.stack.get();
        if vh <= 0.0 || sh <= 0.0 {
            return None;
        }
        Some((vy + self.header_h.get() - sy).max(0.0))
    }

    /// How far the timeline's first row is scrolled above the viewport's content top when row 0 is
    /// visible (so virtualized `before` is zero). Assumes no `"above"` spacer is mounted
    /// (`!more_above`); returns `None` once row 0 scrolls out of view or before the first draw.
    pub fn scrolled_above(&self) -> Option<f32> {
        self.at_top.get().then(|| self.scroll_offset()).flatten()
    }

    /// The timeline viewport's drawn height from the last frame, once drawn.
    pub fn viewport_height(&self) -> Option<f32> {
        let [_, _, _, vh] = self.view.get();
        (vh > 0.0).then_some(vh)
    }

    /// Whether the drawn `stack` bottom (plus `reserve` points for extra rows added ahead of the
    /// destination bubble) sits within `overscan_vp` viewports below `view`'s bottom, so newly
    /// appended tail rows mount in `commit_for` without widening `virtual_overscan`.
    pub fn tail_in_overscan(&self, overscan_vp: f32, reserve: f32) -> bool {
        let [_, vy, _, vh] = self.view.get();
        let [_, sy, _, sh] = self.stack.get();
        vh > 0.0 && sh > 0.0 && (sy + sh) + reserve <= (vy + vh) + overscan_vp * vh
    }

    /// Records that staged tall-group `group` is rising over `keys`, keeping an existing
    /// selection for the same rise. The first key is a fallback until the frame reports what shows.
    pub fn set_tail_group(&self, session: &str, group: &str, skip: usize, rise: u64, keys: &[String]) {
        if session.is_empty() || group.is_empty() || keys.is_empty() {
            return;
        }
        let mut sight = self.tail_sight.borrow_mut();
        let same = sight.as_ref().is_some_and(|s| s.session == session && s.group == group && s.skip == skip && s.rise == rise);
        if same {
            return;
        }
        let generation = self.tail_generation.get().wrapping_add(1);
        self.tail_generation.set(generation);
        *sight = Some(TailSight {
            session: session.to_owned(),
            group: group.to_owned(),
            skip,
            rise,
            generation,
            step: keys.first().cloned(),
        });
    }

    /// Records the step the last frame actually showed inside the sticky viewport (preferring the
    /// first wholly visible row below the header), clearing `step` whenever none overlap.
    pub fn set_tail_visible(&self, session: &str, group: &str, keys: &[String], visible: &rune::VisibleRows) {
        let mut sight = self.tail_sight.borrow_mut();
        let Some(sight) = sight.as_mut().filter(|s| s.session == session && s.group == group) else {
            return;
        };
        if keys.is_empty() || visible.overlapping.is_empty() {
            sight.step = None;
            return;
        }
        let last = keys.len() - 1;
        let idx = if !visible.fully_visible.is_empty() {
            visible.fully_visible.start.min(last)
        } else {
            visible.overlapping.start.min(last)
        };
        sight.step = Some(keys[idx].clone());
    }

    /// Takes the visible step recorded for `group`'s `rise` on `session`.
    pub fn take_tail_anchor(&self, session: &str, group: &str, rise: u64) -> Option<String> {
        let current = self.tail_generation.get();
        let sight = self.tail_sight.borrow_mut().take();
        sight.filter(|s| s.session == session && s.group == group && s.rise == rise && s.generation == current)?.step
    }

    /// Drops a staged rise's saved sight (a reversal, refold, forget, or settle).
    pub fn clear_tail_anchor(&self, group: &str) {
        let mut sight = self.tail_sight.borrow_mut();
        if sight.as_ref().is_some_and(|s| s.group == group) {
            *sight = None;
        }
    }

    /// Whether `group` is currently shown and spans the timeline's sticky top (its trigger has
    /// reached or passed `sticky_top` while its body still extends below that 28 pt stuck header).
    pub fn group_spans_sticky_top(&self, group: &str) -> bool {
        let [_, vy, _, vh] = self.view.get();
        if vh <= 0.0 || !self.visible.borrow().iter().any(|k| k == group) {
            return false;
        }
        let rows = self.rows.borrow();
        let Some(mark) = rows.get(group) else { return false };
        let [_, gy, _, gh] = mark.drawn.get();
        let sticky_y = vy + self.header_h.get();
        gh > 28.0 && gy <= sticky_y + 0.5 && gy + gh > sticky_y + 28.0 && sticky_y < vy + vh
    }

    /// Drawn and laid-out target `Live` handles for `key`, so a settling row can write its target
    /// and check whether `drawn` already rests there even while unshaped.
    pub fn drawn_and_target(&self, key: &str) -> Option<[Live<[f32; 4]>; 2]> {
        self.rows.borrow().get(key).map(|mark| [mark.drawn.clone(), mark.target.clone()])
    }

    /// Whether `key`'s drawn rect has reached its laid-out target: a growth track still in flight
    /// has not, so a settling handoff can acknowledge an already-resting row at once.
    pub fn at_rest(&self, key: &str) -> bool {
        let rows = self.rows.borrow();
        rows.get(key).is_some_and(|mark| {
            let [_, _, w, h] = mark.drawn.get();
            let [_, _, tw, th] = mark.target.get();
            h > 0.0 && w > 0.0 && (h - th).abs() < 0.001 && (w - tw).abs() < 0.001
        })
    }

    /// The height row `key` drew last frame, once it has drawn: live in an event handler,
    /// where a build's layout is out of reach.
    pub fn height(&self, key: &str) -> Option<f32> {
        let rows = self.rows.borrow();
        let [_, _, _, h] = rows.get(key)?.drawn.get();
        (h > 0.0).then_some(h)
    }

    /// The height sticky header `header_key` drew last frame, once it has drawn.
    pub fn header_height(&self, header_key: &str) -> Option<f32> {
        let [_, _, _, h] = self.sticky.borrow().get(header_key)?.header.get();
        (h > 0.0).then_some(h)
    }

    /// Tracks a sticky disclosure header (`header_key`, e.g. `r-*/head`, `c-*/trigger`,
    /// `tail-*/lane`, `cm-*/bar`) together with a zero-height in-flow anchor at its natural top
    /// and its exact `sticky_top(inset)` value.
    fn with_sticky_mut<R>(&self, header_key: &str, inset: Option<f32>, f: impl FnOnce(&mut StickyMark) -> R) -> R {
        let at = self.touch();
        let mut map = self.sticky.borrow_mut();
        let out = {
            let mark = map.entry(header_key.to_owned()).or_insert_with(|| StickyMark {
                id: NEXT_MARK_ID.fetch_add(1, Ordering::Relaxed),
                contact: None,
                anchor: Live::new([0.0; 4]),
                header: Live::new([0.0; 4]),
                inset: Cell::new(inset.unwrap_or(0.0)),
                touched: at,
            });
            if let Some(ins) = inset { mark.inset.set(ins); }
            mark.touched = at;
            f(mark)
        };
        if map.len() > STICKY_MAX {
            let mut whens: Vec<u64> = map.values().map(|m| m.touched).collect();
            let cut = whens.len() - STICKY_KEPT;
            let (_, oldest_kept, _) = whens.select_nth_unstable(cut);
            let oldest_kept = *oldest_kept;
            map.retain(|_, m| m.touched >= oldest_kept);
        }
        out
    }

    pub fn sticky_header(&self, header_key: &str, inset: f32, header: El) -> (El, El) {
        let (anchor_live, header_live) = self.with_sticky_mut(header_key, Some(inset), |m| (m.anchor.clone(), m.header.clone()));
        (
            rune::el().key("sticky-anchor").w_full().h(0.0).drawn_rect_into(&anchor_live),
            header.drawn_rect_into(&header_live),
        )
    }

    pub(crate) fn start_group_contact(&self, group: &str) {
        let hk = format!("{group}/trigger");
        self.with_sticky_mut(&hk, None, |m| {
            m.contact = Some(Rc::new(GroupContact {
                id: NEXT_MARK_ID.fetch_add(1, Ordering::Relaxed),
                rising: Cell::new(Some(f32::NEG_INFINITY)),
                shift: Live::new([0.0; 2]),
                cap: Live::new(0.0),
            }));
        });
    }

    pub(crate) fn sample_group_trigger(&self, group: &str) {
        let sticky = self.sticky.borrow();
        let Some(mark) = sticky.get(&format!("{group}/trigger")) else { return };
        if let Some(c) = &mark.contact {
            c.sample(mark.anchor.get()[1], self.view.get()[1] + mark.inset.get());
        }
    }

    pub(crate) fn hold_group_trigger(&self, group: &str) {
        let sticky = self.sticky.borrow();
        let Some(mark) = sticky.get(&format!("{group}/trigger")) else { return };
        let Some(c) = &mark.contact else { return };
        let top = self.view.get()[1] + mark.inset.get();
        let dy = (mark.header.get()[1] - top).clamp(0.0, GROUP_CAP_MAX);
        c.rising.set(None);
        let _ = c.shift.snap([0.0, dy]);
        let _ = c.cap.snap(dy / GROUP_CAP_MAX);
    }

    pub(crate) fn release_group_trigger(&self, group: &str) {
        let sticky = self.sticky.borrow();
        let Some(mark) = sticky.get(&format!("{group}/trigger")) else { return };
        let Some(c) = &mark.contact else { return };
        c.rising.set(None);
        let _ = c.shift.set([0.0, 0.0]);
        let _ = c.cap.set(0.0);
    }

    pub(crate) fn clear_group_contact(&self, group: &str) {
        if let Some(mark) = self.sticky.borrow_mut().get_mut(&format!("{group}/trigger")) {
            mark.contact = None;
        }
    }

    fn clear_contacts(&self) {
        *self.tail_sight.borrow_mut() = None;
        self.tail_generation.set(self.tail_generation.get().wrapping_add(1));
        for mark in self.sticky.borrow_mut().values_mut() {
            mark.contact = None;
        }
    }

    pub(crate) fn group_header_stamp(&self, group: &str, mounted: bool) -> (u64, u64) {
        if !mounted { return (0, 0); }
        let hk = format!("{group}/trigger");
        self.with_sticky_mut(&hk, None, |m| (m.id, m.contact.as_ref().map_or(0, |c| c.id)))
    }

    pub(crate) fn group_header(&self, key: &str, inset: f32, header: El, bg: rune::Color, spring: Option<rune::Spring>) -> (El, El) {
        let (anchor, header) = self.sticky_header(key, inset, header);
        let Some(c) = self.sticky.borrow().get(key).and_then(|m| m.contact.clone()) else {
            return (anchor, header);
        };
        let cap = rune::el()
            .key("top-cap")
            .inert()
            .a11y_hidden()
            .pin(Some(0.0), Some(-GROUP_CAP_MAX), Some(0.0), None)
            .h(GROUP_CAP_MAX)
            .origin(0.5, 1.0)
            .fill(bg);
        let (cap, header) = match spring {
            Some(sp) => (cap.live_h_frac(c.cap.smooth(sp)), header.live_offset(c.shift.smooth(sp))),
            None => (cap.live_h_frac(&c.cap), header.live_offset(&c.shift)),
        };
        (anchor, header.child(cap))
    }

    /// Only a header pushed down from above its inset is stuck. An easing
    /// offset below the line alone doesn't warrant a scroll keep.
    pub fn is_header_stuck(&self, header_key: &str) -> bool {
        let [_, vy, _, vh] = self.view.get();
        if vh <= 0.0 {
            return false;
        }
        let sticky = self.sticky.borrow();
        let Some(mark) = sticky.get(header_key) else {
            return false;
        };
        let [_, ay, aw, _] = mark.anchor.get();
        let [_, hy, _, hh] = mark.header.get();
        if aw <= 0.0 || hh <= 0.0 {
            return false;
        }
        let clamp_top = vy + mark.inset.get();
        ay < clamp_top - 0.5 && hy - ay > 0.5
    }

    pub fn row(&self, key: &str, el: El) -> El {
        self.row_shaped(key, el, None)
    }

    /// Only resting geometry seeds a remounted list. Layout is the target; paint can
    /// still be halfway through a growth/fold spring even after streaming ends.
    pub fn height_for(&self, key: &str, shape: impl FnOnce() -> Option<u64>) -> Option<f32> {
        let rows = self.rows.borrow();
        let mark = rows.get(key)?;
        let stamp = mark.shape?;
        let [_, _, w, h] = mark.drawn.get();
        let [_, _, tw, th] = mark.target.get();
        if h <= 0.0 || (h - th).abs() >= 0.001 || (w - tw).abs() >= 0.001 { return None; }
        // A long transcript asks about every row. Fingerprint only the bounded set
        // that actually has a resting measurement, never all its unseen prose.
        (stamp == shape()?).then_some(h)
    }

    /// Ensures a `RowMark` exists for `key`, bumps its LRU touch, rotates `shape` (clearing
    /// `target` when changed), and returns the mark's unique identity so memoized rows rebind if
    /// evicted and recreated.
    pub fn prepare_row(&self, key: &str, shape: Option<u64>) -> u64 {
        let at = self.touch();
        let mut rows = self.rows.borrow_mut();
        if let Some(mark) = rows.get_mut(key) {
            mark.touched = at;
            if mark.shape != shape {
                let had_seed = mark.shape.is_some();
                mark.target.set([0.0; 4]);
                mark.shape = shape;
                if had_seed {
                    self.bump_resting();
                }
            }
            return mark.id;
        }
        let id = NEXT_MARK_ID.fetch_add(1, Ordering::Relaxed);
        rows.insert(key.to_owned(), RowMark {
            id,
            drawn: Live::new([0.0; 4]),
            target: Live::new([0.0; 4]),
            touched: at,
            shape,
        });
        id
    }

    /// Unique identity and shape-rotation generation for this session's `Marks` (decoupled from
    /// live layout rect updates, new mark insertions, and LRU evictions during scrolling).
    #[inline]
    pub fn resting_stamp(&self) -> (u64, u64) {
        (self.id, self.resting_gen.get())
    }

    #[inline]
    fn bump_resting(&self) {
        self.resting_gen.set(self.resting_gen.get().wrapping_add(1));
    }

    /// Attaches `drawn_rect_into` (and `on_layout_any` when `shaped`) for a mark prepared via
    /// [`Self::prepare_row`], allowing callers to run this inside a `rune::memo` closure.
    pub fn attach_row(&self, key: &str, el: El, shaped: bool) -> El {
        let rows = self.rows.borrow();
        let Some(mark) = rows.get(key) else { return el };
        let el = el.drawn_rect_into(&mark.drawn);
        if !shaped { return el; }
        let target = mark.target.clone();
        el.on_layout_any(move |rect, tx| {
            target.set(rect);
            tx.live_only();
        })
    }

    /// Last-drawn geometry and reusable layout measurements have different lifetimes.
    /// Rotating a shape invalidates only the seed, never the reading anchor.
    pub fn row_shaped(&self, key: &str, el: El, shape: Option<u64>) -> El {
        let _ = self.prepare_row(key, shape);
        self.attach_row(key, el, shape.is_some())
    }

    fn touch(&self) -> u64 {
        let at = self.touched.get() + 1;
        self.touched.set(at);
        at
    }

    /// The keys of the rows the last drawn frame showed.
    pub fn visible(&self) -> Vec<String> {
        self.visible.borrow().clone()
    }

    /// The rows the frame shows, `keys`, in order. The same rows as last time copy nothing.
    pub fn shown<'a>(&self, keys: impl Iterator<Item = &'a str> + Clone) {
        let mut visible = self.visible.borrow_mut();
        if visible.iter().map(String::as_str).eq(keys.clone()) {
            return;
        }
        visible.clear();
        visible.extend(keys.map(str::to_owned));
        let at = self.touch();
        let mut rows = self.rows.borrow_mut();
        for key in visible.iter() {
            if let Some(mark) = rows.get_mut(key) { mark.touched = at; }
        }
        // A long session lets go of the rows it drew longest ago, never one showing or one
        // mounted since: the newest `ROWS_KEPT` stay, so scrolling into overscan still reads them.
        if rows.len() > ROWS_MAX {
            let mut whens: Vec<u64> = rows.values().map(|mark| mark.touched).collect();
            let cut = whens.len() - ROWS_KEPT;
            let (_, oldest_kept, _) = whens.select_nth_unstable(cut);
            let oldest_kept = *oldest_kept;
            rows.retain(|_, mark| mark.touched >= oldest_kept);
        }
    }
}
