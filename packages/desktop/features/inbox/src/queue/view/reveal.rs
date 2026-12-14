//! Per-window, per-server persistent `Live<f32>` word and action reveal channels for queue rows.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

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
    fn natural_words(&self) -> bool {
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
            FlightOwner::None => self.natural_words(),
        };
        let want_words = if show_words { 1.0 } else { 0.0 };
        let want_full = 1.0 - want_words;
        let want_actions = if self.pending {
            1.0
        } else if self.flight != FlightOwner::None {
            0.0
        } else {
            want_words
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
    curve: Anim,
    pub(super) flight: FlightOwner,
}

impl RowBindings {
    #[inline]
    pub(super) fn words(&self) -> rune::live::Binding<f32> {
        self.words.smooth_with(self.curve).rest_with(self.curve)
    }

    #[inline]
    pub(super) fn full(&self) -> rune::live::Binding<f32> {
        self.full.smooth_with(self.curve).rest_with(self.curve)
    }

    #[inline]
    pub(super) fn actions(&self) -> rune::live::Binding<f32> {
        self.actions.smooth_with(self.curve).rest_with(self.curve)
    }
}

type SessionRevealMap = HashMap<String, Rc<RefCell<RowRevealEntry>>>;

/// Per-window, per-server persistent row reveal channels keyed by `(session, row_key)`.
#[derive(Clone, Default)]
pub struct RowReveals(Rc<RefCell<HashMap<String, SessionRevealMap>>>);

impl std::fmt::Debug for RowReveals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sessions = self.0.try_borrow().map_or(0, |m| m.len());
        f.debug_struct("RowReveals").field("sessions", &sessions).finish()
    }
}

impl RowReveals {
    /// True when no session currently holds row reveal channels.
    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }

    /// Drops every row reveal channel stored for `session`.
    pub fn forget_session(&self, session: &str) {
        let mut map = self.0.borrow_mut();
        if map.remove(session).is_some() {
            Self::trim_outer(&mut map);
        }
    }

    /// Retains only sessions satisfying `keep`.
    pub fn retain_sessions(&self, mut keep: impl FnMut(&str) -> bool) {
        let mut map = self.0.borrow_mut();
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

    pub(in crate::queue) fn retain_session_rows(&self, session: &str, rows: &[QueueRow], ops: Option<&Queue>) {
        if rows.is_empty() {
            self.forget_session(session);
            return;
        }
        let mut map = self.0.borrow_mut();
        let mut drop_session = false;
        if let Some(by_row) = map.get_mut(session) {
            let keep: Vec<String> = rows.iter().map(|r| row_key(ops, r)).collect();
            by_row.retain(|rk, _| keep.iter().any(|live| live == rk));
            if by_row.is_empty() {
                drop_session = true;
            } else if by_row.capacity() > by_row.len().saturating_mul(2).saturating_add(16) {
                by_row.shrink_to(by_row.len());
            }
        }
        if drop_session {
            map.remove(session);
            Self::trim_outer(&mut map);
        }
    }

    pub(in crate::queue) fn row_shows_words(&self, session: &str, row_key: &str, parked: bool, lifted: bool) -> bool {
        if let Some(entry) = self.0.borrow().get(session).and_then(|m| m.get(row_key)) {
            let e = entry.borrow();
            match e.flight {
                FlightOwner::Words => return true,
                FlightOwner::Full => return false,
                FlightOwner::None => {}
            }
            if parked || opencode_ui::style::hover_none() {
                return true;
            }
            if lifted {
                return false;
            }
            return e.hovered || e.focused;
        }
        let _ = lifted;
        parked || opencode_ui::style::hover_none()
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
        let curve = if reduced_motion {
            Anim::INSTANT
        } else {
            Anim::from(Curve::tween(CHROME_FADE_SECS, Easing::EASE_OUT))
        };
        let entry = {
            let mut map = self.0.borrow_mut();
            let by_row = map.entry(session.to_owned()).or_default();
            if let Some(existing) = by_row.get(row_key) {
                Rc::clone(existing)
            } else {
                let flight = if transfer_flying {
                    if shown == Shown::Always { FlightOwner::Words } else { FlightOwner::Full }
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
                    let cur_words = match shown {
                        Shown::Always => true,
                        Shown::Never => false,
                        Shown::OnHover => e.hovered || e.focused,
                    };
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
                curve,
                flight: e.flight,
            }
        };
        (entry, bindings)
    }
}