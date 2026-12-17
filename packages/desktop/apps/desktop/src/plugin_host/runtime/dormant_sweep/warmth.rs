//! Active-window dormancy cadence and per-plugin warmth state machines plus [`ActiveSleep`] storage.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

/// Active-window dormancy check cadence (seconds). Piggybacks on existing polls with zero idle wakes.
const ACTIVE_SWEEP_SECS: f64 = 20.0;
/// Grace window (seconds) a running bundled plugin stays completely unused before sleeping.
const COLD_AFTER_SECS: f64 = 45.0;
/// Re-waking within this window after active sleep doubles that plugin's cooldown to prevent ping-pong.
const PING_PONG_SECS: f64 = 15.0;
/// Upper bound (seconds) on active-sleep backoff cooldown.
const MAX_COOLDOWN_SECS: f64 = 960.0;

/// Explicit cadence state machine for periodic active-window dormancy checks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum SweepPhase {
    #[default]
    Idle,
    Armed { armed_at: f64, due: f64 },
}

pub(super) enum SweepEvent {
    Poll(f64),
    Reset,
}

pub(super) enum SweepEffect {
    None,
    Check,
}

pub(super) fn step_sweep(state: &mut SweepPhase, event: SweepEvent) -> SweepEffect {
    match (*state, event) {
        (_, SweepEvent::Reset) => {
            *state = SweepPhase::Idle;
            SweepEffect::None
        }
        (SweepPhase::Armed { armed_at, due }, SweepEvent::Poll(now)) if now >= armed_at => {
            if now + 1e-6 >= due {
                *state = SweepPhase::Armed { armed_at: now, due: now + ACTIVE_SWEEP_SECS };
                SweepEffect::Check
            } else {
                SweepEffect::None
            }
        }
        // First poll or clock moved backwards (e.g. story reset): arm cleanly instead of stalling.
        (_, SweepEvent::Poll(now)) => {
            *state = SweepPhase::Armed { armed_at: now, due: now + ACTIVE_SWEEP_SECS };
            SweepEffect::None
        }
    }
}

/// Explicit per-plugin idle warmth state machine for active-window dormancy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Warmth {
    Warm { since: f64, cooldown: f64 },
    Slept { at: f64, cooldown: f64 },
}

pub(super) enum WarmthEvent {
    Started(f64),
    InUse(f64),
    IdleCheck(f64),
    Slept(f64),
}

pub(super) enum WarmthEffect {
    Keep,
    Eligible(f64),
}

pub(super) fn step_warmth(state: Option<Warmth>, event: WarmthEvent) -> (Warmth, WarmthEffect) {
    let prev_cd = match state {
        Some(Warmth::Warm { cooldown, .. } | Warmth::Slept { cooldown, .. }) => cooldown,
        None => COLD_AFTER_SECS,
    };
    match (state, event) {
        (Some(Warmth::Slept { at, cooldown }), WarmthEvent::Started(now))
            if now >= at && now - at < PING_PONG_SECS =>
        {
            (Warmth::Warm { since: now, cooldown: (cooldown * 2.0).min(MAX_COOLDOWN_SECS) }, WarmthEffect::Keep)
        }
        (Some(Warmth::Warm { cooldown, .. }), WarmthEvent::InUse(now)) => {
            (Warmth::Warm { since: now, cooldown }, WarmthEffect::Keep)
        }
        (Some(Warmth::Warm { since, cooldown }), WarmthEvent::IdleCheck(now)) if now >= since => {
            let eff = if now - since + 1e-6 >= cooldown {
                WarmthEffect::Eligible(since)
            } else {
                WarmthEffect::Keep
            };
            (Warmth::Warm { since, cooldown }, eff)
        }
        (_, WarmthEvent::Slept(now)) => {
            (Warmth::Slept { at: now, cooldown: prev_cd }, WarmthEffect::Keep)
        }
        (_, WarmthEvent::Started(now) | WarmthEvent::InUse(now) | WarmthEvent::IdleCheck(now)) => {
            (Warmth::Warm { since: now, cooldown: COLD_AFTER_SECS }, WarmthEffect::Keep)
        }
    }
}

