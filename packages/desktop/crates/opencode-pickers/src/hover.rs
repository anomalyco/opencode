//! When the lit model's flyout opens beside its row, as in Desktop's model dialog
//! (`select-dialog.tsx:723-1068`): [`machine`] is Desktop's `select-dialog-machine.ts`, and this
//! module feeds it the pointer, the wheel, the keys and its timers. Every model has a flyout: its
//! efforts, or Default alone.
//!
//! - The first flyout waits 100 ms of the pointer on a row; while one is open, and for 300 ms
//!   after the pointer leaves it, the next opens at once.
//! - A safe triangle, from the pointer's last point on the flyout's row to the flyout's near
//!   corners, keeps the flyout while the pointer crosses other rows on its way in. Resting on a
//!   row inside it for 300 ms hands over to that row, as on macOS.
//! - A wheel scroll lights the row it brings under the pointer and moves the flyout beside it.
//! - The keys drive it too: the flyout opens beside the row the dialog opens on, and follows the
//!   highlight as the arrow keys and typing move it; rows they scroll under a still pointer leave
//!   the highlight where the keys put it.
//! - A new query starts the list from the top; results that land later for the same query bring
//!   the lit row back into view unless it's the first (`search-list.tsx:189-207`).

pub mod machine;

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};

use opencode_ui::virtual_key::with_prefixed_key;
use rune::machine::Attempt;
use rune::{El, PointerEvent, ScrollPos, ScrollSource, Tx, WakeKey};
use rustc_hash::FxHasher;

use super::{Item, Kind, PickerHost};
use machine::{Effect, Event, Onto, Point, Rect, State, Timer};

/// Settle delay after the last scroll tick before committing hover-driven row/flyout updates.
const SCROLL_HOVER_SETTLE_SECS: f64 = 0.14;
const SCROLL_HOVER_WAKE_KEY: WakeKey = WakeKey::new(0x7069_636b_6572_7363);
/// Unique even ASCII `WakeKey` (`b"pkr_hov0"`, LSB `0`) for flyout open/aim/warm hover timers.
const HOVER_WAIT_WAKE_KEY: WakeKey = WakeKey::new(0x706b_725f_686f_7630);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum PendingScrollRow {
    #[default]
    Unchanged,
    Row(String),
    Left,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum ScrollPhase {
    #[default]
    Idle,
    Scrolling {
        until: f64,
        pending: PendingScrollRow,
        wheeled: bool,
    },
}

#[derive(Clone, Debug, Default)]
struct ScrollGate {
    last_offset: Option<[f32; 2]>,
    phase: ScrollPhase,
}

/// The machine's one timer (Desktop's `timer`): `Schedule` replaces it and `Cancel` clears it.
/// It's due at `at` on the window's clock (`Tx::clock`), and the poll fires it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Wait {
    #[default]
    Idle,
    Due { kind: Timer, attempt: Attempt, at: f64 },
}

/// The pointer (Desktop's `pointer`): `Moved` in this frame's input, else `Still`. A row coming
/// under a still pointer is the list scrolling (Desktop's `scroll` listener and `follow`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Pointer {
    #[default]
    Unknown,
    Moved(Point),
    Still(Point),
}

impl Pointer {
    fn point(self) -> Option<Point> {
        match self {
            Pointer::Unknown => None,
            Pointer::Moved(p) | Pointer::Still(p) => Some(p),
        }
    }
}

type RowsHash = RefCell<Option<(Weak<[Item]>, u64)>>;

