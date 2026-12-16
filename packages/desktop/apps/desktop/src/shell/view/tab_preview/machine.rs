//! Pure explicit state machine, placement geometry, and retained card view for the native floating
//! session-tab hover preview card.

#![forbid(unsafe_code)]

use std::sync::Arc;

use opencode_ui::palette::{Elevate as _, Pal};
use rune::popup::PopupPlacement;
use rune::{Cx, Direction, El, col};

use super::card::{CardContent, NATIVE_ELEVATION_PAD, card_body};

mod floating_state;
mod geometry;

pub(super) use floating_state::{FloatingEffect, FloatingEvent, FloatingState, step_floating};
pub(super) use geometry::{build_placement, build_spec, measure_card_view_size};

#[derive(Clone)]
pub(super) struct PopupCardState {
    pub(super) content: CardContent,
    pub(super) pal: Arc<Pal>,
    pub(super) srgb_blend: bool,
    pub(super) zoom: f32,
    pub(super) dir: Direction,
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

pub(super) fn popup_card_view(state: &PopupCardState, cx: &mut Cx<PopupCardState>) -> El {
    cx.zoom(state.zoom);
    cx.foreground(state.pal.text);
    // Match the in-window fallback (`.elevate(p.floating)`). The native panel clips outer
    // shadows, so a transparent pad gives those drops room inside the surface instead of the
    // old inset-ring recipe that stacked with AppKit's panel rim into a hard dark outline.
    col()
        .key("tab-preview-native-chrome")
        .w_full()
        .h_full()
        .padding(NATIVE_ELEVATION_PAD)
        .child(
            card_body(&state.content, &state.pal)
                .dir(state.dir)
                .w_full()
                .h_full()
                .elevate(state.pal.floating),
        )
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
    Dirty(DesiredNativePopup),
    DirtyDismiss,
}

#[cfg(feature = "perf-monitor")]
impl StagedState {
    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Self::Idle | Self::DirtyDismiss => 0,
            Self::Dirty(d) => d.heap_bytes(),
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
