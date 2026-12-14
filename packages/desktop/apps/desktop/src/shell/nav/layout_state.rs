//! The shell's layouts and their motion state: Desktop's Interface layout setting
//! (`appearance.tabLayout`), a switch between layouts while its flights run, and the collapsed
//! sidebar's hover peek (`sidebar-peek-machine.ts`). One tab store (`App::tabs`, `App::route`)
//! backs every layout; these say only how it shows. Both machines run on `App::clock`.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use opencode_kernel::Slot;
use rune::Tx;

use crate::App;

/// Tracked sidebar hover-peek state, stored in its own slot so peek transitions never invalidate
/// regions that only read `App::layout` (`TabLayout` / `Narrow`), such as `timeline-fade`,
/// `session-header`, `composer-dock`, and `sidebar-contents`.
pub static PEEK: Slot<SidebarPeekState> = Slot::new();

/// Untracked pointer samples, knob dwell, and queued hover events for
/// the sidebar peek/toggle machines so hovering or resizing never bumps tracked versions at rest.
#[derive(Default)]
pub(crate) struct PeekInput {
    pointer: Cell<PeekPointer>,
    dwell: Cell<f64>,
    flight_seq: Cell<u64>,
    pub(crate) queued: RefCell<Vec<PeekEvent>>,
}

pub(crate) static PEEK_INPUT: Slot<PeekInput> = Slot::new();

/// Safety fallback timeout for a docked sidebar `SIDEBAR_SPRING` flight when `on_anim_complete`
/// never fires (e.g. window hidden or element unmounted); normal settle runs immediately on the
/// spring's completion callback.
pub const SIDEBAR_FLIGHT_FALLBACK_SECS: f64 = 1.0;

/// Defers `.a11y_hidden()` on `sidebar-inner` until a docked close spring settles while `.inert()`
/// clears keyboard focus, Tab stops, and pointer hits immediately on Frame 0, keeping synchronous
/// Windows UIA `StructureChanged` subtree teardown off the toggle-start frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SidebarA11yDefer {
    #[default]
    Idle,
    Deferring { token: u64, until: f64 },
}

impl SidebarA11yDefer {
    #[inline]
    pub fn is_deferring(self) -> bool {
        matches!(self, Self::Deferring { .. })
    }

    #[inline]
    pub fn due(self) -> Option<f64> {
        match self {
            Self::Deferring { until, .. } => Some(until),
            Self::Idle => None,
        }
    }
}

/// Dedicated kernel slot for docked-sidebar close `.a11y_hidden()` deferral so only the closed
/// `sidebar` wrapper subscribes when settling.
pub static SIDEBAR_A11Y_DEFER: Slot<SidebarA11yDefer> = Slot::new();

pub use opencode_feature_settings::TabLayout;

/// How long a layout switch's flights run: the longest of them, `GLIDE`.
pub const SWITCH_SECS: f64 = 0.32;

/// A layout at rest, or a switch whose flights are still running. A switch begun mid-flight
/// retargets from the layout it was heading for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LayoutMotionState {
    AtRest(TabLayout),
    Switching { from: TabLayout, to: TabLayout, started_at: f64 },
}

impl Default for LayoutMotionState {
    fn default() -> Self {
        Self::AtRest(TabLayout::default())
    }
}

impl LayoutMotionState {
    /// The layout shown, or being switched to.
    pub fn target(self) -> TabLayout {
        match self {
            Self::AtRest(l) | Self::Switching { to: l, .. } => l,
        }
    }

    fn switch(&mut self, to: TabLayout, now: f64) -> bool {
        let from = self.target();
        if from == to {
            return false;
        }
        *self = Self::Switching { from, to, started_at: now };
        true
    }

    fn due(self) -> Option<f64> {
        match self {
            Self::Switching { started_at, .. } => Some(started_at + SWITCH_SECS),
            Self::AtRest(_) => None,
        }
    }

    fn tick(&mut self, now: f64) -> bool {
        match self.due() {
            Some(at) if now + 1e-9 >= at => {
                *self = Self::AtRest(self.target());
                true
            }
            _ => false,
        }
    }
}