#[derive(Clone, Debug, Default)]
pub struct Hover {
    state: State,
    wait: Wait,
    pointer: Cell<Pointer>,
    /// The pointer's last point on a row: a row's move at the same point is rows moving under a
    /// still pointer, which Desktop's row skips (`movementX === 0 && movementY === 0`).
    row_at: Cell<Option<Point>>,
    /// The arrow keys have moved through the results since the query last changed.
    pub navigated: bool,
    /// Keeps `poll_ops` from reopening the flyout on query or row refreshes after an explicit
    /// keyboard exit from `#effort-flyout` (`Escape`, `Left`, typing, or IME commit) until
    /// selection moves, the pointer hovers/scrolls, or the flyout is explicitly reopened.
    suppressed: bool,
    /// The query and the rows the list last revealed its highlight for.
    revealed: Option<(String, u64)>,
    /// Cached `FxHasher` digest of the last [`super::PickerItems`] slice keyed by a [`Weak`]
    /// allocation handle so steady-state polls skip re-hashing without ABA pointer reuse or
    /// bumping `Tracked` state.
    rows_hash: RowsHash,
    /// Where the list and the flyout draw, in window points ([`El::on_drawn_layout_tx`]): the
    /// flyout flips beside its row where it doesn't fit, which layout doesn't know.
    list: Cell<Option<Rect>>,
    flyout: Cell<Option<Rect>>,
    /// The flyout's option under the pointer, by the model whose flyout it is.
    lit: Option<(String, String)>,
    /// Active IME preedit text received while `#effort-flyout` holds focus (Rune's
    /// `sync_input_focus` calls `cancel_composition()` on any unfocused bound `TextEdit`, and
    /// moving focus mid-composition triggers a host IME reset).
    ime_preedit: Option<String>,
    /// Untracked scroll-activity gate keeping row-enter/move hover suppression alive through
    /// native scroll ownership and trackpad momentum.
    scroll: Rc<RefCell<ScrollGate>>,
}

impl Hover {
    pub(super) fn option(&self) -> Option<usize> {
        match self.state { State::Keyed { option, .. } => option, _ => None }
    }
    /// Drops keyboard option selection inside the flyout without changing focus (used when focus
    /// leaves `#effort-flyout` via Tab or a pointer click elsewhere in the dialog).
    pub(super) fn clear_option(&mut self) {
        if let State::Keyed { option, .. } = &mut self.state {
            *option = None;
        }
    }
    /// Suppresses automatic `poll_ops` reopen until selection moves, the pointer hovers/scrolls,
    /// or the flyout is explicitly reopened (called after keyboard exit from `#effort-flyout`).
    pub(crate) fn suppress_reopen(&mut self) {
        self.suppressed = true;
    }
    /// Active IME preedit text held while `#effort-flyout` owns the input method.
    pub(crate) fn ime_preedit(&self) -> Option<&str> {
        self.ime_preedit.as_deref()
    }
    /// Whether `#effort-flyout` is currently tracking an open IME composition.
    pub(crate) fn is_composing(&self) -> bool {
        self.ime_preedit.is_some()
    }
    /// Replaces the active `#effort-flyout` IME preedit, clearing it when `text` is empty.
    pub(crate) fn set_ime_preedit(&mut self, text: &str) {
        if text.is_empty() {
            self.ime_preedit = None;
            return;
        }
        match &mut self.ime_preedit {
            Some(slot) => {
                slot.clear();
                slot.push_str(text);
            }
            None => self.ime_preedit = Some(text.to_owned()),
        }
    }
    /// As the list opens: the highlight is the keys' until the pointer moves.
    pub fn fresh() -> Hover {
        Hover::default()
    }

    /// The model whose flyout shows (`selectFlyoutOpenId`).
    pub fn flyout_model(&self) -> Option<&str> {
        machine::flyout_id(&self.state)
    }

    /// The flyout's option under the pointer.
    pub fn lit(&self) -> Option<&str> {
        self.lit.as_ref().filter(|(model, _)| self.flyout_model() == Some(model)).map(|(_, option)| option.as_str())
    }

    fn timer_due(&mut self, now: f64, tx: &mut Tx) -> Option<(Timer, Attempt)> {
        let Wait::Due { kind, attempt, at } = self.wait else { return None };
        if now + 1e-6 < at {
            tx.wake_at_key(HOVER_WAIT_WAKE_KEY, at);
            return None;
        }
        self.wait = Wait::Idle;
        if now < at {
            tx.cancel_wake(HOVER_WAIT_WAKE_KEY);
        }
        Some((kind, attempt))
    }

    fn clear_scroll(&self, tx: &mut Tx) {
        let mut g = self.scroll.borrow_mut();
        if !matches!(g.phase, ScrollPhase::Idle) {
            g.phase = ScrollPhase::Idle;
            tx.cancel_wake(SCROLL_HOVER_WAKE_KEY);
        }
    }
}

