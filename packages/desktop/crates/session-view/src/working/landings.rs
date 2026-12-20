//! A new turn can seal a footer before its reply has landed. The footer
//! takes its own live binding with it. The next turn gets fresh ink.
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;

use rustc_hash::FxHashMap;

use super::{Fades, Handoff, LandingOwner, Working, fade, handoff::STALL};
use super::ops::WorkingOps;

#[derive(Default)]
pub(super) struct Landings {
    current: Option<Turn>,
    sealed: VecDeque<Sealed>,
}

pub(super) struct Turn {
    session: Box<str>,
    run: Box<str>,
    prompt: Box<str>,
    owner: Option<LandingOwner>,
}

struct Sealed {
    turn: Turn,
    key: String,
    fades: Fades,
    phase: Phase,
}

enum Phase {
    Waiting { height: Option<f32>, deadline: f64 },
    Showing { until: f64 },
}

impl Sealed {
    fn landed(&mut self, now: f64) {
        self.fades.footer.show(&self.key, true, now, false);
        self.phase = Phase::Showing { until: now + f64::from(self.fades.handoff_delay(now) + fade::FADE_IN) };
    }

    fn deadline(&self) -> f64 {
        match self.phase {
            Phase::Waiting { deadline, .. } => deadline,
            Phase::Showing { until } => until,
        }
    }
}

pub(super) enum Change {
    Same,
    Replace { current: Option<Turn>, seal: bool },
}

pub(super) fn bump_map(map: &mut FxHashMap<String, u64>, sid: &str) {
    if let Some(v) = map.get_mut(sid) {
        *v = v.wrapping_add(1);
    } else {
        map.insert(sid.to_owned(), 1);
    }
}

impl Landings {
    pub(super) fn has_session(&self, session: &str) -> bool {
        self.current.as_ref().is_some_and(|o| &*o.session == session)
            || self.sealed.iter().any(|s| &*s.turn.session == session)
    }

    pub(super) fn has_prunable(&self, keep: &dyn Fn(&str) -> bool) -> bool {
        self.current.as_ref().is_some_and(|o| !keep(&o.session))
            || self.sealed.iter().any(|s| !keep(&s.turn.session))
    }

    pub(super) fn session_stamp(&self, session: &str) -> u64 {
        if self.sealed.is_empty() { return 0; }
        let mut h = DefaultHasher::new();
        let mut any = false;
        for item in &self.sealed {
            if &*item.turn.session == session {
                any = true;
                (
                    item.turn.prompt.as_ref(),
                    item.fades.footer.id(),
                    item.fades.visible_mask(&item.key),
                    std::mem::discriminant(&item.phase),
                )
                    .hash(&mut h);
            }
        }
        if any { h.finish() } else { 0 }
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        if self.current.as_ref().is_some_and(|owner| !keep(&owner.session)) {
            self.current = None;
        }
        self.sealed.retain(|s| keep(&s.turn.session));
    }

    pub(super) fn bytes(&self) -> usize {
        let bytes = |t: &Turn| t.session.len() + t.run.len() + t.prompt.len() + t.owner.as_ref().map_or(0, |o|
            o.session.capacity() + o.run_key.capacity() + o.reply_id.capacity() + o.row_key.capacity());
        self.current.as_ref().map_or(0, bytes) + self.sealed.capacity() * size_of::<Sealed>()
            + self.sealed.iter().map(|s| bytes(&s.turn) + s.key.capacity() * 4 + s.fades.activity_bytes()).sum::<usize>()
    }
}

/// Whole-point rows: subpixel spring corrections don't restart the stall timer.
pub(super) fn progress(s: &dyn WorkingOps, owner: &LandingOwner) -> Option<f32> {
    s.ends().recall.marks(&owner.session).height(&owner.row_key).map(f32::round)
}

fn follows_session(s: &dyn WorkingOps, id: &str) -> bool {
    !(s.reduced_motion() || s.software_decorative_reduced())
        && s.active_session_id() == Some(id)
        && s.ends().at_end(id)
}

impl Working {
    fn handoff_turn(&self) -> Option<(&str, &str)> {
        match &self.handoff {
            Handoff::Idle => None,
            Handoff::Active { session, run_key } | Handoff::Settled { session, run_key } => Some((session, run_key)),
            Handoff::Settling { owner, .. } => Some((&owner.session, &owner.run_key)),
        }
    }

    pub(super) fn tracks_turn(&self, session: &str) -> bool {
        self.landings.current.as_ref().is_some_and(|t| &*t.session == session)
            || self.handoff_turn().is_some_and(|(sid, _)| sid == session)
    }

