//! Per-window, per-server persistent `Live<f32>` word and action reveal channels for queue rows.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_kit::model::Inbox;
use rune::{Anim, Curve, Easing, Live};

use super::super::machine::Queue;
use super::super::transfer::CHROME_FADE_SECS;
use super::{QueueRow, row_key};

/// When a row's actions show: always (parked, open in the composer, or a pointer that can't
/// hover), with the row hovered or focused, or never (lifted by a drag).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shown {
    Always,
    OnHover,
    Never,
}

fn words_visible(shown: Shown) -> bool {
    !matches!(shown, Shown::Never)
}

/// Which word slot owns the row's single visible text and `El::matched` key while a pending
/// steer's descent is airborne (`Descent::is_flying`), locking slot ownership at takeoff until
/// landing so mid-flight hover, focus, or `parked` transitions never jump slots mid-air.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FlightOwner {
    #[default]
    None,
    Full,
    Words,
}

/// Persistent `Live<f32>` channels for one `(session, row_key)` row in a `(window, server)`
/// checkout, keeping `full-slot` (`1 - w`), `left/words-slot` (`w`), and `actions` strictly
/// complementary across editing, parking, resuming, and unrelated `Commit::Unprompted` refreshes
/// (`apply.rs:511`) while leaving button shells at `opacity == 1.0` for Frame-0 hit/cursor tests.
pub(super) struct RowRevealEntry {
    hovered: bool,
    focused: bool,
    shown: Shown,
    pending: bool,
    flight: FlightOwner,
    reduced_motion: bool,
    seen_edit_gen: u64,
    words_target: f32,
    full_target: f32,
    actions_target: f32,
    words: Live<f32>,
    full: Live<f32>,
    actions: Live<f32>,
}

impl RowRevealEntry {
    /// The words slot owns the row's text unless a drag or ink landing hands it to full-slot.
    /// Keeping the text in one slot across rest and hover prevents a width jump and ghosted
    /// double text when the actions reveal.
    fn words_visible(&self) -> bool {
        !matches!(self.shown, Shown::Never)
    }

    /// When a row's actions show: always for a parked or editing row, or while hovered/focused.
    fn actions_visible(&self) -> bool {
        match self.shown {
            Shown::Always => true,
            Shown::Never => false,
            Shown::OnHover => self.hovered || self.focused,
        }
    }

    fn targets(&self) -> (f32, f32, f32) {
        let show_words = match self.flight {
            FlightOwner::Words => true,
            FlightOwner::Full => false,
            FlightOwner::None => self.words_visible(),
        };
        let want_words = if show_words { 1.0 } else { 0.0 };
        let want_full = 1.0 - want_words;
        let want_actions = if self.pending {
            1.0
        } else if self.flight != FlightOwner::None {
            0.0
        } else if self.actions_visible() {
            1.0
        } else {
            0.0
        };
        (want_words, want_full, want_actions)
    }

    fn apply_targets(&mut self, snap_words: bool, snap_actions: bool) {
        let (want_words, want_full, want_actions) = self.targets();
        let snap_all = self.reduced_motion;
        if (want_words - self.words_target).abs() > 1e-4 || snap_words {
            self.words_target = want_words;
            if snap_all || snap_words {
                let _ = self.words.snap(want_words);
            } else {
                self.words.set(want_words);
            }
        }
        if (want_full - self.full_target).abs() > 1e-4 || snap_words {
            self.full_target = want_full;
            if snap_all || snap_words {
                let _ = self.full.snap(want_full);
            } else {
                self.full.set(want_full);
            }
        }
        if (want_actions - self.actions_target).abs() > 1e-4 || snap_actions {
            self.actions_target = want_actions;
            if snap_all || snap_actions {
                let _ = self.actions.snap(want_actions);
            } else {
                self.actions.set(want_actions);
            }
        }
    }

    pub(super) fn set_hovered(&mut self, hovered: bool) {
        if self.hovered != hovered {
            self.hovered = hovered;
            self.apply_targets(false, false);
        }
    }

    pub(super) fn set_focused(&mut self, focused: bool) {
        if self.focused != focused {
            self.focused = focused;
            self.apply_targets(false, false);
        }
    }
}

pub(super) struct RowBindings {
    words: Live<f32>,
    full: Live<f32>,
    actions: Live<f32>,
    first: Anim,
    second: Anim,
    pub(super) flight: FlightOwner,
}

impl RowBindings {
    #[inline]
    pub(super) fn words(&self) -> rune::live::Binding<f32> {
        self.words.smooth_with(self.first).rest_with(self.second)
    }

    #[inline]
    pub(super) fn full(&self) -> rune::live::Binding<f32> {
        self.full.smooth_with(self.second).rest_with(self.first)
    }