fn hash_items(items: &Rc<[Item]>, cache: &RowsHash) -> u64 {
    if let Some((prev, hash)) = cache.borrow().as_ref()
        && prev.upgrade().is_some_and(|live| Rc::ptr_eq(&live, items))
    {
        return *hash;
    }
    let mut hasher = FxHasher::default();
    for item in items.iter() {
        item.key.hash(&mut hasher);
    }
    let hash = hasher.finish();
    *cache.borrow_mut() = Some((Rc::downgrade(items), hash));
    hash
}

fn is_option_path(path: &str) -> bool {
    path.split('/').any(|seg| seg.starts_with("option-"))
}

mod ops {
    use rune::Tx;

    use super::super::{PickerHost, PickerItems, Pickers};
    use super::{Onto, Point, is_option_path};

    /// Dyn-compatible host boundary for non-`El` hover helpers in this module.
    ///
    /// Kept inside a private submodule so generic `El` builders in `super` do not hit method
    /// ambiguity with [`PickerHost`].
    pub(super) trait HoverOps: 'static {
        fn pickers(&self) -> &Pickers;
        fn pickers_mut(&mut self) -> &mut Pickers;
        fn picker_active(&self) -> Option<String>;
        fn picker_items(&self) -> PickerItems;
        fn probe_onto(&self, over_flyout: bool, at: Point, tx: &mut Tx, then: fn(&mut dyn HoverOps, Onto, Point, &mut Tx));
    }

    const _: Option<&dyn HoverOps> = None;

    impl<S: PickerHost> HoverOps for S {
        fn pickers(&self) -> &Pickers { <S as PickerHost>::pickers(self) }
        fn pickers_mut(&mut self) -> &mut Pickers { <S as PickerHost>::pickers_mut(self) }
        fn picker_active(&self) -> Option<String> { <S as PickerHost>::picker_active(self) }
        fn picker_items(&self) -> PickerItems { <S as PickerHost>::picker_items(self) }
        fn probe_onto(&self, over_flyout: bool, at: Point, tx: &mut Tx, then: fn(&mut dyn HoverOps, Onto, Point, &mut Tx)) {
            if over_flyout {
                tx.element_at_in("effort-flyout", at[0], at[1], move |s: &mut S, _, tx: &mut Tx| then(s, Onto::Flyout, at, tx));
            } else {
                tx.element_at_in("picker-scroll", at[0], at[1], move |s: &mut S, picked, tx: &mut Tx| {
                    let hit = if picked.is_some_and(|p| is_option_path(p.path())) { Onto::Row } else { Onto::Outside };
                    then(s, hit, at, tx);
                });
            }
        }
    }
}

/// What the pointer at `at` is over, as Desktop's `relatedTarget` and `event.target` say: the
/// flyout, a model row (`[data-slot="search-list-row"]`) rather than a header or the list's
/// padding, or anything else. `then` hears it after the handler.
fn onto(s: &dyn ops::HoverOps, at: Point, tx: &mut Tx, then: fn(&mut dyn ops::HoverOps, Onto, Point, &mut Tx)) {
    let over_flyout = s.pickers().hover.flyout.get().is_some_and(|f| at[0] >= f[0] && at[0] <= f[0] + f[2] && at[1] >= f[1] && at[1] <= f[1] + f[3]);
    s.probe_onto(over_flyout, at, tx, then);
}

fn finish_row_left(s: &mut dyn ops::HoverOps, onto: Onto, point: Point, tx: &mut Tx) {
    let flyout = s.pickers().hover.flyout.get();
    flyout_event_ops(s, Event::RowLeft { onto, point, flyout }, tx);
}

fn finish_pointer_moved(s: &mut dyn ops::HoverOps, onto: Onto, at: Point, tx: &mut Tx) {
    if onto == Onto::Outside {
        let flyout = s.pickers().hover.flyout.get();
        flyout_event_ops(s, Event::PointerOutside { point: at, flyout }, tx);
    } else {
        tx.live_only();
    }
}

