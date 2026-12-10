//! Pure explicit state machine, placement geometry, and retained card view for the native floating
//! session-tab hover preview card.

#![forbid(unsafe_code)]

use std::sync::Arc;

use opencode_ui::palette::Pal;
use rune::machine::{Attempt, Effects, Seq};
use rune::popup::{
    PopupAnchorEdge, PopupAnchorRect, PopupDismissReason, PopupFallbackReason, PopupGrabPolicy,
    PopupGravity, PopupId, PopupPlacement, PopupSpec,
};
use rune::{Cx, Direction, El};

use super::card::{
    ANCHOR_GAP, CardContent, GAP, INNER_W, PAD, PROJECT, SERVER, TITLE, W, card_body,
};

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

    pub(super) fn heap_bytes(&self) -> usize {
        self.content.heap_bytes()
    }
}

pub(super) fn popup_card_view(state: &PopupCardState, cx: &mut Cx<PopupCardState>) -> El {
    cx.zoom(state.zoom);
    cx.foreground(state.pal.text);
    card_body(&state.content, &state.pal)
        .dir(state.dir)
        .w_full()
        .h_full()
        .box_shadow(Pal::ring_in(state.pal.floating[2].color))
}

#[derive(Clone)]
pub(super) struct DesiredNativePopup {
    pub(super) tab: String,
    pub(super) anchor: String,
    pub(super) placement: PopupPlacement,
    pub(super) window_scale: f32,
    pub(super) card: PopupCardState,
}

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

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PlacementSync {
    Synced(PopupPlacement),
    DeferredUntilPlaced(PopupPlacement),
}

impl PlacementSync {
    pub(super) const fn latest(self) -> PopupPlacement {
        match self {
            Self::Synced(p) | Self::DeferredUntilPlaced(p) => p,
        }
    }
}

#[derive(Clone)]
pub(super) struct OpeningPopup {
    pub(super) attempt: Attempt,
    pub(super) tab: String,
    pub(super) anchor: String,
    pub(super) placement: PopupPlacement,
    pub(super) card: PopupCardState,
}

#[derive(Clone)]
pub(super) struct NativePopup {
    pub(super) attempt: Attempt,
    pub(super) popup_id: PopupId,
    pub(super) tab: String,
    pub(super) anchor: String,
    pub(super) placement: PlacementSync,
    pub(super) card: PopupCardState,
}

#[derive(Clone)]
pub(super) struct FallbackPopup {
    pub(super) tab: String,
    pub(super) anchor: String,
    pub(super) reason: PopupFallbackReason,
}

/// Explicit state machine owning the native floating `PopupHost` card for one parent window.
#[derive(Clone, Default)]
pub(super) enum FloatingState {
    #[default]
    Closed,
    Opening(Box<OpeningPopup>),
    Native(Box<NativePopup>),
    Fallback(Box<FallbackPopup>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FloatingState>() <= 16);

impl FloatingState {
    pub(super) fn matches_desired(&self, desired: &DesiredNativePopup) -> bool {
        match self {
            Self::Native(n) => {
                n.tab == desired.tab
                    && n.anchor == desired.anchor
                    && n.placement.latest() == desired.placement
                    && n.card.same_visual(&desired.card)
            }
            Self::Opening(o) => {
                o.tab == desired.tab
                    && o.anchor == desired.anchor
                    && o.placement == desired.placement
                    && o.card.same_visual(&desired.card)
            }
            Self::Closed | Self::Fallback(_) => false,
        }
    }

    pub(super) fn is_fallback_for(&self, tab: &str, anchor: &str) -> bool {
        matches!(self, Self::Fallback(f) if f.tab == tab && f.anchor == anchor)
    }

    pub(super) fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }

    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Self::Closed => 0,
            Self::Opening(o) => std::mem::size_of::<OpeningPopup>()
                .saturating_add(o.tab.capacity())
                .saturating_add(o.anchor.capacity())
                .saturating_add(o.card.heap_bytes()),
            Self::Native(n) => std::mem::size_of::<NativePopup>()
                .saturating_add(n.tab.capacity())
                .saturating_add(n.anchor.capacity())
                .saturating_add(n.card.heap_bytes()),
            Self::Fallback(f) => {
                let _ = &f.reason;
                std::mem::size_of::<FallbackPopup>()
                    .saturating_add(f.tab.capacity())
                    .saturating_add(f.anchor.capacity())
            }
        }
    }
}