    #[inline]
    pub(super) fn actions(&self) -> rune::live::Binding<f32> {
        self.actions.smooth_with(self.second).rest_with(self.first)
    }
}

const RETAIN_INDEX_THRESHOLD: usize = 4;

type SessionRevealMap = HashMap<String, Rc<RefCell<RowRevealEntry>>>;

struct Dismissal {
    session: String,
    revision: u64,
    remaining: Vec<String>,
}

/// Per-window, per-server persistent row reveal channels keyed by `(session, row_key)`.
#[derive(Clone, Default)]
pub struct RowReveals {
    sessions: Rc<RefCell<HashMap<String, SessionRevealMap>>>,
    dismissal: Rc<RefCell<Option<Dismissal>>>,
}

impl std::fmt::Debug for RowReveals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sessions = self.sessions.try_borrow().map_or(0, |m| m.len());
        f.debug_struct("RowReveals").field("sessions", &sessions).finish()
    }
}

impl RowReveals {
    // Paint can follow several layout/hover passes. Match without consuming
    // the exit. A later inbox revision (even another empty tray) can't reuse
    // it; the row IDs also catch optimistic changes before the next receipt.
    pub(in crate::queue) fn dismiss(&self, session: &str, revision: u64, rows: Vec<QueueRow>) {
        let remaining = rows.into_iter().map(|r| r.id).collect();
        *self.dismissal.borrow_mut() = Some(Dismissal { session: session.to_owned(), revision, remaining });
    }

    pub(super) fn closing(&self, session: &str, revision: Option<u64>, rows: &[QueueRow]) -> bool {
        self.closing_ids(session, revision, rows.iter().map(|r| r.id.as_str()))
    }

    pub(super) fn closing_plain(&self, session: &str, revision: Option<u64>, inbox: Option<&Inbox>) -> bool {
        match inbox {
            Some(inbox) => self.closing_ids(session, revision, inbox.queued().map(|i| i.id.as_str())),
            None => self.closing_ids(session, revision, std::iter::empty()),
        }
    }