#[inline(never)]
fn flyout_event_ops(s: &mut dyn ops::HoverOps, event: Event<'_>, tx: &mut Tx) {
    if matches!(event, Event::Keyboard { .. } | Event::Highlight { .. } | Event::Dismissed) {
        s.pickers().hover.clear_scroll(tx);
    }
    if s.pickers().hover.suppressed
        && matches!(
            event,
            Event::Highlight { .. }
                | Event::Keyboard { id: Some(_) }
                | Event::RowMoved { .. }
                | Event::Wheel
                | Event::Scrolled { target: Some(_) }
                | Event::FlyoutEntered
        )
    {
        s.pickers_mut().hover.suppressed = false;
    }
    let before = s.pickers().hover.flyout_model().map(str::to_owned);
    let before_option = s.pickers().hover.option();
    let effects = machine::step(&mut s.pickers_mut().hover.state, event);
    for effect in effects {
        match effect {
            Effect::Activate(id) => {
                tx.instant();
                opencode_ui::popover::jump_highlight();
                s.pickers_mut().point(id);
            }
            Effect::Schedule { kind, attempt, delay } => {
                let at = tx.clock() + delay;
                s.pickers_mut().hover.wait = Wait::Due { kind, attempt, at };
                tx.wake_at_key(HOVER_WAIT_WAKE_KEY, at);
            }
            Effect::Cancel => {
                if !matches!(s.pickers().hover.wait, Wait::Idle) {
                    tx.cancel_wake(HOVER_WAIT_WAKE_KEY);
                    s.pickers_mut().hover.wait = Wait::Idle;
                }
            }
        }
    }
    let after_option = s.pickers().hover.option();
    if before_option.is_none() && after_option.is_some() {
        let enter = {
            let pk = s.pickers();
            pk.open() == Some(Kind::Model)
                && pk.hover.flyout_model().is_some_and(|id| {
                    pk.catalog.models.find_first_key(id).is_some()
                        && s.picker_items().iter().any(|it| it.key == id)
                })
        };
        if enter {
            s.pickers_mut().search.focused = false;
            tx.focus("effort-flyout", false);
        }
    } else if before_option.is_some()
        && after_option.is_none()
        && s.pickers().open() == Some(Kind::Model)
        && matches!(tx.focused(), None | Some("effort-flyout" | "picker-search"))
    {
        s.pickers_mut().search.focused = true;
        tx.focus("picker-search", false);
    }
    if s.pickers().hover.flyout_model() != before.as_deref() {
        tx.instant();
    }
}

#[inline(never)]
fn model_row_moved_ops(s: &mut dyn ops::HoverOps, key: &str, at: Point, tx: &mut Tx) {
    let flyout = {
        let h = &s.pickers().hover;
        if h.row_at.get() == Some(at) {
            tx.live_only();
            return;
        }
        h.row_at.set(Some(at));
        let now = tx.clock();
        let deferred = {
            let mut g = h.scroll.borrow_mut();
            match &mut g.phase {
                ScrollPhase::Idle => None,
                ScrollPhase::Scrolling { until, .. } if now + 1e-6 >= *until => {
                    g.phase = ScrollPhase::Idle;
                    None
                }
                ScrollPhase::Scrolling { until, pending, .. } => {
                    *pending = PendingScrollRow::Row(key.to_owned());
                    *until = (*until).max(now + SCROLL_HOVER_SETTLE_SECS);
                    Some(*until)
                }
            }
        };
        if let Some(wake_at) = deferred {
            tx.wake_at_key(SCROLL_HOVER_WAKE_KEY, wake_at);
            tx.live_only();
            return;
        }
        h.flyout.get()
    };
    let active = s.picker_active();
    flyout_event_ops(s, Event::RowMoved { id: key, active: active.as_deref(), point: at, flyout }, tx);
}

