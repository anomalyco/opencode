//! Explicit state machine for Focus Mode (edge-to-edge full-width right panel, centered
//! floating frosted composer, and single rolling `Drum` status pill).

use std::cell::Cell;
use std::rc::Rc;

use super::reel::StreamReel;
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

impl PanelLayout {
    pub const fn next(self) -> Self {
        match self {
            Self::Closed => Self::Split,
            Self::Split => Self::Expanded,
            Self::Expanded => Self::Closed,
        }
    }
}

/// Explicit state machine for the hover 3-option layout tray under the right-panel toggle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToggleTray {
    #[default]
    Closed,
    Open,
    /// User clicked the toggle or picked an option while the pointer is still inside; wait for leave.
    Suppressed,
}

impl ToggleTray {
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }

    fn enter(self) -> Self {
        match self {
            Self::Closed => Self::Open,
            other => other,
        }
    }

    fn dismiss(self) -> Self {
        match self {
            Self::Open => Self::Suppressed,
            other => other,
        }
    }
}

/// Pointer-driven reveal state for the auto-hiding 44 pt browser address bar in Focus Mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrowserBar {
    #[default]
    Hidden,
    Hovered,
}

impl BrowserBar {
    pub const fn is_hovered(self) -> bool {
        matches!(self, Self::Hovered)
    }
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

/// Per-window Focus Mode slot payload.
#[derive(Default)]
pub struct FocusState {
    mode: FocusMode,
    pub tray: ToggleTray,
    pub browser_bar: BrowserBar,
    pub page_tone: PageTone,
    pub tone_probe: ToneProbe,
    pub rects: Rc<FocusRects>,
    pub reel: StreamReel,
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
}

/// Input events accepted by [`step`].
#[derive(Clone, Copy, Debug)]
pub enum Event {
    Toggle { sidebar_was_open: bool },
    Enter { restore_sidebar: bool, phase: OverlayPhase },
    Exit,
    SideClosed,
    TrayEnter,
    TrayLeave,
    TrayDismiss,
    BrowserBarHover(bool),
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
    pub blur_side: bool,
    pub handled: bool,
    pub clear_rects: bool,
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
    state.browser_bar = BrowserBar::Hidden;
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
    state.tray = next;
    state.version = state.version.wrapping_add(1);
    Effects { changed: true, handled: true, ..Effects::default() }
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
        Event::TrayEnter => set_tray(state, state.tray.enter()),
        Event::TrayLeave => set_tray(state, ToggleTray::Closed),
        Event::TrayDismiss => set_tray(state, state.tray.dismiss()),
        Event::BrowserBarHover(hovered) => {
            let next = if hovered { BrowserBar::Hovered } else { BrowserBar::Hidden };
            if state.browser_bar == next {
                Effects::default()
            } else {
                state.browser_bar = next;
                state.version = state.version.wrapping_add(1);
                Effects { changed: true, handled: true, ..Effects::default() }
            }
        }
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
        }
        Event::Escape => collapse_expanded(a, &mut fx),
        Event::Toggle { .. }
        | Event::Enter { .. }
        | Event::Exit
        | Event::SideClosed
        | Event::TrayEnter
        | Event::TrayLeave
        | Event::TrayDismiss
        | Event::BrowserBarHover(_) => {}
    }
    if fx.changed {
        state.version = state.version.wrapping_add(1);
    }
    fx
}
