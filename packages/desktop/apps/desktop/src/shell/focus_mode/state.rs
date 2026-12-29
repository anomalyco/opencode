//! Explicit state machine for Focus Mode (edge-to-edge full-width right panel, centered
//! floating frosted composer, and single rolling `Drum` status pill).

use std::cell::{Cell, RefCell};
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
}

/// Input events accepted by [`step`].
#[derive(Clone, Copy, Debug)]
pub enum Event {
    Toggle { sidebar_was_open: bool },
    Enter { restore_sidebar: bool, phase: OverlayPhase },
    SideClosed,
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
        Event::SideClosed => exit(state),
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
        | Event::SideClosed => {}
    }
    if fx.changed {
        state.version = state.version.wrapping_add(1);
    }
    fx
}