#[inline(never)]
fn model_row_hovered_ops(s: &mut dyn ops::HoverOps, key: &str, inside: bool, tx: &mut Tx) {
    let now = tx.clock();
    let deferred = {
        let mut g = s.pickers().hover.scroll.borrow_mut();
        match &mut g.phase {
            ScrollPhase::Idle => None,
            ScrollPhase::Scrolling { until, .. } if now + 1e-6 >= *until => {
                g.phase = ScrollPhase::Idle;
                None
            }
            ScrollPhase::Scrolling { until, pending, .. } => {
                if inside {
                    *pending = PendingScrollRow::Row(key.to_owned());
                } else if matches!(pending, PendingScrollRow::Unchanged)
                    || matches!(pending, PendingScrollRow::Row(cur) if cur == key)
                {
                    *pending = PendingScrollRow::Left;
                }
                *until = (*until).max(now + SCROLL_HOVER_SETTLE_SECS);
                Some(*until)
            }
        }
    };
    if let Some(wake_at) = deferred {
        tx.wake_at_key(SCROLL_HOVER_WAKE_KEY, wake_at);
        tx.live_only();
        return;
    }
    let pointer = s.pickers().hover.pointer.get();
    if inside {
        if let Pointer::Still(point) = pointer
            && machine::follows_pointer(&s.pickers().hover.state)
        {
            tx.instant();
            opencode_ui::popover::jump_highlight();
            flyout_event_ops(s, Event::Scrolled { target: Some((key, point)) }, tx);
        } else {
            tx.live_only();
        }
        return;
    }
    let Some(point) = pointer.point() else {
        tx.live_only();
        return;
    };
    enum Leave { None, Opening, Probe }
    let leave = match &s.pickers().hover.state {
        // Rune hears a row's move before the last row's leave, so an opening that has moved
        // on to the next row is that row's.
        State::Opening { id, .. } if id == key => Leave::Opening,
        State::Open { .. } | State::Aiming { .. } => Leave::Probe,
        _ => Leave::None,
    };
    match leave {
        Leave::Opening => {
            let flyout = s.pickers().hover.flyout.get();
            flyout_event_ops(s, Event::RowLeft { onto: Onto::Outside, point, flyout }, tx);
        }
        Leave::Probe => onto(s, point, tx, finish_row_left),
        Leave::None => tx.live_only(),
    }
}

#[inline(never)]
fn model_list_wheeled_ops(h: &Hover, tx: &mut Tx) {
    let next_until = tx.clock() + SCROLL_HOVER_SETTLE_SECS;
    let wake_at = {
        let mut g = h.scroll.borrow_mut();
        match &mut g.phase {
            ScrollPhase::Idle => {
                g.phase = ScrollPhase::Scrolling {
                    until: next_until,
                    pending: PendingScrollRow::Unchanged,
                    wheeled: true,
                };
                next_until
            }
            ScrollPhase::Scrolling { until, wheeled, .. } => {
                *until = (*until).max(next_until);
                *wheeled = true;
                *until
            }
        }
    };
    tx.wake_at_key(SCROLL_HOVER_WAKE_KEY, wake_at);
}

#[inline(never)]
fn model_keyed_ops(s: &mut dyn ops::HoverOps, tx: &mut Tx) {
    let id = s.picker_active();
    flyout_event_ops(s, Event::Keyboard { id: id.as_deref() }, tx);
}

#[inline(never)]
fn model_pointer_moved_ops(s: &mut dyn ops::HoverOps, at: Point, tx: &mut Tx) {
    let has_flyout = {
        let h = &s.pickers().hover;
        if h.pointer.get().point() != Some(at) {
            h.pointer.set(Pointer::Moved(at));
        }
        h.flyout_model().is_some()
    };
    if !has_flyout {
        tx.live_only();
        return;
    }
    onto(s, at, tx, finish_pointer_moved);
}

#[inline(never)]
fn pin_effort_flyout_ops(s: &mut dyn ops::HoverOps, key: &str, tx: &mut Tx) {
    if s.pickers().hover.flyout_model() == Some(key) {
        return flyout_event_ops(s, Event::Dismissed, tx);
    }
    let point = s.pickers().hover.pointer.get().point().unwrap_or_default();
    flyout_event_ops(s, Event::Scrolled { target: Some((key, point)) }, tx);
}

