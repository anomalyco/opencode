//! `RetainedRegion` + `Selector` isolation state for live terminal rendering (`C5-Term`).
//!
//! Splits terminal rendering into two tiers:
//! 1. **Outer structural shell** (pane chrome, find bar, failure banner, viewport input handlers,
//!    focusable `SCREEN_KEY` container, OSC 133 marks, quote toolbar, and out-of-region
//!    `terminal-ime`): projected through [`OuterShellStamp`] + [`rune::Selector`] with equality
//!    early cutoff so per-PTY-tick output and 2 Hz cursor blink never dirty enclosing views or
//!    re-enter the Psychoscript plugin VM.
//! 2. **Isolated `RetainedRegion` islands** (`screen` + `scrollbar`): fixed-footprint containers
//!    mounted beneath `SCREEN_KEY` and beside the canvas, spliced directly via
//!    `Tx::invalidate_region` (`CommitKind::Retained`) with zero root `App::view()` calls.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};

use rune::machine::Effects;
use rune::{RetainedRegion, Selector, Tx, WakeKey};
use terminal::{ScrollbarSnapshot, SessionStatus, TerminalSnapshot};

use crate::grid::QuoteSource;
use crate::mount::{Mount, TextDrag};
use crate::{HoverLink, TerminalTab, links};

/// Quiet dwell (seconds) after streaming cursor movement before one full rebuild aligns
/// out-of-region `terminal-ime` to the resting cursor cell.
pub(crate) const IME_SETTLE_SECS: f64 = 0.15;

/// Keyed wake slot for the resting `terminal-ime` alignment timer.
pub(crate) const IME_SYNC_WAKE_KEY: WakeKey = WakeKey::new(0x5445_524D_494D_4553);