/// How long the pointer may stray past the sidebar and toggle before the peek closes.
pub const PEEK_GRACE: f64 = 0.1;
/// The slide out's fallback, when its spring never reports landing.
pub const PEEK_LEAVE_TIMEOUT: f64 = 0.8;
/// A dock from a peek's fallback, when the docked sidebar's flight never reports landing.
pub const PEEK_HANDOFF_TIMEOUT: f64 = 1.0;

/// The collapsed side-tabs or inbox sidebar's hover peek (`sidebar-peek-machine.ts`). Only
/// resting at the window's start edge brings it: the toggle docks the sidebar and never peeks
/// it. Each timed phase holds its deadline on `App::clock`, so a late timer from an earlier
/// phase finds nothing to do.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SidebarPeekState {
    #[default]
    Idle,
    /// The docked sidebar closed with the pointer at the edge: no peek until it leaves the edge,
    /// or closing it there would bring it straight back.
    Suppressed,
    Dwelling { due_at: f64 },
    Peeking,
    Grace { due_at: f64 },
    Leaving { restore_focus: bool, due_at: f64 },
    HandingOff { due_at: f64 },
}

/// What the peek hears from the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeekEvent {
    /// The pointer entered or left the start edge's zone. `can_peek`: the sidebar is closed and
    /// nothing holds the pointer elsewhere. `held`: a menu or a rename holds an open peek.
    Edge { inside: bool, can_peek: bool, held: bool },
    /// The pointer entered or left the corridor over the sidebar and its toggle.
    Corridor { inside: bool, held: bool },
    /// What the machine hears of the pointer, which `Shell::peek_event` makes from the two zones:
    /// `can_start_edge`, it rests at the edge and a peek may start; `keep_open`, it's within
    /// the corridor, or the peek is held.
    Pointer { can_start_edge: bool, keep_open: bool },
    /// A press, drag or resize: cancels a dwell, leaves an open peek alone.
    Interrupt,
    Escape,
    Blur,
    /// Keyboard focus left the sidebar, its toggle and its menus.
    FocusLeft,
    DockOpened,
    DockClosed,
    /// The docked sidebar's flight landed, after a hand-off.
    DockSettled,
    /// The slide out landed.
    LeaveSettled,
    /// The sidebar is gone, as when tabs move to the titlebar.
    Disabled,
}

/// Where the pointer last was, by the peek's two zones.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PeekPointer {
    at_edge: bool,
    can_peek: bool,
    in_corridor: bool,
    held: bool,
}

impl PeekPointer {
    fn heard(&mut self, event: PeekEvent) -> PeekEvent {
        match event {
            PeekEvent::Edge { inside, can_peek, held } => (self.at_edge, self.can_peek, self.held) = (inside, can_peek, held),
            PeekEvent::Corridor { inside, held } => (self.in_corridor, self.held) = (inside, held),
            _ => return event,
        }
        PeekEvent::Pointer { can_start_edge: self.can_start_edge(), keep_open: self.keep_open() }
    }

    fn can_start_edge(self) -> bool {
        self.at_edge && self.can_peek
    }

    fn keep_open(self) -> bool {
        self.in_corridor || self.held
    }
}

/// What a transition reads beside its event: the edge's dwell (`sidebar::PEEK_DELAY`), and
/// whether the pointer rests at the edge.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PeekCx {
    pub dwell: f64,
    pub at_edge: bool,
}

impl SidebarPeekState {
    /// Whether the sidebar shows as a peek: sliding in, open, sliding out, or handing off to
    /// the dock.
    pub fn shown(self) -> bool {
        matches!(self, Self::Peeking | Self::Grace { .. } | Self::Leaving { .. } | Self::HandingOff { .. })
    }

    /// Whether the peek is out over the panel, not sliding away or docking.
    pub fn open(self) -> bool {
        matches!(self, Self::Peeking | Self::Grace { .. })
    }

    /// The next deadline, for a wake.
    pub fn due(self) -> Option<f64> {
        match self {
            Self::Dwelling { due_at } | Self::Grace { due_at } | Self::Leaving { due_at, .. } | Self::HandingOff { due_at } => Some(due_at),
            Self::Idle | Self::Suppressed | Self::Peeking => None,
        }
    }