/// The model list's pointer, wheel and keys, for any [`PickerHost`].
pub trait ModelHover: PickerHost + Sized + 'static {
    /// Runs `event` through the flyout's machine and its effects (`runFlyoutEffect`).
    #[inline]
    fn flyout_event(&mut self, event: Event<'_>, tx: &mut Tx) { flyout_event_ops(self, event, tx); }

    /// The pointer moved on the model row `key` (Desktop's row `onMouseMove`).
    #[inline]
    fn model_row_moved(&mut self, key: &str, at: Point, tx: &mut Tx) { model_row_moved_ops(self, key, at, tx); }

    /// The pointer came onto (`inside`) or left the model row `key`. Onto it under a still
    /// pointer, the list scrolled it there (Desktop's `follow`); off it, the row the pointer
    /// enters, the flyout or anything else decides (Desktop's row `onMouseLeave`).
    #[inline]
    fn model_row_hovered(&mut self, key: &str, inside: bool, tx: &mut Tx) { model_row_hovered_ops(self, key, inside, tx); }

    /// A wheel scroll over the list: defers hover-driven activation until scrolling settles.
    #[inline]
    fn model_list_wheeled(&mut self, tx: &mut Tx) { model_list_wheeled_ops(&self.pickers().hover, tx); }

    /// The arrow keys moved the highlight, the query changed, a favorite was toggled or an
    /// effort staged from the keyboard: the flyout shows beside the highlighted row, if any.
    #[inline]
    fn model_list_keyed(&mut self) { self.model_keyed(&mut Tx::default()); }

    /// [`ModelHover::model_list_keyed`] in a handler that commits what it changes.
    #[inline]
    fn model_keyed(&mut self, tx: &mut Tx) { model_keyed_ops(self, tx); }

    /// The flyout's row moved or went without the pointer: it closes, and nothing opens at once.
    #[inline]
    fn model_flyout_dismissed(&mut self, tx: &mut Tx) { flyout_event_ops(self, Event::Dismissed, tx); }

    /// The pointer anywhere in the window (Desktop's document `pointermove`): off the rows and
    /// the flyout, leaving the triangle closes the flyout.
    #[inline]
    fn model_pointer_moved(&mut self, at: Point, tx: &mut Tx) { model_pointer_moved_ops(self, at, tx); }

    /// Opens the model `key`'s flyout beside its row at once, or closes it when it's open (the
    /// storybook's O; Desktop's flyout opens only on hover).
    #[inline]
    fn pin_effort_flyout(&mut self, key: &str, tx: &mut Tx) { pin_effort_flyout_ops(self, key, tx); }
}

impl<S: PickerHost + 'static> ModelHover for S {}