pub(super) enum FloatingEvent<'a> {
    SyncTarget(Option<&'a DesiredNativePopup>),
    SyncPreviewed(Option<(&'a str, &'a str)>),
    Dismiss,
    OpenAccepted {
        attempt: Attempt,
        popup_id: PopupId,
    },
    OpenDeclined {
        attempt: Attempt,
        reason: PopupFallbackReason,
    },
    RepositionNotMapped {
        attempt: Attempt,
        popup_id: PopupId,
    },
    RepositionRejected {
        attempt: Attempt,
        popup_id: PopupId,
    },
    Placed {
        popup_id: PopupId,
    },
    SurfaceFallback {
        popup_id: PopupId,
        reason: PopupFallbackReason,
    },
    HostDismissed {
        popup_id: PopupId,
        reason: PopupDismissReason,
    },
}

pub(super) enum FloatingEffect {
    OpenPopup {
        attempt: Attempt,
        placement: PopupPlacement,
        card: PopupCardState,
    },
    UpdateCard {
        popup_id: PopupId,
        card: PopupCardState,
    },
    Reposition {
        attempt: Attempt,
        popup_id: PopupId,
        placement: PopupPlacement,
    },
    DismissPopup(PopupId),
    RequestParentRedraw,
    RestHoveredTab(String),
}