    pub(super) fn landing_change(
        &self, sid: Option<&str>, turn: Option<(&str, Option<&LandingOwner>, &str)>, live_or_draining: bool,
    ) -> Change {
        let old = self.landings.current.as_ref().map(|t| (&*t.session, &*t.run, t.owner.as_ref(), &*t.prompt));
        let next = sid.zip(turn).map(|(sid, (run, owner, prompt))| (sid, run, owner, prompt));
        let seal = old.zip(next).is_some_and(|(a, b)| a.0 == b.0 && a.3 != b.3);
        // A static Copy on a cold tab also sets its fade target. Visibility can
        // extend an existing landing, but can't start one on its own.
        let next = next.filter(|&(sid, run, _, prompt)| {
            live_or_draining || self.handoff_turn() == Some((sid, run))
                || (old.is_some_and(|(s, r, _, p)| (s, r, p) == (sid, run, prompt))
                    && self.fades.visible_for_turn(sid, run))
        });
        if old == next { return Change::Same; }
        let current = next.map(|(sid, run, owner, prompt)| Turn {
            session: sid.into(), run: run.into(), owner: owner.cloned(), prompt: prompt.into(),
        });
        Change::Replace { current, seal }
    }

    pub(super) fn landings_due(&self, s: &dyn WorkingOps, now: f64) -> bool {
        self.landings.sealed.iter().any(|item| {
            if !follows_session(s, &item.turn.session) || item.fades.due(now) { return true; }
            match item.phase {
                Phase::Showing { until } => now >= until,
                Phase::Waiting { height, deadline } => {
                    let Some(owner) = &item.turn.owner else { return true };
                    if s.line_hold().is_draining(&owner.session, &owner.reply_id) { return false; }
                    if now >= deadline { return true; }
                    let marks = s.ends().recall.marks(&owner.session);
                    marks.at_rest(&owner.row_key) || progress(s, owner) != height
                }
            }
        })
    }

    pub(super) fn advance_landings(&mut self, s: &dyn WorkingOps, now: f64, change: Change) -> bool {
        let pending = &mut self.landings;
        let transitions = &mut self.session_transitions;
        let mut changed = false;
        pending.sealed.retain_mut(|item| {
            if !follows_session(s, &item.turn.session) {
                bump_map(transitions, &item.turn.session);
                changed = true;
                return false;
            }
            if item.fades.settle(now) {
                bump_map(transitions, &item.turn.session);
                changed = true;
            }
            match &mut item.phase {
                Phase::Showing { until } => {
                    if now >= *until {
                        bump_map(transitions, &item.turn.session);
                        changed = true;
                        return false;
                    }
                }
                Phase::Waiting { deadline, height } => {
                    let Some(owner) = &item.turn.owner else { return false };
                    if s.line_hold().is_draining(&owner.session, &owner.reply_id) {
                        *deadline = now + STALL;
                        return true;
                    }
                    let marks = s.ends().recall.marks(&item.turn.session);
                    let drawn = progress(s, owner);
                    if *height != drawn {
                        *height = drawn;
                        *deadline = now + STALL;
                    }
                    if marks.at_rest(&owner.row_key) || now >= *deadline {
                        item.landed(now);
                        bump_map(transitions, &item.turn.session);
                        changed = true;
                    }
                }
            }
            true
        });
        let Change::Replace { current, seal } = change else { return changed };
        let previous = std::mem::replace(&mut pending.current, current);
        let from = previous.as_ref().map(|t| &*t.session);
        let to = pending.current.as_ref().map(|t| &*t.session);
        if from != to {
            for sid in from.into_iter().chain(to) {
                bump_map(transitions, sid);
            }
            changed = true;
        }
        if let Some(turn) = previous && seal && follows_session(s, &turn.session) {
            let key = format!("{}\0{}", turn.session, turn.run);
            let [working, interrupted, copy] = self.fades.visible_mask(&key);
            if working || interrupted || copy || s.turn_tail_extra_version(&turn.session).is_some_and(|(id, _)| id == &*turn.prompt) {
                // Move the Live sources, leaving the opening gate on the new lane.
                let fades = self.fades.take_tracks();
                fades.working.show(&key, false, now, false);
                let mut phase = Phase::Showing { until: now + f64::from(fades.handoff_delay(now) + fade::FADE_IN) };
                if let Some(owner) = &turn.owner {
                    let marks = s.ends().recall.marks(&turn.session);
                    if !copy && (s.line_hold().is_draining(&turn.session, &owner.reply_id) || !marks.at_rest(&owner.row_key)) {
                        phase = Phase::Waiting { height: progress(s, owner), deadline: now + STALL };
                    } else {
                        fades.footer.show(&key, true, now, false);
                    }
                }
                let item = Sealed { turn, key, fades, phase };
                // Only the recent tail can still be visible. Bound pending
                // effects even when replaying a burst of queued prompts.
                if pending.sealed.len() == 16
                    && let Some(evicted) = pending.sealed.pop_front()
                {
                    bump_map(transitions, &evicted.turn.session);
                }
                bump_map(transitions, &item.turn.session);
                pending.sealed.push_back(item);
                return true;
            }
        }
        changed
    }

