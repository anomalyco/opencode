//! The native floating card as an explicit state machine: `step_floating` takes a
//! [`FloatingEvent`] and returns the [`FloatingEffect`]s the host runs.

use rune::machine::{Attempt, Effects, Seq};
use rune::popup::{PopupDismissReason, PopupFallbackReason, PopupId, PopupPlacement};

use super::{DesiredNativePopup, PopupCardState};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in super::super) enum PlacementSync {
    Synced(PopupPlacement),
    DeferredUntilPlaced(PopupPlacement),
}

impl PlacementSync {
    pub(in super::super) const fn latest(self) -> PopupPlacement {
        match self {
            Self::Synced(p) | Self::DeferredUntilPlaced(p) => p,
        }
    }
}

#[derive(Clone)]
pub(in super::super) struct OpeningPopup {
    pub(in super::super) attempt: Attempt,
    pub(in super::super) tab: String,
    pub(in super::super) anchor: String,
    pub(in super::super) placement: PopupPlacement,
    pub(in super::super) card: PopupCardState,
}

#[derive(Clone)]
pub(in super::super) struct NativePopup {
    pub(in super::super) attempt: Attempt,
    pub(in super::super) popup_id: PopupId,
    pub(in super::super) tab: String,
    pub(in super::super) anchor: String,
    pub(in super::super) placement: PlacementSync,
    pub(in super::super) card: PopupCardState,
}

#[derive(Clone)]
pub(in super::super) struct FallbackPopup {
    pub(in super::super) tab: String,
    pub(in super::super) anchor: String,
    #[cfg_attr(not(feature = "perf-monitor"), allow(dead_code))]
    pub(in super::super) reason: PopupFallbackReason,
}

/// Explicit state machine owning the native floating `PopupHost` card for one parent window.
#[derive(Clone, Default)]
pub(in super::super) enum FloatingState {
    #[default]
    Closed,
    Opening(Box<OpeningPopup>),
    Native(Box<NativePopup>),
    /// Live popup awaiting deferred teardown (`PopupHost::dismiss`) off the click/input frame,
    /// or resurrection via `SyncTarget(Some(_))` if another tab's preview opens first.
    Closing {
        popup_id: PopupId,
    },
    Fallback(Box<FallbackPopup>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FloatingState>() <= 16);

impl FloatingState {
    pub(in super::super) fn matches_desired(&self, desired: &DesiredNativePopup) -> bool {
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
            Self::Closed | Self::Closing { .. } | Self::Fallback(_) => false,
        }
    }

    pub(in super::super) fn is_fallback_for(&self, tab: &str, anchor: &str) -> bool {
        matches!(self, Self::Fallback(f) if f.tab == tab && f.anchor == anchor)
    }

