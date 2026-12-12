//! A new turn can seal a footer before its reply has landed. The footer
//! takes its own live binding with it. The next turn gets fresh ink.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;

use rustc_hash::FxHashMap;

use super::{Fade, Handoff, LandingOwner, Working, fade, handoff::STALL};
use crate::TimelineHost;

#[derive(Default)]
pub(super) struct Landings {
    current: Option<(Box<str>, LandingOwner)>,
    sealed: Vec<Sealed>,
}

struct Sealed {
    owner: LandingOwner,
    key: String,
    footer: Fade,
    phase: Phase,
}

enum Phase {
    Waiting { height: Option<f32>, deadline: f64 },
    Showing { until: f64 },
}

impl Sealed {
    fn landed(&mut self, now: f64) {
        self.footer.show(&self.key, true, now, false);
        self.phase = Phase::Showing { until: now + f64::from(fade::HANDOFF_DELAY + fade::FADE_IN) };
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
    Replace { current: Option<(Box<str>, LandingOwner)>, seal: bool },
}

fn bump_map(map: &mut FxHashMap<String, u64>, sid: &str) {
    if let Some(v) = map.get_mut(sid) {
        *v = v.wrapping_add(1);
    } else {
        map.insert(sid.to_owned(), 1);
    }
}

impl Landings {
    #[inline]
    pub(super) fn has_current(&self) -> bool { self.current.is_some() }

    pub(super) fn has_session(&self, session: &str) -> bool {
        self.current.as_ref().is_some_and(|(_, o)| o.session == session)
            || self.sealed.iter().any(|s| s.owner.session == session)
    }

    pub(super) fn has_prunable(&self, keep: &dyn Fn(&str) -> bool) -> bool {
        self.current.as_ref().is_some_and(|(_, o)| !keep(&o.session))
            || self.sealed.iter().any(|s| !keep(&s.owner.session))
    }

    pub(super) fn session_stamp(&self, session: &str) -> u64 {
        if self.sealed.is_empty() { return 0; }
        let mut h = DefaultHasher::new();
        let mut any = false;
        for item in &self.sealed {
            if item.owner.session == session {
                any = true;
                (
                    item.owner.reply_id.as_str(),
                    item.owner.row_key.as_str(),
                    item.footer.id(),
                    std::mem::discriminant(&item.phase),
                )
                    .hash(&mut h);
            }
        }
        if any { h.finish() } else { 0 }
    }

    pub(super) fn change(&self, turn: Option<(&str, Option<&LandingOwner>, &str)>) -> Change {
        let next = turn.and_then(|(_, owner, key)| owner.map(|o| (key, o)));
        if self.current.as_ref().map(|(k, o)| (&**k, o)) == next { return Change::Same; }
        let seal = self.current.as_ref().is_some_and(|(old, _)| turn.is_some_and(|(_, _, key)| key != &**old));
        Change::Replace { current: next.map(|(k, o)| (k.into(), o.clone())), seal }
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        if self.current.as_ref().is_some_and(|(_, owner)| !keep(&owner.session)) {
            self.current = None;
        }
        self.sealed.retain(|s| keep(&s.owner.session));
    }

    pub(super) fn bytes(&self) -> usize {
        let bytes = |o: &LandingOwner| o.session.capacity() + o.run_key.capacity() + o.reply_id.capacity() + o.row_key.capacity();
        self.current.as_ref().map_or(0, |(k, o)| k.len() + bytes(o))
            + self.sealed.capacity() * size_of::<Sealed>()
            + self.sealed.iter().map(|s| bytes(&s.owner) + s.key.capacity() * 2).sum::<usize>()
    }
}

fn follows_session<S: TimelineHost>(s: &S, id: &str) -> bool {
    !(s.reduced_motion() || s.software_decorative_reduced())
        && s.active_session_id() == Some(id)
        && s.ends().at_end(id)
        && !s.is_session_stopped(id)
}

impl Working {
    pub(super) fn landings_due<S: TimelineHost>(&self, s: &S, now: f64) -> bool {
        self.landings.sealed.iter().any(|item| {
            let owner = &item.owner;
            if !follows_session(s, &owner.session) { return true; }
            match item.phase {
                Phase::Showing { until } => now >= until,
                Phase::Waiting { height, deadline } => {
                    if now >= deadline { return true; }
                    let marks = s.ends().recall.marks(&owner.session);
                    marks.at_rest(&owner.row_key) || marks.height(&owner.row_key) != height
                }
            }
        })
    }