#[cfg(feature = "perf-monitor")]
pub(super) fn btree_key_bytes<V>(map: &BTreeMap<String, V>) -> usize {
    map.keys().fold(
        map.len().saturating_mul(std::mem::size_of::<(String, V)>()),
        |acc, k| acc.saturating_add(k.capacity()),
    )
}

/// Interior-mutable sweep cadence and per-plugin warmth table embedded in [`super::super::dormant::Dormant`]
/// so periodic reads and observations never dirty `Tracked<PluginHost>`.
#[derive(Default)]
pub(in super::super) struct ActiveSleep {
    pub(super) sweep: Cell<SweepPhase>,
    pub(super) warmth: RefCell<BTreeMap<String, Warmth>>,
    /// Per-plugin cached `(session_id, own_transcript_version, has_matching_code_block)`.
    pub(super) code_block_cache: RefCell<BTreeMap<String, (String, u64, bool)>>,
    /// Confirmed no-goal `(server_id, session_id)` state machine for dormant `goal`.
    pub(in super::super) goal_empty: RefCell<super::super::event_wakes::GoalDormancy>,
    /// Invalidation epoch for `goal_empty` (guards in-flight `opencode.goal/get` RPC replies).
    pub(in super::super) goal_epoch: Cell<u64>,
    /// `(server_id, composer_directory)` scope for each plugin's retained model badges / Go usage.
    pub(in super::super) badge_scopes: RefCell<BTreeMap<String, (String, String)>>,
}

impl ActiveSleep {
    fn note_warmth(&self, id: &str, event: WarmthEvent) {
        let mut map = self.warmth.borrow_mut();
        // A known plugin steps in place: only its first note allocates the owned key.
        if let Some(slot) = map.get_mut(id) {
            *slot = step_warmth(Some(*slot), event).0;
        } else {
            map.insert(id.to_owned(), step_warmth(None, event).0);
        }
    }

    pub(in super::super) fn note_started(&self, id: &str, now: f64) {
        self.note_warmth(id, WarmthEvent::Started(now));
    }

    pub(in super::super) fn note_in_use(&self, id: &str, now: f64) {
        self.note_warmth(id, WarmthEvent::InUse(now));
    }

    pub(in super::super) fn note_slept(&self, id: &str, now: f64) {
        self.note_warmth(id, WarmthEvent::Slept(now));
    }

    pub(in super::super) fn forget(&self, id: &str) {
        self.warmth.borrow_mut().remove(id);
        self.code_block_cache.borrow_mut().remove(id);
        self.badge_scopes.borrow_mut().remove(id);
        if id == "goal" {
            self.goal_epoch.set(self.goal_epoch.get().wrapping_add(1));
            self.goal_empty.borrow_mut().step(super::super::event_wakes::GoalEvent::Clear);
        }
    }

    pub(crate) fn clear_badge_scope(&self, id: &str) {
        self.badge_scopes.borrow_mut().remove(id);
    }

    pub(super) fn reset_sweep(&self) {
        let mut phase = self.sweep.get();
        step_sweep(&mut phase, SweepEvent::Reset);
        self.sweep.set(phase);
    }

    #[cfg(feature = "perf-monitor")]
    pub(in super::super) fn estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        if let Ok(w) = self.warmth.try_borrow() {
            total = total.saturating_add(btree_key_bytes(&w));
        }
        if let Ok(cb) = self.code_block_cache.try_borrow() {
            total = total.saturating_add(btree_key_bytes(&cb));
            for (sid, _, _) in cb.values() {
                total = total.saturating_add(sid.capacity());
            }
        }
        if let Ok(ge) = self.goal_empty.try_borrow() {
            total = total.saturating_add(ge.estimated_bytes());
        }
        if let Ok(bs) = self.badge_scopes.try_borrow() {
            total = total.saturating_add(super::super::event_wakes::badge_scopes_bytes(&bs));
        }
        total
    }
}
