//! Explicit state machine for Focus Mode (edge-to-edge full-width right panel, centered
//! floating frosted composer, and single rolling `Drum` status pill).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::reel::StreamReel;
use super::switcher::SwitcherStyle;
use super::tone::{PageTone, ToneProbe};

/// Explicit overlay state while Focus Mode is active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverlayPhase {
    #[default]
    Reel,
    Expanded,
}

/// Which of the three desktop session panel layouts is active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PanelLayout {
    #[default]
    Closed,
    Split,
    Expanded,
}

/// Layout to restore when leaving [`PanelLayout::Expanded`] via the panel toggle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReturnLayout {
    #[default]
    Closed,
    Split,
}

impl ReturnLayout {
    pub const fn toggle_target(self, current: PanelLayout, expand: bool) -> PanelLayout {
        match current {
            PanelLayout::Expanded => match self {
                Self::Closed => PanelLayout::Closed,
                Self::Split => PanelLayout::Split,
            },
            PanelLayout::Closed | PanelLayout::Split if expand => PanelLayout::Expanded,
            PanelLayout::Closed => PanelLayout::Split,
            PanelLayout::Split => PanelLayout::Closed,
        }
    }
}

/// Explicit state machine for the layout switcher tray under the right-panel toggle. The active
/// concept is folded into the open and suppressed states so the tray always knows which style it
/// belongs to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToggleTray {
    #[default]
    Closed,
    /// Pointer is over the closed toggle during the hover dwell window (before unfolding).
    Hovering(SwitcherStyle),
    Open(SwitcherStyle),
    /// User clicked the toggle or picked an option while the pointer is still inside; wait for leave.
    Suppressed(SwitcherStyle),
}

impl ToggleTray {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open(_))
    }

    pub fn is_open_for(self, style: SwitcherStyle) -> bool {
        matches!(self, Self::Open(cur) if cur == style)
    }

    pub fn style(self) -> Option<SwitcherStyle> {
        match self {
            Self::Closed => None,
            Self::Hovering(style) | Self::Open(style) | Self::Suppressed(style) => Some(style),
        }
    }

    fn hover(self, style: SwitcherStyle) -> Self {
        match self {
            Self::Closed => Self::Hovering(style),
            other => other,
        }
    }

    fn enter(self, style: SwitcherStyle) -> Self {
        match self {
            Self::Suppressed(cur) if cur == style => self,
            _ => Self::Open(style),
        }
    }

    fn leave(self) -> Self {
        Self::Closed
    }

    fn dismiss(self) -> Self {
        match self {
            Self::Open(style) => Self::Suppressed(style),
            other => other,
        }
    }

    fn suppress(self, style: SwitcherStyle) -> Self {
        match self {
            Self::Hovering(cur) | Self::Open(cur) if cur == style => Self::Suppressed(style),
            other => other,
        }
    }

    fn close(self) -> Self {
        Self::Closed
    }
}

/// Explicit pointer origin relative to the hover tray while [`ToggleTray::Open`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum TriggerOrigin {
    /// Tray opened before any pointer-move event hit the trigger or tray.
    #[default]
    Unseen,
    /// Pointer last moved inside the `side-toggle` trigger at this view point.
    OnTrigger([f32; 2]),
    /// Pointer already reached the tray bridge or pill; leaving closes without an aim cone.
    OnTray,
}

/// Explicit safe-triangle aim phase stored untracked on `FocusState::tray_aim` so pointer moves
/// across the triangle never bump `FOCUS_MODE`'s `Tracked` version or rebuild the view.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AimPhase {
    #[default]
    Idle,
    Aiming {
        apex: [f32; 2],
        due: f64,
        last_y: f32,
    },
}

/// Untracked layout geometry and safe-triangle aim state for `side-toggle-tray`. All coordinates
/// live in Rune's single zoomed view-point space (`PointerEvent::{window_x, window_y}` and
/// `El::on_layout_tx`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrayAim {
    tray_rect: Option<[f32; 4]>,
    trigger_rect: Option<[f32; 4]>,
    last_pt: Option<[f32; 2]>,
    origin: TriggerOrigin,
    phase: AimPhase,
}

/// Events accepted by [`TrayAim::step`].
#[derive(Clone, Copy, Debug)]
pub(super) enum AimEvent {
    TrayLayout([f32; 4]),
    TriggerLayout([f32; 4]),
    TriggerMove([f32; 2]),
    TrayEnter,
    TrayMove([f32; 2]),
    RootMove { pt: [f32; 2], now: f64 },
    RootLeave,
    WrapEnter,
    WrapLeave { tray_open: bool, now: f64 },
    Tick { now: f64 },
}