/// Explicit 3-state machine synchronizing out-of-region `terminal-ime` cursor coordinates after
/// high-frequency `RetainedRegion` splices pause.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ImeSyncState {
    /// Outer shell has not synced `terminal-ime` for the current focused epoch (or requested sync).
    #[default]
    Unsynced,
    /// `terminal-ime` is positioned at `pos`.
    Synced { pos: (u16, u16) },
    /// Cursor moved to `target` during isolated splices while `terminal-ime` stays at `rendered`;
    /// one quiet full rebuild fires at `settle_at` once streaming pauses.
    Pending {
        rendered: (u16, u16),
        target: (u16, u16),
        settle_at: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ImeSyncEvent {
    /// Outer full rebuild rendered `terminal-ime` at `pos`.
    Rendered { pos: (u16, u16) },
    /// Terminal blurred or entered password mode (`terminal-ime` hidden).
    Hidden,
    /// Isolated PTY tick observed live cursor at `pos` while focused and not in password mode.
    Observed { pos: (u16, u16), now: f64 },
    /// Poll clock tick checking whether a pending settle deadline has elapsed.
    Tick { now: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ImeSyncEffect {
    /// Arm or slide the keyed settle wake to `due`.
    WakeAt(f64),
    /// Cancel any pending settle wake (cursor returned to rendered cell or IME hid).
    CancelWake,
    /// Trigger one full rebuild so `terminal-ime` aligns with the resting cursor cell.
    SyncFullRebuild,
}

impl ImeSyncState {
    /// Rendered `terminal-ime` cell when synced or dwelling (`None` when unsynced/hidden).
    #[inline]
    pub const fn rendered_pos(self) -> Option<(u16, u16)> {
        match self {
            Self::Unsynced => None,
            Self::Synced { pos } => Some(pos),
            Self::Pending { rendered, .. } => Some(rendered),
        }
    }

    pub fn step(&mut self, event: ImeSyncEvent) -> Effects<ImeSyncEffect> {
        match (*self, event) {
            (prev, ImeSyncEvent::Rendered { pos }) => {
                *self = Self::Synced { pos };
                if matches!(prev, Self::Pending { .. }) {
                    Effects::one(ImeSyncEffect::CancelWake)
                } else {
                    Effects::none()
                }
            }
            (prev, ImeSyncEvent::Hidden) => {
                *self = Self::Unsynced;
                if matches!(prev, Self::Pending { .. }) {
                    Effects::one(ImeSyncEffect::CancelWake)
                } else {
                    Effects::none()
                }
            }
            (Self::Synced { pos: rendered }, ImeSyncEvent::Observed { pos, .. })
                if pos == rendered =>
            {
                Effects::none()
            }
            (Self::Synced { pos: rendered }, ImeSyncEvent::Observed { pos, now }) => {
                let settle_at = now + IME_SETTLE_SECS;
                *self = Self::Pending {
                    rendered,
                    target: pos,
                    settle_at,
                };
                Effects::one(ImeSyncEffect::WakeAt(settle_at))
            }
            (Self::Pending { rendered, .. }, ImeSyncEvent::Observed { pos, .. })
                if pos == rendered =>
            {
                *self = Self::Synced { pos: rendered };
                Effects::one(ImeSyncEffect::CancelWake)
            }
            (
                Self::Pending {
                    rendered,
                    target,
                    settle_at,
                },
                ImeSyncEvent::Observed { pos, now },
            ) => {
                if pos != target {
                    let next_settle = now + IME_SETTLE_SECS;
                    *self = Self::Pending {
                        rendered,
                        target: pos,
                        settle_at: next_settle,
                    };
                    Effects::one(ImeSyncEffect::WakeAt(next_settle))
                } else if now >= settle_at {
                    *self = Self::Unsynced;
                    Effects::two(ImeSyncEffect::CancelWake, ImeSyncEffect::SyncFullRebuild)
                } else {
                    Effects::none()
                }
            }
            (Self::Unsynced, ImeSyncEvent::Observed { .. }) => {
                Effects::one(ImeSyncEffect::SyncFullRebuild)
            }
            (Self::Pending { settle_at, .. }, ImeSyncEvent::Tick { now }) if now >= settle_at => {
                *self = Self::Unsynced;
                Effects::two(ImeSyncEffect::CancelWake, ImeSyncEffect::SyncFullRebuild)
            }
            (_, ImeSyncEvent::Tick { .. }) => Effects::none(),
        }
    }
}

/// Applies [`ImeSyncEffect`]s to `tx`, returning `true` when a full rebuild is required.
pub(crate) fn apply_ime_effects(effects: Effects<ImeSyncEffect>, tx: &mut Tx) -> bool {
    let mut rebuild = false;
    for effect in effects {
        match effect {
            ImeSyncEffect::WakeAt(due) => tx.wake_at_key(IME_SYNC_WAKE_KEY, due),
            ImeSyncEffect::CancelWake => tx.cancel_wake(IME_SYNC_WAKE_KEY),
            ImeSyncEffect::SyncFullRebuild => rebuild = true,
        }
    }
    rebuild
}

/// Narrow structural outer-shell digest of a [`TerminalTab`]: captures ONLY state rendered
/// outside the isolated `screen` and `scrollbar` [`RetainedRegion`]s.
///
/// Intentionally excludes per-PTY-tick `session.generation()`, `cursor_offset()`, live cell rows,
/// scrollbar thumb position, and 2 Hz cursor blink phase so streaming output never busts enclosing
/// `region_with` / `memo_with_hash` caches or triggers Psychoscript JS re-entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OuterShellStamp {
    pub cols: u16,
    pub rows: u16,
    pub mouse_tracking: bool,
    pub password_input: bool,
    pub revealed: bool,
    pub status_failed: bool,
    pub failure_hash: u64,
    pub find_open: bool,
    pub find_counts: Option<(usize, Option<usize>)>,
    pub marks_hash: u64,
    pub quote_corner: Option<(u16, u16)>,
    pub follows_link: bool,
    pub ime_pos: Option<(u16, u16)>,
    pub drag: TextDrag,
    pub mount: Mount,
    pub hover: HoverLink,
    pub preedit_hash: u64,
    pub quote_source: Option<QuoteSource>,
}

/// Per-tab [`RetainedRegion`] owners, reactive [`Selector`], and structural diffing state.
#[derive(Default)]
pub(crate) struct TabRetained {
    /// Fixed-footprint island for `rune::grid`, cursor, find highlights, links, preedit, quote mark.
    pub(crate) screen: RetainedRegion,
    /// Fixed-footprint island for the scrollback scrollbar thumb.
    pub(crate) scrollbar: RetainedRegion,
    /// Reactive equality-cutoff selector for [`OuterShellStamp`].
    pub(crate) outer_selector: Selector<OuterShellStamp>,
    /// Last outer structural stamp rendered into the host tree.
    pub(crate) last_outer: Cell<Option<OuterShellStamp>>,
    /// Last snapshot generation processed by `poll_terminal`.
    pub(crate) last_gen: Cell<u64>,
    /// Last scrollbar snapshot observed by `poll_terminal` / outer render.
    pub(crate) last_scrollbar: Cell<ScrollbarSnapshot>,
    /// Explicit resting-cursor sync machine for out-of-region `terminal-ime`.
    pub(crate) ime_sync: Cell<ImeSyncState>,
}

impl TabRetained {
    #[inline]
    pub(crate) fn both_mounted(&self) -> bool {
        self.screen.is_mounted() && self.scrollbar.is_mounted()
    }

    #[inline]
    pub(crate) fn rendered_ime_pos(&self) -> Option<(u16, u16)> {
        self.ime_sync.get().rendered_pos()
    }

    /// Resets cached generation and structural snapshots after a PTY session reattaches.
    pub(crate) fn reset_for_reattach(&self) {
        self.last_gen.set(u64::MAX);
        self.last_outer.set(None);
        self.last_scrollbar.set(ScrollbarSnapshot::default());
        self.ime_sync.set(ImeSyncState::Unsynced);
    }

    /// Records the structural state committed by an outer full rebuild of `tab`.
    /// `snap_gen` MUST be read before `snap` so concurrent publishes never skip a frame.
    pub(crate) fn note_outer_rendered(
        &self,
        tab: &TerminalTab,
        snap_gen: u64,
        snap: &TerminalSnapshot,
        ime_pos: Option<(u16, u16)>,
    ) {
        let mut ime = self.ime_sync.get();
        let event = match ime_pos {
            Some(pos) => ImeSyncEvent::Rendered { pos },
            None => ImeSyncEvent::Hidden,
        };
        let _ = ime.step(event);
        self.ime_sync.set(ime);
        let stamp = compute_outer_stamp(tab, snap, ime_pos);
        self.last_outer.set(Some(stamp));
        self.last_scrollbar.set(snap.scrollbar);
        self.last_gen.set(snap_gen);
    }

    /// Steps [`ImeSyncState`] in place and returns its effects.
    #[inline]
    pub(crate) fn step_ime(&self, event: ImeSyncEvent) -> Effects<ImeSyncEffect> {
        let mut state = self.ime_sync.get();
        let effects = state.step(event);
        self.ime_sync.set(state);
        effects
    }
}

#[inline]
pub(crate) fn cursor_ime_cell(snap: &TerminalSnapshot) -> (u16, u16) {
    if snap.cursor.in_viewport {
        (snap.cursor.col, snap.cursor.row)
    } else {
        (0, snap.rows.saturating_sub(1))
    }
}

#[inline]
fn hash_marks(snap: &TerminalSnapshot) -> u64 {
    if snap.marks.is_empty() {
        return 0;
    }
    let mut h = DefaultHasher::new();
    snap.marks.len().hash(&mut h);
    for &(row, mark) in &snap.marks {
        (row, mark.exit, mark.ms).hash(&mut h);
    }
    h.finish()
}

#[inline]
fn hash_preedit(tab: &TerminalTab) -> u64 {
    let Some(pre) = &tab.preedit else {
        return 0;
    };
    let mut h = DefaultHasher::new();
    (&pre.text, pre.cursor).hash(&mut h);
    h.finish()
}

#[inline]
fn status_failure_stamp(tab: &TerminalTab) -> (bool, u64) {
    match tab.session.status() {
        SessionStatus::Failed(why) => {
            let mut h = DefaultHasher::new();
            why.hash(&mut h);
            (true, h.finish())
        }
        _ => (false, 0),
    }
}

/// Computes the structural [`OuterShellStamp`] directly from `tab` and `snap`.
pub(crate) fn compute_outer_stamp(
    tab: &TerminalTab,
    snap: &TerminalSnapshot,
    ime_pos: Option<(u16, u16)>,
) -> OuterShellStamp {
    let (status_failed, failure_hash) = status_failure_stamp(tab);
    let find_open = tab.find.is_some();
    let find_counts = find_open
        .then(|| snap.find.as_ref().map(|f| (f.total, f.selected)))
        .flatten();
    let quote_corner = if matches!(tab.drag, TextDrag::Idle) {
        crate::grid::selection_corner(snap)
    } else {
        None
    };
    let follows_link = !snap.mouse_tracking
        && match tab.hover {
            HoverLink::Followable { col, row } => !links::span(snap, col, row).is_empty(),
            HoverLink::None | HoverLink::Plain { .. } => false,
        };
    OuterShellStamp {
        cols: snap.cols,
        rows: snap.rows,
        mouse_tracking: snap.mouse_tracking,
        password_input: snap.cursor.password_input,
        revealed: tab.session.revealed(),
        status_failed,
        failure_hash,
        find_open,
        find_counts,
        marks_hash: hash_marks(snap),
        quote_corner,
        follows_link,
        ime_pos,
        drag: tab.drag,
        mount: tab.mount,
        hover: tab.hover,
        preedit_hash: hash_preedit(tab),
        quote_source: tab.quote_source.get().filter(|s| s.matches_snap(snap)),
    }
}

/// Pulls `tab`'s structural [`OuterShellStamp`] through `tab.retained.outer_selector` with
/// `PartialEq` early cutoff so enclosing `rune::region` / `memo_with_hash` scopes stay clean when
/// live PTY output or cursor blink advances `session.generation()` without structural change.
pub fn outer_shell_stamp(tab: &TerminalTab) -> OuterShellStamp {
    let ime_pos = tab.retained.rendered_ime_pos();
    let key = (
        tab.session.generation(),
        tab.drag,
        tab.mount,
        tab.hover,
        tab.find.is_some(),
        hash_preedit(tab),
        tab.quote_source.get(),
        ime_pos,
    );
    *tab.retained.outer_selector.get_or_compute_eq(key, || {
        let snap = tab.session.peek();
        compute_outer_stamp(tab, &snap, ime_pos)
    })
}