    pub(super) fn advance_landings<S: TimelineHost>(&mut self, s: &S, now: f64, change: Change) -> bool {
        let pending = &mut self.landings;
        let transitions = &mut self.session_transitions;
        let mut changed = false;
        pending.sealed.retain_mut(|item| {
            if !follows_session(s, &item.owner.session) {
                bump_map(transitions, &item.owner.session);
                changed = true;
                return false;
            }
            match &mut item.phase {
                Phase::Showing { until } => {
                    if now >= *until {
                        bump_map(transitions, &item.owner.session);
                        changed = true;
                        return false;
                    }
                }
                Phase::Waiting { deadline, height } => {
                    let marks = s.ends().recall.marks(&item.owner.session);
                    let drawn = marks.height(&item.owner.row_key);
                    if *height != drawn {
                        *height = drawn;
                        *deadline = now + STALL;
                    }
                    if marks.at_rest(&item.owner.row_key) || now >= *deadline {
                        item.landed(now);
                        bump_map(transitions, &item.owner.session);
                        changed = true;
                    }
                }
            }
            true
        });
        if let Change::Replace { current, seal } = change
            && let Some((_, owner)) = std::mem::replace(&mut pending.current, current)
            && seal && follows_session(s, &owner.session)
        {
            let key = format!("{}\0{}", owner.session, owner.run_key);
            if self.fades.working.is_visible_for(&key) {
                let working = std::mem::take(&mut self.fades.working);
                working.show(&key, false, now, false);
                let footer = std::mem::take(&mut self.fades.footer);
                let marks = s.ends().recall.marks(&owner.session);
                let phase = Phase::Waiting { height: marks.height(&owner.row_key), deadline: now + STALL };
                let mut item = Sealed { owner, key, footer, phase };
                if marks.at_rest(&item.owner.row_key) { item.landed(now); }
                // Only the recent tail can still be visible. Bound pending
                // effects even when replaying a burst of queued prompts.
                if pending.sealed.len() == 16 {
                    let evicted = pending.sealed.remove(0);
                    bump_map(transitions, &evicted.owner.session);
                }
                bump_map(transitions, &item.owner.session);
                pending.sealed.push(item);
                return true;
            }
        }
        changed
    }

    pub(crate) fn sealed_footer(&self, session: &str, reply: &str) -> Option<&Fade> {
        self.landings.sealed.iter().find(|s| s.owner.session == session && s.owner.reply_id == reply).map(|s| &s.footer)
    }

    #[inline]
    pub(crate) fn sealed_footer_id(&self, session: &str, reply: &str) -> Option<NonZeroU64> {
        self.sealed_footer(session, reply).map(Fade::id)
    }

    pub(super) fn release_sealed(&mut self, owner: &LandingOwner, now: f64) -> bool {
        let Some(item) = self.landings.sealed.iter_mut().find(|s| s.owner == *owner && matches!(s.phase, Phase::Waiting { .. })) else { return false };
        item.landed(now);
        self.bump_session(&owner.session);
        true
    }

    pub(super) fn release_resting_sealed<S: TimelineHost>(&mut self, s: &S, now: f64) -> bool {
        let transitions = &mut self.session_transitions;
        let mut any = false;
        for item in &mut self.landings.sealed {
            if matches!(item.phase, Phase::Waiting { .. })
                && s.ends().recall.marks(&item.owner.session).at_rest(&item.owner.row_key)
            {
                item.landed(now);
                bump_map(transitions, &item.owner.session);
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
        active.into_iter().chain(self.landings.sealed.iter().filter_map(|s| matches!(s.phase, Phase::Waiting { .. }).then_some(&s.owner)))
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
        active.into_iter().chain(self.landings.sealed.iter().map(Sealed::deadline)).reduce(f64::min)
    }
}