/// Side effects requested by [`TrayAim::step`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum AimEffect {
    #[default]
    None,
    WakeAt(f64),
    CancelWake,
    CloseTray { cancel_wake: bool },
}

impl TrayAim {
    pub const fn is_aiming(self) -> bool {
        matches!(self.phase, AimPhase::Aiming { .. })
    }

    /// Pure transition for the hover-tray safe-triangle state machine.
    pub(super) fn step(&mut self, ev: AimEvent, aim_secs: f64) -> AimEffect {
        match ev {
            AimEvent::TrayLayout(rect) => {
                self.tray_rect = Some(rect);
                AimEffect::None
            }
            AimEvent::TriggerLayout(rect) => {
                self.trigger_rect = Some(rect);
                AimEffect::None
            }
            AimEvent::TriggerMove(pt) => {
                self.origin = TriggerOrigin::OnTrigger(pt);
                self.last_pt = Some(pt);
                AimEffect::None
            }
            AimEvent::TrayEnter => {
                self.origin = TriggerOrigin::OnTray;
                AimEffect::None
            }
            AimEvent::TrayMove(pt) => {
                self.origin = TriggerOrigin::OnTray;
                self.last_pt = Some(pt);
                AimEffect::None
            }
            AimEvent::RootMove { pt, now } => {
                self.last_pt = Some(pt);
                let AimPhase::Aiming { apex, due, last_y } = self.phase else {
                    return AimEffect::None;
                };
                if !self.tray_rect.is_some_and(|r| in_safe_corridor(pt, apex, r)) {
                    *self = Self::default();
                    return AimEffect::CloseTray { cancel_wake: true };
                }
                if pt[1] <= last_y || !now.is_finite() {
                    return AimEffect::None;
                }
                let next_due = (now + aim_secs).max(due);
                self.phase = AimPhase::Aiming { apex, due: next_due, last_y: pt[1] };
                if next_due > due { AimEffect::WakeAt(next_due) } else { AimEffect::None }
            }
            AimEvent::RootLeave => {
                if self.is_aiming() {
                    *self = Self::default();
                    return AimEffect::CloseTray { cancel_wake: true };
                }
                // Clear `last_pt` so a delayed `side-toggle-wrap` leave (moving up into the
                // titlebar/drag inset or blurring the window) cannot reuse a stale trigger point.
                self.last_pt = None;
                AimEffect::None
            }
            AimEvent::WrapEnter => {
                let was_aiming = self.is_aiming();
                self.phase = AimPhase::Idle;
                if was_aiming { AimEffect::CancelWake } else { AimEffect::None }
            }
            AimEvent::WrapLeave { tray_open, now } => {
                let apex = match self.origin {
                    TriggerOrigin::OnTrigger(pt) => Some(pt),
                    TriggerOrigin::Unseen => self
                        .trigger_rect
                        .filter(|r| r[2] > 0.0 && r[3] > 0.0)
                        .map(|r| [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]),
                    TriggerOrigin::OnTray => None,
                };
                if tray_open
                    && now.is_finite()
                    && let (Some(apex), Some(pt), Some(rect)) = (apex, self.last_pt, self.tray_rect)
                    && in_safe_corridor(pt, apex, rect)
                {
                    let due = now + aim_secs;
                    self.phase = AimPhase::Aiming { apex, due, last_y: pt[1] };
                    return AimEffect::WakeAt(due);
                }
                let cancel_wake = self.is_aiming();
                *self = Self::default();
                AimEffect::CloseTray { cancel_wake }
            }
            AimEvent::Tick { now } => {
                if matches!(self.phase, AimPhase::Aiming { due, .. } if now >= due) {
                    *self = Self::default();
                    AimEffect::CloseTray { cancel_wake: true }
                } else {
                    AimEffect::None
                }
            }
        }
    }
}

fn inside_triangle(pt: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let side = |p: [f32; 2], q: [f32; 2]| (q[0] - p[0]) * (pt[1] - p[1]) - (q[1] - p[1]) * (pt[0] - p[0]);
    let s = [side(a, b), side(b, c), side(c, a)];
    s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0)
}

