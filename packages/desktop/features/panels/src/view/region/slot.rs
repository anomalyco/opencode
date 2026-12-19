//! Explicit slot-width flight state machine for the side region and chat header slot.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune::{AnimExt as _, El};

use super::super::SIDE_SPRING;
use crate::host::PanelsHost;
use crate::resize::{SlotFlight, SlotMotion, SlotPhase};

pub(crate) const SLOT_EPS: f32 = 0.5;

#[derive(Clone, Copy)]
pub(super) enum SlotAxis {
    Width,
    Height,
}

pub(super) enum SlotEvent {
    View {
        target: f32,
        animate: bool,
        dragging: bool,
        reduced: bool,
        session: u64,
    },
    Armed(u64),
    Mounted(u64),
    Completed(u64),
}

enum WidthUpdate {
    Keep,
    Snap(f32),
    Set(f32),
}

struct SlotEffects {
    width: WidthUpdate,
    settled: bool,
}

fn step_slot_phase(phase: &mut SlotPhase, event: SlotEvent) -> SlotEffects {
    use SlotPhase::{Arming, Dragging, Flying, Resting};
    use WidthUpdate::{Keep, Set, Snap};
    let prev = *phase;
    let (next, width) = match event {
        SlotEvent::Armed(token) => match prev {
            Arming(f) if f.token == token => (Flying(f), Set(f.target)),
            _ => (prev, Keep),
        },
        // On first attachment the slot is Arming. A *new* mount during Flying
        // has no spring to finish: the previous node took its callback with it.
        SlotEvent::Mounted(token) | SlotEvent::Completed(token) => match prev {
            Flying(f) if f.token == token => (Resting(f.target), Keep),
            _ => (prev, Keep),
        },
        SlotEvent::View {
            dragging: true,
            target,
            ..
        } => (Dragging, Snap(target)),
        SlotEvent::View {
            reduced: true,
            target,
            ..
        } => (Resting(target), Snap(target)),
        SlotEvent::View {
            target,
            animate,
            session,
            ..
        } => {
            let flight = |from| {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let token = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                SlotFlight {
                    from,
                    target,
                    token,
                    session,
                }
            };
            match prev {
                Arming(f) | Flying(f) if f.session != session => (Resting(target), Snap(target)),
                Arming(f) | Flying(f) if (target - f.target).abs() <= SLOT_EPS => (prev, Keep),
                // Retarget the latched spring without seeding either endpoint.
                Flying(f) if animate => (Flying(flight(f.from)), Set(target)),
                Resting(from) | Arming(SlotFlight { from, .. })
                    if animate && (target - from).abs() > SLOT_EPS =>
                {
                    (Arming(flight(from)), Snap(from))
                }
                _ => (Resting(target), Snap(target)),
            }
        }
    };
    *phase = next;
    SlotEffects {
        width,
        settled: matches!(prev, Arming(_) | Flying(_)) && matches!(next, Resting(_) | Dragging),
    }
}

pub(super) fn dispatch_slot(
    motion: &SlotMotion,
    slot: &rune::Live<f32>,
    event: SlotEvent,
) -> SlotPhase {
    let mut phase = motion.phase.get();
    let effects = step_slot_phase(&mut phase, event);
    motion.phase.set(phase);
    match effects.width {
        WidthUpdate::Snap(w) => {
            slot.snap(w);
        }
        WidthUpdate::Set(w) => {
            slot.set(w);
        }
        WidthUpdate::Keep => {}
    }
    if effects.settled {
        rune::Tracked::touch(&motion.settled);
    }
    phase
}

pub(super) enum SlotWidthPrep {
    Ready(El),
    Flight { node: El, token: u64 },
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_slot(
    host: &dyn PanelsHost,
    node: El,
    axis: SlotAxis,
    slot: &rune::Live<f32>,
    motion: &Rc<SlotMotion>,
    target: f32,
    animate: bool,
    dragging: bool,
) -> SlotWidthPrep {
    // Navigation never inherits a previous session's in-flight width. Don't make
    // a parked session header depend on the window's route.
    let session = if animate
        || matches!(
            motion.phase.get(),
            SlotPhase::Arming(_) | SlotPhase::Flying(_)
        ) {
        let _paused = rune::tracked::Paused::new();
        let mut h = DefaultHasher::new();
        host.active_session_id().hash(&mut h);
        h.finish()
    } else {
        0
    };
    let next = dispatch_slot(
        motion,
        slot,
        SlotEvent::View {
            target,
            animate,
            dragging,
            session,
            reduced: host.reduced_motion() || opencode_ui::style::settled_software(),
        },
    );
    let token = match next {
        SlotPhase::Resting(size) => {
            return SlotWidthPrep::Ready(match axis {
                SlotAxis::Width => node.w(size),
                SlotAxis::Height => node.h(size),
            });
        }
        SlotPhase::Dragging => {
            return SlotWidthPrep::Ready(match axis {
                SlotAxis::Width => node.w(target).live_width(slot),
                SlotAxis::Height => node.h(target).live_height(slot),
            });
        }
        SlotPhase::Arming(f) | SlotPhase::Flying(f) => f.token,
    };

    rune::Tracked::token(&motion.settled).record();
    let binding = slot
        .smooth_with(SIDE_SPRING.completion(token))
        .rest_within(0.25);
    let mut node = match axis {
        SlotAxis::Width => node.live_width(binding),
        SlotAxis::Height => node.live_height(binding),
    };
    if matches!(next, SlotPhase::Arming(_)) {
        let armed_motion = Rc::clone(motion);
        let armed_live = slot.clone();
        node = node.on_layout_any(move |_, tx| {
            dispatch_slot(&armed_motion, &armed_live, SlotEvent::Armed(token));
            tx.live_only();
        });
    }
    SlotWidthPrep::Flight { node, token }
}