    fn sealed_turn(&self, session: &str, turn: &str) -> Option<&Sealed> {
        self.landings.sealed.iter().find(|s| &*s.turn.session == session && &*s.turn.prompt == turn)
    }

    pub(crate) fn needs_hint_footer(&self, session: &str, turn: &str) -> bool {
        self.sealed_turn(session, turn).is_some_and(|s| s.turn.owner.is_none())
    }

    pub(crate) fn sealed_footer(&self, session: &str, row: &str) -> Option<(&Fades, &str, bool)> {
        let item = self.sealed_turn(session, row.strip_prefix("tail-")?)?;
        Some((&item.fades, &item.key, matches!(item.phase, Phase::Showing { .. })))
    }

    pub(crate) fn sealed_footer_id(&self, session: &str, row: &str) -> Option<(NonZeroU64, bool, [bool; 3])> {
        self.sealed_footer(session, row).map(|(f, k, landed)| (f.footer.id(), landed, f.visible_mask(k)))
    }

    pub(super) fn release_sealed(&mut self, owner: &LandingOwner, now: f64) -> bool {
        let Some(item) = self.landings.sealed.iter_mut().find(|s| s.turn.owner.as_ref() == Some(owner) && matches!(s.phase, Phase::Waiting { .. })) else { return false };
        item.landed(now);
        self.bump_session(&owner.session);
        true
    }

    pub(super) fn release_resting_sealed(&mut self, s: &dyn WorkingOps, now: f64) -> bool {
        let transitions = &mut self.session_transitions;
        let mut any = false;
        for item in &mut self.landings.sealed {
            if matches!(item.phase, Phase::Waiting { .. })
                && let Some(owner) = &item.turn.owner
                && !s.line_hold().is_draining(&owner.session, &owner.reply_id)
                && s.ends().recall.marks(&item.turn.session).at_rest(&owner.row_key)
            {
                item.landed(now);
                bump_map(transitions, &item.turn.session);
                any = true;
            }
        }
        any
    }

    pub(super) fn waiting(&self) -> impl Iterator<Item = &LandingOwner> {
        let active = match &self.handoff {
            Handoff::Settling { owner, .. } => Some(owner),
            _ => None,
        };
        active.into_iter().chain(self.landings.sealed.iter().filter_map(|s| matches!(s.phase, Phase::Waiting { .. }).then_some(s.turn.owner.as_ref()).flatten()))
    }

    pub(crate) fn waiting_for_reply(&self, session: &str, reply: &str) -> bool {
        self.waiting().any(|o| o.session == session && o.reply_id == reply)
    }

    pub fn settling_owner(&self, owner: &LandingOwner) -> bool {
        self.waiting().any(|o| o == owner)
    }

    pub fn is_settling_row_key(&self, session: &str, row_key: &str) -> bool {
        self.waiting().any(|o| o.session == session && o.row_key == row_key)
    }

    pub fn settling_row_key(&self, session: &str) -> Option<&str> {
        self.waiting().find(|o| o.session == session).map(|o| o.row_key.as_str())
    }

    /// Order-independent stamp of row keys currently waiting to land for `session` (`0` in O(1)
    /// when nothing is settling, avoiding flips on active-stream `last_activity` updates).
    pub fn settling_row_keys_stamp(&self, session: &str) -> u64 {
        let (mut sum, mut any) = (0u64, false);
        for owner in self.waiting() {
            if owner.session == session {
                let mut h = DefaultHasher::new();
                owner.row_key.hash(&mut h);
                sum = sum.wrapping_add(h.finish());
                any = true;
            }
        }
        if any { sum.max(1) } else { 0 }
    }

    fn landing(&self, session: &str, row_key: &str, reply_id: &str, part: usize) -> Option<&LandingOwner> {
        self.waiting().find(|o| o.session == session && o.row_key == row_key && o.reply_id == reply_id && o.part == part)
    }

    pub fn settling_row(&self, session: &str, row_key: &str, reply_id: &str, part: usize) -> bool {
        self.landing(session, row_key, reply_id, part).is_some()
    }

    pub fn settling_owner_for(&self, session: &str, row_key: &str, reply_id: &str, part: usize) -> Option<LandingOwner> {
        self.landing(session, row_key, reply_id, part).cloned()
    }

    pub(super) fn settle_deadline(&self) -> Option<f64> {
        let active = match self.handoff {
            Handoff::Settling { deadline, .. } => Some(deadline),
            _ => None,
        };
        active.into_iter().chain(self.landings.sealed.iter().map(|s| s.fades.leaving_until().map_or(s.deadline(), |u| u.min(s.deadline())))).reduce(f64::min)
    }
}