/// Returns `true` when `pt` lies inside the tray `rect`, its 6 pt vertical bridge above it, or the
/// safe triangle from `apex` to the tray's top edge (all in zoomed view points; LTR/RTL safe).
fn in_safe_corridor(pt: [f32; 2], apex: [f32; 2], rect: [f32; 4]) -> bool {
    if rect[2] <= 0.0 || rect[3] <= 0.0 {
        return false;
    }
    if pt[0] >= rect[0]
        && pt[0] <= rect[0] + rect[2]
        && pt[1] >= rect[1] - 6.0
        && pt[1] <= rect[1] + rect[3]
    {
        return true;
    }
    inside_triangle(
        pt,
        [apex[0], apex[1] - 4.0],
        [rect[0] - 10.0, rect[1] + 2.0],
        [rect[0] + rect[2] + 10.0, rect[1] + 2.0],
    )
}

/// Untracked laid-out rectangles for hit-testing floating Focus Mode chrome against `side-panel`.
#[derive(Default)]
pub struct FocusRects {
    pub composer: Cell<Option<[f32; 4]>>,
    pub overlay: Cell<Option<[f32; 4]>>,
}

impl FocusRects {
    pub fn clear(&self) {
        self.composer.set(None);
        self.overlay.set(None);
    }

    pub fn contains(&self, [x, y]: [f32; 2]) -> bool {
        let hit = |slot: &Cell<Option<[f32; 4]>>| {
            slot.get().is_some_and(|r| r[2] > 0.0 && r[3] > 0.0 && x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3])
        };
        hit(&self.composer) || hit(&self.overlay)
    }
}

/// Data carried only while Focus Mode is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveFocus {
    pub restore_sidebar: bool,
    pub phase: OverlayPhase,
    pub selected_tool: Option<usize>,
}

/// Top-level Focus Mode state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusMode {
    #[default]
    Off,
    Active(ActiveFocus),
}

/// Untracked transcript version last seen while [`OverlayPhase::Expanded`] is open, so streaming
/// ticks animate and follow the growing edge without disturbing idle `Commit::Unprompted` frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExpandedSync {
    #[default]
    Idle,
    Seen {
        session_hash: u64,
        version: u64,
    },
}

/// How the reply card's body scrolls: content within its cap stays at the top; taller content
/// follows its bottom as it streams.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BodyScroll {
    #[default]
    Fits,
    Follows,
}

/// Per-window Focus Mode slot payload.
#[derive(Default)]
pub struct FocusState {
    mode: FocusMode,
    pub tray: ToggleTray,
    pub before_full: Cell<ReturnLayout>,
    pub tray_aim: Cell<TrayAim>,
    /// Laid-out rect of the open inline pill (window points) for outside-press dismissal.
    pub(super) switcher_rect: Cell<Option<[f32; 4]>>,
    pub page_tone: PageTone,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub tone_probe: RefCell<ToneProbe>,
    pub rects: Rc<FocusRects>,
    pub reel: StreamReel,
    pub expanded_sync: Cell<ExpandedSync>,
    pub body_scroll: Cell<BodyScroll>,
    pub version: u64,
}

impl FocusState {
    pub const fn is_active(&self) -> bool {
        matches!(self.mode, FocusMode::Active(_))
    }

    pub const fn active(&self) -> Option<ActiveFocus> {
        match self.mode {
            FocusMode::Off => None,
            FocusMode::Active(a) => Some(a),
        }
    }

    pub fn record_before_full(&self, from: PanelLayout) {
        match from {
            PanelLayout::Closed => self.before_full.set(ReturnLayout::Closed),
            PanelLayout::Split => self.before_full.set(ReturnLayout::Split),
            PanelLayout::Expanded => {}
        }
    }
}

/// Input events accepted by [`step`].
#[derive(Clone, Copy, Debug)]
pub enum Event {
    Toggle { sidebar_was_open: bool },
    Enter { restore_sidebar: bool, phase: OverlayPhase },
    Exit,
    SideClosed,
    TrayHover(SwitcherStyle),
    TrayEnter(SwitcherStyle),
    TrayLeave,
    TrayDismiss,
    TraySuppress(SwitcherStyle),
    TrayClose,
    ComposerPressed,
    PromptSent,
    #[cfg(not(target_arch = "wasm32"))]
    BrowserPressed,
    ToggleExpanded,
    Expand,
    Collapse,
    SelectTool(Option<usize>),
    Escape,
}

/// Side effects requested by [`step`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Effects {
    pub changed: bool,
    pub entered: bool,
    pub exited: bool,
    pub close_sidebar: bool,
    pub restore_sidebar: bool,
    pub animate_panels: bool,
    pub animate_overlay: bool,
    pub blur_side: bool,
    pub handled: bool,
    pub clear_rects: bool,
    pub clear_tray_aim: bool,
    pub scroll_stream_bottom: bool,
}

