//! Pure explicit state machine, placement geometry, and retained card view for the native floating
//! session-tab hover preview card.

#![forbid(unsafe_code)]

use std::sync::Arc;

use opencode_ui::palette::{Elevate as _, Pal};
use rune::popup::PopupPlacement;
use rune::{Cx, Direction, El, Spring, Transition, col};

use super::card::{CardContent, card_body};

mod floating_state;
mod geometry;

pub(super) use floating_state::{FloatingEffect, FloatingEvent, FloatingState, step_floating};
pub(super) use geometry::{
    build_placement, build_spec, measure_card_view_size, requested_shadow_insets,
    supports_shadow_bleed,
};

#[derive(Clone)]
pub(super) struct PopupCardState {
    pub(super) content: CardContent,
    pub(super) pal: Arc<Pal>,
    pub(super) srgb_blend: bool,
    pub(super) zoom: f32,
    pub(super) dir: Direction,
    /// Requested symmetric bleed (in window logical points) passed to `PopupSpec::shadow_insets`.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(super) requested_shadow_inset: f32,
    /// Effective symmetric bleed (in window logical points) active on the native popup surface,
    /// synced from `PopupHost::effective_shadow_insets` (`0.0` on opaque WSI fallbacks).
    pub(super) shadow_inset: f32,
    /// Window scale factor at which `shadow_inset` was last synced from `PopupHost`.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(super) shadow_inset_scale: f32,
}

impl PopupCardState {
    pub(super) fn same_visual(&self, other: &Self) -> bool {
        self.content == other.content
            && self.pal.theme == other.pal.theme
            && self.pal.generation == other.pal.generation
            && self.pal.dark == other.pal.dark
            && self.pal.forced == other.pal.forced
            && self.pal.readable == other.pal.readable
            && self.srgb_blend == other.srgb_blend
            && self.zoom.to_bits() == other.zoom.to_bits()
            && self.dir == other.dir
    }

    #[cfg(feature = "perf-monitor")]
    pub(super) fn heap_bytes(&self) -> usize {
        self.content.heap_bytes()
    }
}

fn live_shadow_inset(state: &PopupCardState, cx: &Cx<PopupCardState>) -> f32 {
    if state.shadow_inset <= 0.0 || !state.zoom.is_finite() || state.zoom <= 0.0 {
        return 0.0;
    }
    #[cfg(target_os = "windows")]
    {
        let live_scale = rune::popup::sanitize_scale_factor(cx.env().scale / state.zoom);
        if (live_scale - state.shadow_inset_scale).abs() > 1e-4
            && state.requested_shadow_inset > 0.0
        {
            // `PopupHost` presents `UpdateBufferScale` synchronously before `set_scale_factor` or
            // `poll_events` returns; mirror Win32's `uniform_shadow_bleed` pixel snap so the
            // transition frame never paints with stale padding (`sync_shadow_inset` reconciles
            // immediately afterward if clamped against `max_texture_dim`).
            let px = (state.requested_shadow_inset * live_scale).round().max(0.0);
            return if px == 0.0 { 0.0 } else { px / live_scale };
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = cx;
    state.shadow_inset
}

pub(super) fn popup_card_view(state: &PopupCardState, cx: &mut Cx<PopupCardState>) -> El {
    cx.zoom(state.zoom);
    cx.foreground(state.pal.text);
    let card = card_body(&state.content, &state.pal)
        .dir(state.dir)
        .w_full()
        .h_full();
    let inset = live_shadow_inset(state, cx);
    if inset > 0.0 {
        // `PopupHost` expands the transparent backing surface symmetrically by `inset`
        // window logical points while `cx.zoom` scales view points by `state.zoom`. Converting
        // back keeps the card aligned 1:1 with its logical placement and draws the shared
        // `p.floating` elevation unclipped without a native OS shadow/rim.
        col()
            .key("tab-preview-frame")
            .w_full()
            .h_full()
            .padding(inset / state.zoom)
            .transition(Transition::none())
            .motion(Spring::NONE)
            .child(card.elevate(state.pal.floating))
    } else {
        // Opaque WSI fallback (or uncomposited X11 with `shadow_insets == 0.0`) clips outer
        // shadows; keep a soft inset hairline ring from the shared `p.floating` ring token.
        let ring = state.pal.floating[2].color;
        card.box_shadow(Pal::ring_in(ring.alpha(ring.a * 0.5)))
    }
}

#[derive(Clone)]
pub(super) struct DesiredNativePopup {
    pub(super) tab: String,
    pub(super) anchor: String,
    pub(super) placement: PopupPlacement,
    pub(super) window_scale: f32,
    pub(super) card: PopupCardState,
}

#[cfg(feature = "perf-monitor")]
impl DesiredNativePopup {
    pub(super) fn heap_bytes(&self) -> usize {
        self.tab
            .capacity()
            .saturating_add(self.anchor.capacity())
            .saturating_add(self.card.heap_bytes())
    }
}

#[derive(Clone, Default)]
pub(super) enum StagedState {
    #[default]
    Idle,
    Dirty(Box<DesiredNativePopup>),
    DirtyDismiss,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<StagedState>() <= 16);

#[cfg(feature = "perf-monitor")]
impl StagedState {
    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Self::Idle | Self::DirtyDismiss => 0,
            Self::Dirty(d) => {
                std::mem::size_of::<DesiredNativePopup>().saturating_add(d.heap_bytes())
            }
        }
    }
}

/// Deferred parent-App reaction queued by `on_frame_drawn` (which has `&App`, not `&mut App` /
/// `&mut Tx`) and drained on the immediately woken `poll`.
#[derive(Clone, Default)]
pub(super) enum DeferredParentReaction {
    #[default]
    None,
    Redraw,
    RestTab {
        tab: String,
        redraw: bool,
    },
}

impl DeferredParentReaction {
    pub(super) fn record(&mut self, redraw: bool, rest_tab: Option<String>) {
        match (std::mem::take(self), redraw, rest_tab) {
            (Self::None, false, None) => *self = Self::None,
            (Self::None | Self::Redraw, true, None) => *self = Self::Redraw,
            (Self::Redraw, false, None) => *self = Self::Redraw,
            (prev, r, Some(tab)) => {
                let prev_redraw = matches!(prev, Self::Redraw | Self::RestTab { redraw: true, .. });
                *self = Self::RestTab {
                    tab,
                    redraw: prev_redraw || r,
                };
            }
            (
                Self::RestTab {
                    tab,
                    redraw: prev_r,
                },
                r,
                None,
            ) => {
                *self = Self::RestTab {
                    tab,
                    redraw: prev_r || r,
                };
            }
        }
    }

    pub(super) const fn is_pending(&self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RetryWake {
    #[default]
    Idle,
    Armed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RetryWakeEffect {
    None,
    WakeAt(f64),
    Cancel,
}

pub(super) fn step_retry_wake(state: &mut RetryWake, deadline: Option<f64>) -> RetryWakeEffect {
    match (*state, deadline) {
        (_, Some(due)) => {
            *state = RetryWake::Armed;
            RetryWakeEffect::WakeAt(due)
        }
        (RetryWake::Armed, None) => {
            *state = RetryWake::Idle;
            RetryWakeEffect::Cancel
        }
        (RetryWake::Idle, None) => RetryWakeEffect::None,
    }
}