#[inline(never)]
fn poll_ops(s: &mut dyn ops::HoverOps, now: f64, tx: &mut Tx) -> bool {
    if s.pickers().open() != Some(Kind::Model) {
        return false;
    }
    // What the pointer did, it did in the input before this frame.
    let h = &s.pickers().hover;
    if let Pointer::Moved(p) = h.pointer.get() {
        h.pointer.set(Pointer::Still(p));
    }
    let items = s.picker_items();
    let (rows, fresh, changed) = {
        let pk = s.pickers();
        let query = pk.search.text.as_str();
        let rows = hash_items(items.as_rc(), &pk.hover.rows_hash);
        let revealed = pk.hover.revealed.as_ref();
        let fresh = revealed.is_none_or(|(q, _)| q.as_str() != query);
        let changed = revealed.is_some_and(|(q, r)| q.as_str() == query && *r != rows);
        (rows, fresh, changed)
    };
    if fresh {
        // A new query starts from its first row at the top, the flyout beside it
        // (`search-list.tsx:132-140`, `select-dialog.tsx:689-692`); so does the dialog opening.
        // Stay closed after an explicit keyboard exit from `#effort-flyout` until selection moves
        // or the pointer hovers/scrolls.
        if !s.pickers().hover.suppressed {
            model_keyed_ops(s, tx);
        }
        s.pickers_mut().hover.navigated = false;
        tx.scroll_to_y("picker-scroll", 0.0);
    } else if changed {
        // Results that land later for the same query bring the lit row back into view, unless
        // it's the first, which shows from the top. A row the pointer lit leaves the list where
        // it is (`search-list.tsx`: `pointed === key`, opencode#65649): the flyout's Unfavorite
        // moves its row to its group, and the list does not follow it.
        let active = s.picker_active();
        let pointed = active.as_deref().is_some_and(|a| s.pickers().active.pointed(a));
        match active.filter(|a| items.first().is_some_and(|i| i.key != *a)) {
            _ if pointed => {}
            Some(key) => with_prefixed_key("option-", &key, |k| tx.scroll_into_view_in("picker-scroll", k)),
            None => tx.scroll_to_y("picker-scroll", 0.0),
        }
        // The keys' flyout follows the highlight onto the rows that landed (`onActive`).
        if !s.pickers().hover.suppressed && machine::keyboard_driven(&s.pickers().hover.state) {
            model_keyed_ops(s, tx);
        }
    }
    if fresh {
        let query = s.pickers().search.text.clone();
        s.pickers_mut().hover.revealed = Some((query, rows));
    } else if changed
        && let Some((_, r)) = &mut s.pickers_mut().hover.revealed
    {
        *r = rows;
    }
    // The flyout's row left the results, such as when the models change.
    if let Some(model) = s.pickers().hover.flyout_model()
        && !items.iter().any(|i| i.key == model)
    {
        flyout_event_ops(s, Event::Dismissed, tx);
    }
    enum ScrollTick {
        Idle,
        Wait(f64),
        Settle { pending: PendingScrollRow, wheeled: bool },
    }
    let scroll_tick = {
        let mut g = s.pickers().hover.scroll.borrow_mut();
        match &g.phase {
            ScrollPhase::Idle => ScrollTick::Idle,
            ScrollPhase::Scrolling { until, .. } if now + 1e-6 < *until => ScrollTick::Wait(*until),
            ScrollPhase::Scrolling { .. } => {
                let ScrollPhase::Scrolling { pending, wheeled, .. } = std::mem::take(&mut g.phase) else {
                    unreachable!()
                };
                ScrollTick::Settle { pending, wheeled }
            }
        }
    };
    let mut settled_change = false;
    match scroll_tick {
        ScrollTick::Wait(wake_at) => {
            tx.wake_at_key(SCROLL_HOVER_WAKE_KEY, wake_at);
            return fresh || changed;
        }
        ScrollTick::Settle { pending, wheeled } => {
            tx.cancel_wake(SCROLL_HOVER_WAKE_KEY);
            if wheeled && matches!(s.pickers().hover.state, State::Closed { input: machine::Input::Keyboard, .. }) {
                flyout_event_ops(s, Event::Wheel, tx);
            }
            match pending {
                PendingScrollRow::Row(row_key)
                    if machine::follows_pointer(&s.pickers().hover.state)
                        && items.iter().any(|i| i.key == row_key) =>
                {
                    let point = s.pickers().hover.pointer.get().point().unwrap_or_default();
                    tx.instant();
                    opencode_ui::popover::jump_highlight();
                    flyout_event_ops(s, Event::Scrolled { target: Some((&row_key, point)) }, tx);
                    settled_change = true;
                }
                PendingScrollRow::Left
                    if matches!(s.pickers().hover.state, State::Opening { .. } | State::Open { .. } | State::Aiming { .. }) =>
                {
                    let point = s.pickers().hover.pointer.get().point().unwrap_or_default();
                    let flyout = s.pickers().hover.flyout.get();
                    flyout_event_ops(s, Event::RowLeft { onto: Onto::Outside, point, flyout }, tx);
                    settled_change = true;
                }
                _ => {}
            }
        }
        ScrollTick::Idle => {}
    }
    if !matches!(s.pickers().hover.wait, Wait::Due { .. }) {
        return fresh || changed || settled_change;
    }
    let Some((kind, attempt)) = s.pickers_mut().hover.timer_due(now, tx) else {
        return fresh || changed || settled_change;
    };
    let point = s.pickers().hover.pointer.get().point();
    let event = match kind {
        Timer::Open => Event::OpenDue { attempt },
        Timer::Aim => Event::AimDue { attempt, point },
        Timer::Warm => Event::WarmExpired { attempt },
    };
    flyout_event_ops(s, event, tx);
    true
}

/// Fires the flyout's due timer, follows the query and the results, and closes a flyout whose
/// row left the results or moved with the window.
#[inline]
pub fn poll<S: PickerHost + 'static>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    let card = super::presets::details::poll(s, now, tx);
    poll_ops(s, now, tx) || card
}

/// The model list's row `key`: the pointer moving on it lights it and opens its efforts.
pub fn row<S: PickerHost + 'static>(e: El, key: &str) -> El {
    let moved: Rc<str> = Rc::from(key);
    let hovered = Rc::clone(&moved);
    e.on_pointer_move_local(move |s: &mut S, p: PointerEvent, tx: &mut Tx| s.model_row_moved(&moved, [p.window_x, p.window_y], tx))
        .on_hover_change(move |s: &mut S, inside, tx: &mut Tx| s.model_row_hovered(&hovered, inside, tx))
}