    /// Applies `event` at `now`: Desktop's `transitionSidebarPeek`, without its toggle trigger.
    pub fn on(&mut self, event: PeekEvent, now: f64, cx: PeekCx) {
        use PeekEvent as E;
        let leaving = |restore_focus| Self::Leaving { restore_focus, due_at: now + PEEK_LEAVE_TIMEOUT };
        let handing_off = Self::HandingOff { due_at: now + PEEK_HANDOFF_TIMEOUT };
        let next = match (*self, event) {
            (_, E::Disabled) => Self::Idle,
            (Self::Idle | Self::Dwelling { .. }, E::DockClosed) if cx.at_edge => Self::Suppressed,
            (Self::Idle, E::Pointer { can_start_edge: true, .. }) => Self::Dwelling { due_at: now + cx.dwell },
            (Self::Suppressed, E::Pointer { .. }) if !cx.at_edge => Self::Idle,
            (Self::Suppressed, E::DockOpened) => Self::Idle,
            (Self::Dwelling { .. }, E::Pointer { can_start_edge: false, .. }) => Self::Idle,
            (Self::Dwelling { .. }, E::Interrupt | E::Escape | E::Blur | E::DockOpened | E::DockClosed) => Self::Idle,
            (Self::Peeking, E::Pointer { keep_open: false, .. }) => Self::Grace { due_at: now + PEEK_GRACE },
            (Self::Grace { .. }, E::Pointer { keep_open: true, .. }) => Self::Peeking,
            (Self::Peeking | Self::Grace { .. }, E::Escape) => leaving(true),
            (Self::Peeking | Self::Grace { .. }, E::Blur | E::FocusLeft | E::DockClosed) => leaving(false),
            (Self::Peeking | Self::Grace { .. }, E::DockOpened) => handing_off,
            // Back at the edge while it slides out: it turns around at once.
            (Self::Leaving { .. }, E::Pointer { can_start_edge: true, .. }) => Self::Peeking,
            (Self::Leaving { .. }, E::DockOpened) => handing_off,
            (Self::Leaving { .. }, E::LeaveSettled) => Self::Idle,
            (Self::HandingOff { .. }, E::DockClosed) => leaving(false),
            (Self::HandingOff { .. }, E::DockSettled) => Self::Idle,
            (state, _) => state,
        };
        *self = next;
    }

    /// Runs out a deadline that has passed. `ready`: the pointer still rests at the edge;
    /// `keep_open`: it's back within the corridor when the grace ends. True on a change.
    fn tick(&mut self, now: f64, ready: bool, keep_open: bool) -> bool {
        if self.due().is_none_or(|at| now + 1e-9 < at) {
            return false;
        }
        *self = match *self {
            Self::Dwelling { .. } if ready => Self::Peeking,
            Self::Grace { .. } if keep_open => Self::Peeking,
            Self::Grace { .. } => Self::Leaving { restore_focus: false, due_at: now + PEEK_LEAVE_TIMEOUT },
            _ => Self::Idle,
        };
        true
    }
}

/// The shell's tab-layout motion and narrow-window state, kept on `App::layout`.
/// Sidebar hover-peek state lives in its own kernel slot (`PEEK`) so toggling or hovering
/// the sidebar never invalidates regions that only read `tab_layout` or `narrow`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shell {
    pub motion: LayoutMotionState,
    /// The narrow window's layout, views and drawers (`narrow`).
    pub narrow: crate::narrow::Narrow,
}

impl Shell {
    pub fn at_rest(layout: TabLayout) -> Shell {
        Shell { motion: LayoutMotionState::AtRest(layout), ..Shell::default() }
    }
}

impl App {
    /// The layout the shell shows, or is switching to.
    pub fn tab_layout(&self) -> TabLayout {
        self.layout.motion.target()
    }

    /// The collapsed sidebar's hover-peek state (reads the dedicated `PEEK` slot).
    pub fn peek_state(&self) -> SidebarPeekState {
        *self.kernel.slots.get(&PEEK)
    }

    /// Sets the sidebar hover-peek state directly (used by scenes), touching the slot only on change.
    pub fn set_peek_state(&mut self, next: SidebarPeekState) {
        if *self.kernel.slots.untracked(&PEEK) != next {
            *self.kernel.slots.get_mut(&PEEK) = next;
        }
    }