pub(super) fn step_floating(
    seq: &mut Seq,
    state: &mut FloatingState,
    event: FloatingEvent<'_>,
) -> Effects<FloatingEffect> {
    match event {
        FloatingEvent::Dismiss | FloatingEvent::SyncTarget(None) => match std::mem::take(state) {
            FloatingState::Native(n) => Effects::one(FloatingEffect::DismissPopup(n.popup_id)),
            FloatingState::Closed | FloatingState::Opening(_) | FloatingState::Fallback(_) => {
                Effects::none()
            }
        },
        FloatingEvent::SyncPreviewed(active) => {
            let keep = match (&*state, active) {
                (FloatingState::Closed, _) => return Effects::none(),
                (FloatingState::Opening(o), Some((want_tab, want_anchor))) => {
                    o.tab == want_tab && o.anchor == want_anchor
                }
                (FloatingState::Native(n), Some((want_tab, want_anchor))) => {
                    n.tab == want_tab && n.anchor == want_anchor
                }
                (FloatingState::Fallback(f), Some((want_tab, want_anchor))) => {
                    f.tab == want_tab && f.anchor == want_anchor
                }
                (_, None) => false,
            };
            if keep {
                Effects::none()
            } else {
                step_floating(seq, state, FloatingEvent::Dismiss)
            }
        }
        FloatingEvent::SyncTarget(Some(desired)) => {
            if state.is_fallback_for(&desired.tab, &desired.anchor)
                || state.matches_desired(desired)
            {
                return Effects::none();
            }
            if let FloatingState::Native(n) = state
                && n.tab == desired.tab
                && n.anchor == desired.anchor
            {
                let mut effects = Effects::none();
                if !n.card.same_visual(&desired.card) {
                    n.card = desired.card.clone();
                    effects.push(FloatingEffect::UpdateCard {
                        popup_id: n.popup_id,
                        card: desired.card.clone(),
                    });
                }
                if n.placement.latest() != desired.placement {
                    n.placement = PlacementSync::Synced(desired.placement);
                    effects.push(FloatingEffect::Reposition {
                        attempt: n.attempt,
                        popup_id: n.popup_id,
                        placement: desired.placement,
                    });
                }
                return effects;
            }
            let mut effects = Effects::none();
            if let FloatingState::Native(n) = state {
                effects.push(FloatingEffect::DismissPopup(n.popup_id));
            }
            let attempt = seq.next();
            *state = FloatingState::Opening(Box::new(OpeningPopup {
                attempt,
                tab: desired.tab.clone(),
                anchor: desired.anchor.clone(),
                placement: desired.placement,
                card: desired.card.clone(),
            }));
            effects.push(FloatingEffect::OpenPopup {
                attempt,
                placement: desired.placement,
                card: desired.card.clone(),
            });
            effects
        }
        FloatingEvent::OpenAccepted { attempt, popup_id } => {
            let is_match = matches!(state, FloatingState::Opening(o) if o.attempt == attempt);
            if !is_match {
                return Effects::one(FloatingEffect::DismissPopup(popup_id));
            }
            if let FloatingState::Opening(opening) = std::mem::take(state) {
                let OpeningPopup {
                    tab,
                    anchor,
                    placement,
                    card,
                    ..
                } = *opening;
                *state = FloatingState::Native(Box::new(NativePopup {
                    attempt,
                    popup_id,
                    tab,
                    anchor,
                    placement: PlacementSync::Synced(placement),
                    card,
                }));
            }
            Effects::none()
        }
        FloatingEvent::OpenDeclined { attempt, reason } => {
            let is_match = matches!(state, FloatingState::Opening(o) if o.attempt == attempt);
            if !is_match {
                return Effects::none();
            }
            if let FloatingState::Opening(opening) = std::mem::take(state) {
                let OpeningPopup { tab, anchor, .. } = *opening;
                *state = FloatingState::Fallback(Box::new(FallbackPopup {
                    tab,
                    anchor,
                    reason,
                }));
                return Effects::one(FloatingEffect::RequestParentRedraw);
            }
            Effects::none()
        }
        FloatingEvent::RepositionNotMapped { attempt, popup_id } => {
            if let FloatingState::Native(n) = state
                && n.attempt == attempt
                && n.popup_id == popup_id
            {
                n.placement = PlacementSync::DeferredUntilPlaced(n.placement.latest());
            }
            Effects::none()
        }
        FloatingEvent::RepositionRejected { attempt, popup_id } => {
            let is_match = matches!(
                state,
                FloatingState::Native(n) if n.attempt == attempt && n.popup_id == popup_id
            );
            if !is_match {
                return Effects::none();
            }
            if let FloatingState::Native(native) = std::mem::take(state) {
                let NativePopup {
                    tab,
                    anchor,
                    placement,
                    card,
                    ..
                } = *native;
                let latest = placement.latest();
                let next_attempt = seq.next();
                *state = FloatingState::Opening(Box::new(OpeningPopup {
                    attempt: next_attempt,
                    tab,
                    anchor,
                    placement: latest,
                    card: card.clone(),
                }));
                return Effects::two(
                    FloatingEffect::DismissPopup(popup_id),
                    FloatingEffect::OpenPopup {
                        attempt: next_attempt,
                        placement: latest,
                        card,
                    },
                );
            }
            Effects::none()
        }
        FloatingEvent::Placed { popup_id } => {
            if let FloatingState::Native(n) = state
                && n.popup_id == popup_id
                && let PlacementSync::DeferredUntilPlaced(latest) = n.placement
            {
                let attempt = n.attempt;
                n.placement = PlacementSync::Synced(latest);
                return Effects::one(FloatingEffect::Reposition {
                    attempt,
                    popup_id,
                    placement: latest,
                });
            }
            Effects::none()
        }
        FloatingEvent::SurfaceFallback { popup_id, reason } => {
            let is_match = matches!(state, FloatingState::Native(n) if n.popup_id == popup_id);
            if !is_match {
                return Effects::none();
            }
            if let FloatingState::Native(native) = std::mem::take(state) {
                let NativePopup { tab, anchor, .. } = *native;
                *state = FloatingState::Fallback(Box::new(FallbackPopup {
                    tab,
                    anchor,
                    reason,
                }));
                return Effects::one(FloatingEffect::RequestParentRedraw);
            }
            Effects::none()
        }
        FloatingEvent::HostDismissed { popup_id, reason } => {
            let is_match = matches!(state, FloatingState::Native(n) if n.popup_id == popup_id);
            if !is_match {
                return Effects::none();
            }
            if let FloatingState::Native(native) = std::mem::take(state) {
                let NativePopup { tab, anchor, .. } = *native;
                if matches!(
                    reason,
                    PopupDismissReason::SurfaceFailed | PopupDismissReason::GrabRejected
                ) {
                    *state = FloatingState::Fallback(Box::new(FallbackPopup {
                        tab,
                        anchor,
                        reason: PopupFallbackReason::SurfaceCreationFailed,
                    }));
                    return Effects::one(FloatingEffect::RequestParentRedraw);
                }
                let _ = seq.next();
                if reason != PopupDismissReason::Programmatic {
                    return Effects::one(FloatingEffect::RestHoveredTab(tab));
                }
            }
            Effects::none()
        }
    }
}