    fn closing_ids<'a>(&self, session: &str, revision: Option<u64>, ids: impl Iterator<Item = &'a str>) -> bool {
        let mut last = self.dismissal.borrow_mut();
        let Some(d) = last.as_ref() else { return false };
        if d.session == session && Some(d.revision) == revision && d.remaining.iter().map(String::as_str).eq(ids) {
            return true;
        }
        *last = None;
        false
    }

    /// True when no session currently holds row reveal channels.
    pub fn is_empty(&self) -> bool {
        self.sessions.borrow().is_empty() && self.dismissal.borrow().is_none()
    }

    /// Drops every row reveal channel stored for `session`.
    pub fn forget_session(&self, session: &str) {
        self.dismissal.borrow_mut().take_if(|d| d.session == session);
        self.forget_rows(session);
    }

    fn forget_rows(&self, session: &str) {
        let mut map = self.sessions.borrow_mut();
        if map.remove(session).is_some() {
            Self::trim_outer(&mut map);
        }
    }

    /// Retains only sessions satisfying `keep`.
    pub fn retain_sessions(&self, mut keep: impl FnMut(&str) -> bool) {
        self.dismissal.borrow_mut().take_if(|d| !keep(&d.session));
        let mut map = self.sessions.borrow_mut();
        if map.is_empty() {
            return;
        }
        map.retain(|sid, _| keep(sid));
        Self::trim_outer(&mut map);
    }

    fn trim_outer(map: &mut HashMap<String, SessionRevealMap>) {
        if map.is_empty() {
            if map.capacity() > 0 {
                *map = HashMap::new();
            }
        } else if map.capacity() > map.len().saturating_mul(2).saturating_add(16) {
            map.shrink_to(map.len());
        }
    }

    fn prune_session(&self, session: &str, retain: impl FnOnce(&mut SessionRevealMap)) {
        let mut map = self.sessions.borrow_mut();
        let Some(by_row) = map.get_mut(session) else { return };
        if !by_row.is_empty() {
            retain(by_row);
        }
        if by_row.is_empty() {
            map.remove(session);
            Self::trim_outer(&mut map);
        } else if by_row.capacity() > by_row.len().saturating_mul(2).saturating_add(16) {
            by_row.shrink_to(by_row.len());
        }
    }

    pub(in crate::queue) fn retain_session_rows(&self, session: &str, rows: &[QueueRow], ops: Option<&Queue>) {
        if rows.is_empty() {
            self.forget_rows(session);
            return;
        }
        self.prune_session(session, |by_row| {
            let keep: Vec<String> = rows.iter().map(|r| row_key(ops, r)).collect();
            if by_row.len() > RETAIN_INDEX_THRESHOLD && keep.len() > RETAIN_INDEX_THRESHOLD {
                let live: HashSet<&str> = keep.iter().map(String::as_str).collect();
                by_row.retain(|rk, _| live.contains(rk.as_str()));
            } else {
                by_row.retain(|rk, _| keep.iter().any(|live| live == rk));
            }
        });
    }

    /// Like [`Self::retain_session_rows`] when `Queue` is absent or prunable (keys match `row_key_id(None, id)`).
    pub(super) fn retain_session_plain(&self, session: &str, inbox: Option<&Inbox>) {
        self.prune_session(session, |by_row| {
            let Some(inbox) = inbox.filter(|i| i.queued().next().is_some()) else {
                by_row.clear();
                return;
            };
            if by_row.len() > RETAIN_INDEX_THRESHOLD && inbox.queued().nth(RETAIN_INDEX_THRESHOLD).is_some() {
                let live: HashSet<&str> = inbox.queued().map(|i| i.id.as_str()).collect();
                by_row.retain(|rk, _| rk.strip_prefix("queued-").is_some_and(|id| live.contains(id)));
            } else {
                by_row.retain(|rk, _| rk.strip_prefix("queued-").is_some_and(|id| inbox.queued().any(|i| i.id == id)));
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve(
        &self,
        session: &str,
        row_key: &str,
        shown: Shown,
        pending: bool,
        editing: bool,
        transfer_flying: bool,
        reduced_motion: bool,
        edit_gen: u64,
    ) -> (Rc<RefCell<RowRevealEntry>>, RowBindings) {
        // Actions enter on the delayed curve and leave on the early one so a
        // pointer grazing the row cannot blink them; slot handovers use the same
        // pair to make room before the actions change.
        let (first, second) = if reduced_motion {
            (Anim::INSTANT, Anim::INSTANT)
        } else {
            // Keep the hold in the curve. A queued delay would let the old
            // fade finish under the pointer before a reversal takes effect.
            let fade = |stops| Curve::tween_proportional(CHROME_FADE_SECS, Easing::Piecewise(stops));
            (
                fade(&[[0.0, 0.0], [0.125, 0.38], [0.25, 0.685], [0.375, 0.906], [0.5, 1.0], [1.0, 1.0]]),
                fade(&[[0.0, 0.0], [0.5, 0.0], [0.625, 0.38], [0.75, 0.685], [0.875, 0.906], [1.0, 1.0]]),
            )
        };
        let entry = {
            let mut map = self.sessions.borrow_mut();
            let by_row = map.entry(session.to_owned()).or_default();
            if let Some(existing) = by_row.get(row_key) {
                Rc::clone(existing)
            } else {
                let flight = if transfer_flying {
                    if words_visible(shown) { FlightOwner::Words } else { FlightOwner::Full }
                } else {
                    FlightOwner::None
                };
                let mut init = RowRevealEntry {
                    hovered: false,
                    focused: false,
                    shown,
                    pending,
                    flight,
                    reduced_motion,
                    seen_edit_gen: edit_gen,
                    words_target: 0.0,
                    full_target: 1.0,
                    actions_target: 0.0,
                    words: Live::new(0.0),
                    full: Live::new(1.0),
                    actions: Live::new(0.0),
                };
                let (w, f, a) = init.targets();
                init.words_target = w;
                init.full_target = f;
                init.actions_target = a;
                init.words = Live::new(w);
                init.full = Live::new(f);
                init.actions = Live::new(a);
                let rc = Rc::new(RefCell::new(init));
                by_row.insert(row_key.to_owned(), Rc::clone(&rc));
                rc
            }
        };
        let bindings = {
            let mut e = entry.borrow_mut();
            let prev_flight = e.flight;
            if transfer_flying {
                if e.flight == FlightOwner::None {
                    let cur_words = words_visible(shown);
                    e.flight = if cur_words { FlightOwner::Words } else { FlightOwner::Full };
                }
            } else {
                e.flight = FlightOwner::None;
            }
            let interrupted = prev_flight != FlightOwner::None && !transfer_flying && (pending || editing);
            e.shown = shown;
            e.pending = pending;
            e.reduced_motion = reduced_motion;
            let edit_confirmed = e.seen_edit_gen != edit_gen;
            let takeoff_snap = prev_flight == FlightOwner::None && e.flight != FlightOwner::None;
            e.seen_edit_gen = edit_gen;
            let snap = takeoff_snap || interrupted;
            e.apply_targets(edit_confirmed || snap, snap);
            RowBindings {
                words: e.words.clone(),
                full: e.full.clone(),
                actions: e.actions.clone(),
                first,
                second,
                flight: e.flight,
            }
        };
        (entry, bindings)
    }
}