fn enter(state: &mut FocusState, restore_sidebar: bool, phase: OverlayPhase) -> Effects {
    state.mode = FocusMode::Active(ActiveFocus {
        restore_sidebar,
        phase,
        selected_tool: None,
    });
    state.version = state.version.wrapping_add(1);
    Effects {
        changed: true,
        entered: true,
        close_sidebar: restore_sidebar,
        animate_panels: true,
        handled: true,
        scroll_stream_bottom: phase == OverlayPhase::Expanded,
        ..Effects::default()
    }
}

fn exit(state: &mut FocusState) -> Effects {
    let FocusMode::Active(prev) = std::mem::take(&mut state.mode) else {
        return Effects::default();
    };
    state.version = state.version.wrapping_add(1);
    Effects {
        changed: true,
        exited: true,
        restore_sidebar: prev.restore_sidebar,
        animate_panels: true,
        handled: true,
        clear_rects: true,
        ..Effects::default()
    }
}

fn set_tray(state: &mut FocusState, next: ToggleTray) -> Effects {
    if state.tray == next {
        return Effects::default();
    }
    let closing = state.tray.is_open() && !next.is_open();
    if !next.is_open() || state.tray.style() != next.style() {
        state.switcher_rect.set(None);
    }
    state.tray = next;
    state.version = state.version.wrapping_add(1);
    Effects { changed: true, handled: true, clear_tray_aim: closing, ..Effects::default() }
}

fn collapse_expanded(a: &mut ActiveFocus, fx: &mut Effects) {
    if a.phase == OverlayPhase::Expanded {
        a.phase = OverlayPhase::Reel;
        a.selected_tool = None;
        fx.changed = true;
        fx.handled = true;
    }
}

/// Pure Focus Mode state transition.
pub fn step(state: &mut FocusState, ev: Event) -> Effects {
    match ev {
        Event::Toggle { sidebar_was_open } => {
            if state.is_active() {
                exit(state)
            } else {
                enter(state, sidebar_was_open, OverlayPhase::Reel)
            }
        }
        Event::Enter { restore_sidebar, phase } => enter(state, restore_sidebar, phase),
        Event::Exit | Event::SideClosed => exit(state),
        Event::TrayHover(style) => set_tray(state, state.tray.hover(style)),
        Event::TrayEnter(style) => set_tray(state, state.tray.enter(style)),
        Event::TrayLeave => set_tray(state, state.tray.leave()),
        Event::TrayDismiss => set_tray(state, state.tray.dismiss()),
        Event::TraySuppress(style) => set_tray(state, state.tray.suppress(style)),
        Event::TrayClose => set_tray(state, state.tray.close()),
        other => step_active(state, other),
    }
}

fn step_active(state: &mut FocusState, ev: Event) -> Effects {
    let FocusMode::Active(ref mut a) = state.mode else {
        return Effects::default();
    };
    let mut fx = Effects::default();
    match ev {
        Event::ComposerPressed => {
            fx.blur_side = true;
        }
        Event::PromptSent => {
            if a.phase == OverlayPhase::Expanded {
                a.phase = OverlayPhase::Reel;
                fx.changed = true;
            }
            a.selected_tool = None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::BrowserPressed => collapse_expanded(a, &mut fx),
        Event::Collapse => collapse_expanded(a, &mut fx),
        Event::Expand => {
            if a.phase != OverlayPhase::Expanded {
                a.phase = OverlayPhase::Expanded;
                fx.changed = true;
                fx.handled = true;
                fx.scroll_stream_bottom = true;
            }
        }
        Event::ToggleExpanded => {
            a.phase = match a.phase {
                OverlayPhase::Reel => {
                    fx.scroll_stream_bottom = true;
                    OverlayPhase::Expanded
                }
                OverlayPhase::Expanded => {
                    a.selected_tool = None;
                    OverlayPhase::Reel
                }
            };
            fx.changed = true;
            fx.handled = true;
        }
        Event::SelectTool(idx) => {
            a.selected_tool = if a.selected_tool == idx { None } else { idx };
            fx.changed = true;
            fx.handled = true;
            fx.animate_overlay = a.phase == OverlayPhase::Expanded;
        }
        Event::Escape => collapse_expanded(a, &mut fx),
        Event::Toggle { .. }
        | Event::Enter { .. }
        | Event::Exit
        | Event::SideClosed
        | Event::TrayHover(_)
        | Event::TrayEnter(_)
        | Event::TrayLeave
        | Event::TrayDismiss
        | Event::TraySuppress(_)
        | Event::TrayClose => {}
    }
    if fx.changed {
        state.version = state.version.wrapping_add(1);
    }
    fx
}