pub(super) fn build_spec(placement: PopupPlacement) -> PopupSpec {
    PopupSpec::new(placement)
        .grab(PopupGrabPolicy::None)
        .passive(true)
        .return_focus_on_dismiss(false)
        .dismiss_on_escape(false)
        .dismiss_on_outside_click(true)
        .dismiss_on_parent_deactivate(true)
}

pub(super) fn measure_card_view_size(content: &CardContent, dir: Direction) -> (f32, f32) {
    let wrap = rune::text::RichLayoutOptions::new()
        .wrap_anywhere()
        .direction(dir);
    let project_h = (!content.project.is_empty())
        .then(|| rune::text::measure_with(&content.project, &[], PROJECT, Some(INNER_W), wrap).1);
    let title_h = (!content.title.is_empty())
        .then(|| rune::text::measure_with(&content.title, &[], TITLE, Some(INNER_W), wrap).1);
    let header_h = match (project_h, title_h) {
        (Some(p), Some(t)) => p + GAP + t,
        (Some(p), None) => p,
        (None, Some(t)) => t,
        (None, None) => 0.0,
    };
    let mut total_h = PAD * 2.0 + header_h;
    if !content.detail.is_empty() {
        total_h +=
            GAP + rune::text::measure_with(&content.detail, &[], PROJECT, Some(INNER_W), wrap).1;
    }
    if let Some(server) = &content.server {
        total_h += GAP + rune::text::measure(server, &[], SERVER, None).1;
    }
    (W, total_h.max(1.0))
}

pub(super) fn build_placement(
    anchor_view: [f32; 4],
    card_view_size: (f32, f32),
    win_view_size: (f32, f32),
    zoom: f32,
    vertical: bool,
    dir: Direction,
) -> Option<PopupPlacement> {
    if !anchor_view.iter().all(|v| v.is_finite())
        || anchor_view[2] <= 0.0
        || anchor_view[3] <= 0.0
        || !zoom.is_finite()
        || zoom <= 0.0
    {
        return None;
    }
    let anchor_rect = PopupAnchorRect::new(
        anchor_view[0] * zoom,
        anchor_view[1] * zoom,
        anchor_view[2] * zoom,
        anchor_view[3] * zoom,
    );
    let size = (
        (card_view_size.0 * zoom).ceil().max(1.0),
        (card_view_size.1 * zoom).ceil().max(1.0),
    );
    let gap = (ANCHOR_GAP * zoom).max(0.0);
    let rtl = dir.is_rtl();
    let mut placement = match (vertical, rtl) {
        (true, false) => PopupPlacement::right_of(anchor_rect, size, gap),
        (true, true) => PopupPlacement::left_of(anchor_rect, size, gap),
        (false, false) => PopupPlacement::below(anchor_rect, size, gap),
        (false, true) => PopupPlacement::new(anchor_rect, size)
            .anchor(PopupAnchorEdge::BottomRight)
            .gravity(PopupGravity::BottomLeft)
            .gap_xy(0.0, gap),
    }
    .reactive(true);
    let (pw, ph) = (win_view_size.0 * zoom, win_view_size.1 * zoom);
    if pw.is_finite() && ph.is_finite() && pw > 0.0 && ph > 0.0 {
        placement = placement.parent_size(pw, ph);
    }
    placement.is_valid().then_some(placement)
}