    /// The peek hears `event` at `now`; the edge and the corridor update the untracked pointer
    /// sample and reach the machine as a `Pointer`, bumping `PEEK` only when its state changes.
    pub fn peek_event(&mut self, event: PeekEvent, now: f64) {
        let input = self.kernel.slots.untracked(&PEEK_INPUT);
        let mut pointer = input.pointer.get();
        let event = pointer.heard(event);
        input.pointer.set(pointer);
        let cx = PeekCx { dwell: input.dwell.get(), at_edge: pointer.at_edge };
        let prev = *self.kernel.slots.untracked(&PEEK);
        let mut next = prev;
        next.on(event, now, cx);
        if next != prev {
            *self.kernel.slots.get_mut(&PEEK) = next;
        }
    }

    /// Settings' Interface layout: saves the choice and starts the switch. It ends a tab drag,
    /// a rename and the peek first, so nothing is mid-gesture while the tabs fly.
    pub fn set_tab_layout(&mut self, layout: TabLayout, tx: &mut Tx) {
        if self.settings.tab_layout != layout {
            self.change_settings(|s| s.tab_layout = layout);
        }
        self.sync_tab_layout(tx);
    }

    /// Reconciles the shell layout and Consolidated Tabs/List snapshot with current settings.
    pub fn sync_tab_layout(&mut self, tx: &mut Tx) {
        crate::model_prefs::ensure_layout_stores(self, tx);
        crate::tabs::navigation_switch::sync(self, tx);
        let prev = self.layout.motion.target();
        let layout = self.settings.effective_tab_layout();
        if !self.layout.motion.switch(layout, *self.clock) {
            return;
        }
        if prev == TabLayout::Inbox && layout != TabLayout::Inbox {
            self.ensure_routed_session_tab();
        }
        self.gestures.tab_drag.cancel();
        self.finish_rename(true);
        self.peek_event(PeekEvent::Disabled, *self.clock);
        self.clear_sidebar_deferral();
        tx.animated();
        // The tabs and Home, Search and New session fly between the titlebar and the sidebar,
        // which clip them at either end; they fly above both.
        tx.unclipped_flights();
        tx.wake_after(Duration::from_secs_f64(SWITCH_SECS));
    }

    /// Whether a layout switch's flights are still running.
    pub fn switching_layout(&self) -> bool {
        matches!(self.layout.motion, LayoutMotionState::Switching { .. })
    }

    /// The spring a layout switch flies the active session's tab or card on: Side tabs and
    /// the Inbox swap in place on `SETTLE` (`layouts-design.md` 4: B ↔ C), any switch with Top
    /// tabs glides on `GLIDE`. None at rest.
    pub fn switch_spring(&self) -> Option<rune::Spring> {
        let LayoutMotionState::Switching { from, to, .. } = self.layout.motion else { return None };
        let in_sidebar = from.has_sidebar() && to.has_sidebar();
        Some(if in_sidebar { rune::tok::motion::SETTLE } else { rune::tok::motion::GLIDE })
    }

    /// Hands the peek `event`, applied on the next poll at its clock: handlers don't see the
    /// clock, and a dwell must count from now.
    pub fn queue_peek(&mut self, event: PeekEvent, tx: &mut Tx) {
        if !self.shows_sidebar() {
            return;
        }
        self.kernel.slots.untracked(&PEEK_INPUT).queued.borrow_mut().push(event);
        tx.wake_after(Duration::ZERO);
    }

    /// Whether `.a11y_hidden()` on closed `sidebar-inner` is deferred until the docked close
    /// spring settles (subscribing the caller to `SIDEBAR_A11Y_DEFER`).
    pub fn sidebar_a11y_deferred(&self) -> bool {
        if rune::Tracked::untracked(&self.fixture_run.stage).is_some()
            || *rune::Tracked::untracked(&self.appearance_state.reduced_motion)
        {
            return false;
        }
        self.kernel.slots.get(&SIDEBAR_A11Y_DEFER).is_deferring()
    }

    /// Non-zero `AnimExt::completion` token for the active docked-sidebar `SIDEBAR_SPRING` flight
    /// while the close defers hiding the sidebar accessibility tree.
    pub fn sidebar_flight_token(&self) -> u64 {
        if rune::Tracked::untracked(&self.fixture_run.stage).is_some()
            || *rune::Tracked::untracked(&self.appearance_state.reduced_motion)
        {
            return 0;
        }
        if let SidebarA11yDefer::Deferring { token, .. } = *self.kernel.slots.get(&SIDEBAR_A11Y_DEFER) {
            return token;
        }
        0
    }