    pub(in super::super) fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }

    pub(in super::super) fn is_closing(&self) -> bool {
        matches!(self, Self::Closing { .. })
    }

    #[cfg(feature = "perf-monitor")]
    pub(in super::super) fn heap_bytes(&self) -> usize {
        match self {
            Self::Closed | Self::Closing { .. } => 0,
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

pub(in super::super) enum FloatingEvent<'a> {
    SyncTarget(Option<&'a DesiredNativePopup>),
    SyncPreviewed(Option<(&'a str, &'a str)>),
    BeginClose,
    FlushClosing,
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

pub(in super::super) enum FloatingEffect {
    OpenPopup {
        attempt: Attempt,
        placement: PopupPlacement,
        card: Box<PopupCardState>,
    },
    UpdateCard {
        popup_id: PopupId,
        card: Box<PopupCardState>,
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

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FloatingEffect>() <= 96);

pub(in super::super) fn step_floating(
    seq: &mut Seq,
    state: &mut FloatingState,
    event: FloatingEvent<'_>,
) -> Effects<FloatingEffect> {
    match event {
        FloatingEvent::Dismiss | FloatingEvent::SyncTarget(None) => match std::mem::take(state) {
            FloatingState::Native(n) => Effects::one(FloatingEffect::DismissPopup(n.popup_id)),
            FloatingState::Closing { popup_id } => {
                Effects::one(FloatingEffect::DismissPopup(popup_id))
            }
            FloatingState::Closed | FloatingState::Opening(_) | FloatingState::Fallback(_) => {
                Effects::none()
            }
        },
        FloatingEvent::BeginClose => match std::mem::take(state) {
            FloatingState::Native(n) => {
                *state = FloatingState::Closing { popup_id: n.popup_id };
                Effects::none()
            }
            FloatingState::Closing { popup_id } => {
                *state = FloatingState::Closing { popup_id };
                Effects::none()
            }
            FloatingState::Closed | FloatingState::Opening(_) | FloatingState::Fallback(_) => {
                Effects::none()
            }
        },
        FloatingEvent::FlushClosing => match state {
            FloatingState::Closing { popup_id } => {
                let id = *popup_id;
                *state = FloatingState::Closed;
                Effects::one(FloatingEffect::DismissPopup(id))
            }
            _ => Effects::none(),
        },
        FloatingEvent::SyncPreviewed(active) => match (&*state, active) {
            (FloatingState::Closed, _) => Effects::none(),
            // Keep a live or closing popup alive across tab hops so `SyncTarget` retargets it
            // in place via `UpdateCard` + `Reposition` without tearing down the native surface.
            (FloatingState::Native(_) | FloatingState::Closing { .. }, Some(_)) => Effects::none(),
            (FloatingState::Opening(o), Some((want_tab, want_anchor)))
                if o.tab == want_tab && o.anchor == want_anchor =>
            {
                Effects::none()
            }
            (FloatingState::Fallback(f), Some((want_tab, want_anchor)))
                if f.tab == want_tab && f.anchor == want_anchor =>
            {
                Effects::none()
            }
            (_, None) => step_floating(seq, state, FloatingEvent::BeginClose),
            _ => step_floating(seq, state, FloatingEvent::Dismiss),
        },
        FloatingEvent::SyncTarget(Some(desired)) => {
            if state.is_fallback_for(&desired.tab, &desired.anchor)
                || state.matches_desired(desired)
            {
                return Effects::none();
            }
            if let FloatingState::Native(n) = state {
                n.tab.clone_from(&desired.tab);
                n.anchor.clone_from(&desired.anchor);
                let mut effects = Effects::none();
                if !n.card.same_visual(&desired.card) {
                    n.card = desired.card.clone();
                    effects.push(FloatingEffect::UpdateCard {
                        popup_id: n.popup_id,
                        card: Box::new(desired.card.clone()),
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
            if let FloatingState::Closing { popup_id } = state {
                let popup_id = *popup_id;
                let attempt = seq.next();
                *state = FloatingState::Native(Box::new(NativePopup {
                    attempt,
                    popup_id,
                    tab: desired.tab.clone(),
                    anchor: desired.anchor.clone(),
                    placement: PlacementSync::Synced(desired.placement),
                    card: desired.card.clone(),
                }));
                return Effects::two(
                    FloatingEffect::UpdateCard {
                        popup_id,
                        card: Box::new(desired.card.clone()),
                    },
                    FloatingEffect::Reposition {
                        attempt,
                        popup_id,
                        placement: desired.placement,
                    },
                );
            }
            let attempt = seq.next();
            *state = FloatingState::Opening(Box::new(OpeningPopup {
                attempt,
                tab: desired.tab.clone(),
                anchor: desired.anchor.clone(),
                placement: desired.placement,
                card: desired.card.clone(),
            }));
            Effects::one(FloatingEffect::OpenPopup {
                attempt,
                placement: desired.placement,
                card: Box::new(desired.card.clone()),
            })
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
                        card: Box::new(card),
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
            if matches!(state, FloatingState::Closing { popup_id: cur } if *cur == popup_id) {
                *state = FloatingState::Closed;
                return Effects::none();
            }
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
            if matches!(state, FloatingState::Closing { popup_id: cur } if *cur == popup_id) {
                *state = FloatingState::Closed;
                return Effects::none();
            }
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