#[inline(never)]
fn watch_scroll_gate(gate: Rc<RefCell<ScrollGate>>) -> impl Fn(ScrollPos) + 'static {
    move |at: ScrollPos| {
        let mut g = gate.borrow_mut();
        let moved = g.last_offset.is_some_and(|prev| {
            (prev[0] - at.offset[0]).abs() > 0.01 || (prev[1] - at.offset[1]).abs() > 0.01
        });
        g.last_offset = Some(at.offset);
        if moved
            && matches!(at.source, ScrollSource::Direct | ScrollSource::Momentum | ScrollSource::EdgeReturn)
        {
            let (_, _, now) = rune::scroll_watch_state();
            let next_until = now + SCROLL_HOVER_SETTLE_SECS;
            match &mut g.phase {
                ScrollPhase::Idle => {
                    g.phase = ScrollPhase::Scrolling {
                        until: next_until,
                        pending: PendingScrollRow::Unchanged,
                        wheeled: false,
                    };
                }
                ScrollPhase::Scrolling { until, .. } => {
                    *until = (*until).max(next_until);
                }
            }
        }
    }
}

/// Observes scroll-offset movement on the model list viewport so hover-driven row activation and
/// flyout updates stay suppressed through native scroll ownership and trackpad momentum.
#[inline]
pub fn watch_scroll<S: PickerHost>(s: &S) -> impl Fn(ScrollPos) + 'static {
    watch_scroll_gate(s.pickers().hover.scroll.clone())
}

/// The model list's scroll: where it draws, and a wheel scroll suppressing speculative hover
/// activation until scroll settles. The list moving (Desktop's window `resize`) closes the
/// flyout, which was placed beside its row.
pub fn scroll<S: PickerHost + 'static>(e: El) -> El {
    e.on_drawn_layout_tx(|s: &mut S, r, tx: &mut Tx| {
        let was = s.pickers().hover.list.replace(Some(r));
        if was.is_some_and(|w| w != r)
            && !matches!(s.pickers().hover.state, State::Closed { warm: false, .. })
        {
            s.model_flyout_dismissed(tx);
        } else {
            tx.live_only();
        }
    })
    .on_wheel(|s: &mut S, _, tx: &mut Tx| {
        s.model_list_wheeled(tx);
        false
    })
}

/// The flyout: where it draws, and the pointer reaching it.
pub fn flyout<S: PickerHost + 'static>(e: El) -> El {
    e.on_drawn_layout_tx(|s: &mut S, r, tx: &mut Tx| {
        s.pickers().hover.flyout.set(Some(r));
        tx.live_only();
    })
    .on_hover_change(|s: &mut S, inside, tx: &mut Tx| {
        if inside {
            s.flyout_event(Event::FlyoutEntered, tx);
        }
    })
}

/// Whether an effort-flyout option hover transition changes `h.lit` (checked read-only so no-op
/// transitions skip `pickers_mut()`, `Tracked<PickersState>` bumps, and `String` clones).
#[inline(never)]
pub(super) fn option_hovered_changes(h: &Hover, option: &str, inside: bool) -> bool {
    let Some(model) = h.flyout_model() else { return false };
    inside != h.lit.as_ref().is_some_and(|(m, o)| m.as_str() == model && o.as_str() == option)
}

#[inline(never)]
fn option_hovered_inner(h: &mut Hover, option: &str, inside: bool) {
    let Some(model) = h.flyout_model().map(str::to_owned) else { return };
    if inside {
        h.lit = Some((model, option.to_owned()));
    } else if h.lit() == Some(option) {
        h.lit = None;
    }
}

/// One of the flyout's options: the pointer on it lights it.
#[inline]
pub fn option_hovered<S: PickerHost>(s: &mut S, option: &str, inside: bool) {
    if option_hovered_changes(&s.pickers().hover, option, inside) {
        option_hovered_inner(&mut s.pickers_mut().hover, option, inside);
    }
}

/// The layer under the open list: the pointer leaving the rows, the flyout and the triangle
/// closes the flyout.
pub fn watch<S: PickerHost + 'static>(e: El) -> El {
    e.on_pointer_move_local(|s: &mut S, p: PointerEvent, tx: &mut Tx| s.model_pointer_moved([p.window_x, p.window_y], tx))
}