    /// A stale completion from a reversed spring must not hide a reopened sidebar.
    pub fn on_sidebar_flight_settled(&mut self, token: u64) {
        if token == 0 {
            return;
        }
        if matches!(
            *self.kernel.slots.untracked(&SIDEBAR_A11Y_DEFER),
            SidebarA11yDefer::Deferring { token: cur, .. } if cur == token
        ) {
            *self.kernel.slots.get_mut(&SIDEBAR_A11Y_DEFER) = SidebarA11yDefer::Idle;
        }
    }

    fn clear_sidebar_deferral(&mut self) {
        if !matches!(*self.kernel.slots.untracked(&SIDEBAR_A11Y_DEFER), SidebarA11yDefer::Idle) {
            *self.kernel.slots.get_mut(&SIDEBAR_A11Y_DEFER) = SidebarA11yDefer::Idle;
        }
    }

    /// A docked close defers the accessibility teardown until the spring finishes.
    pub(crate) fn on_docked_sidebar_toggled(&mut self, tx: &mut Tx) {
        let now_open = *rune::Tracked::untracked(&self.sidebar_open);
        let reduced = *rune::Tracked::untracked(&self.appearance_state.reduced_motion);
        let dragging = matches!(
            *rune::Tracked::untracked(&self.gestures.sidebar_drag),
            crate::view::sidebar::Resize::Dragging(_)
        ) || self.kernel.slots.untracked(&crate::panels::SIDE).chat_resize.dragging();
        if now_open
            || reduced
            || dragging
            || rune::Tracked::untracked(&self.fixture_run.stage).is_some()
            || !self.shows_sidebar()
        {
            self.clear_sidebar_deferral();
            return;
        }
        let until = *self.clock + SIDEBAR_FLIGHT_FALLBACK_SECS;
        let seq = &self.kernel.slots.untracked(&PEEK_INPUT).flight_seq;
        let token = seq.get().wrapping_add(1).max(1);
        seq.set(token);
        *self.kernel.slots.get_mut(&SIDEBAR_A11Y_DEFER) = SidebarA11yDefer::Deferring { token, until };
        tx.wake_after(Duration::from_secs_f64(SIDEBAR_FLIGHT_FALLBACK_SECS + 0.01));
    }
}

/// Runs out the machines' deadlines on the poll clock, and wakes for the next one.
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let dwell = f64::from(crate::view::PEEK_DELAY);
    let due = |at: Option<f64>| at.is_some_and(|at| now + 1e-9 >= at);
    // Borrow `s.layout` mutably only when the tab-layout switch itself is due, and `PEEK`
    // only when the hover-peek state actually transitions, so regions stay reused.
    let motion_changed = due(s.layout.motion.due()) && s.layout.motion.tick(now);

    let input = s.kernel.slots.untracked(&PEEK_INPUT);
    input.dwell.set(dwell);
    let queued = std::mem::take(&mut *input.queued.borrow_mut());
    let mut pointer = input.pointer.get();
    let prev_peek = *s.kernel.slots.untracked(&PEEK);
    let mut next_peek = prev_peek;
    for event in queued {
        let event = pointer.heard(event);
        let cx = PeekCx { dwell, at_edge: pointer.at_edge };
        next_peek.on(event, now, cx);
    }
    input.pointer.set(pointer);
    if due(next_peek.due()) {
        let _ = next_peek.tick(now, pointer.can_start_edge(), pointer.keep_open());
    }
    let peek_changed = next_peek != prev_peek;
    if peek_changed {
        *s.kernel.slots.get_mut(&PEEK) = next_peek;
    }

    let prev_a11y = *s.kernel.slots.untracked(&SIDEBAR_A11Y_DEFER);
    let a11y_changed = due(prev_a11y.due());
    let next_a11y = if a11y_changed {
        *s.kernel.slots.get_mut(&SIDEBAR_A11Y_DEFER) = SidebarA11yDefer::Idle;
        SidebarA11yDefer::Idle
    } else {
        prev_a11y
    };

    if let Some(at) = [s.layout.motion.due(), next_peek.due(), next_a11y.due()]
        .into_iter()
        .flatten()
        .reduce(f64::min)
    {
        tx.wake_after(Duration::from_secs_f64((at - now).max(0.0)));
    }
    motion_changed || peek_changed || a11y_changed
}
