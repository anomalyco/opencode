//! `RetainedRegion` + `Selector` isolation state for live terminal rendering (`C5-Term`).
//!
//! Splits terminal rendering into two tiers:
//! 1. **Outer structural shell** (pane chrome, find bar, failure banner, viewport input handlers,
//!    focusable `SCREEN_KEY` container, quote toolbar, and out-of-region `terminal-ime`): projected
//!    through [`OuterShellStamp`] + [`rune::Selector`] with equality early cutoff so per-PTY-tick
//!    output, scrolling OSC 133 marks, and 2 Hz cursor blink never dirty enclosing views or
//!    re-enter the Psychoscript plugin VM.
//! 2. **Isolated `RetainedRegion` islands** (`screen` + `scrollbar` + `marks`): fixed-footprint
//!    containers mounted beneath `SCREEN_KEY`, beside the canvas, and in the left mark margin,
//!    spliced directly via `Tx::invalidate_region` (`CommitKind::Retained`) with zero root
//!    `App::view()` calls.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU32;

use rune::machine::Effects;
use rune::{RetainedRegion, Selector, Tx, WakeKey};
use terminal::{ScrollbarSnapshot, SessionStatus, TerminalSnapshot};

use crate::grid::QuoteSource;
use crate::mount::{Mount, TextDrag};
use crate::{HoverLink, TerminalTab};

/// Quiet dwell (seconds) after streaming cursor movement before one full rebuild aligns
/// out-of-region `terminal-ime` to the resting cursor cell.
pub(crate) const IME_SETTLE_SECS: f64 = 0.15;

/// Keyed wake slot for the resting `terminal-ime` alignment timer.
pub(crate) const IME_SYNC_WAKE_KEY: WakeKey = WakeKey::new(0x5445_524D_494D_4530);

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

const FLAG_MOUSE_TRACKING: u8 = 1 << 0;
const FLAG_PASSWORD_INPUT: u8 = 1 << 1;
const FLAG_REVEALED: u8 = 1 << 2;
const FLAG_STATUS_FAILED: u8 = 1 << 3;
const FLAG_FIND_OPEN: u8 = 1 << 4;
const FLAG_HAS_FIND_COUNTS: u8 = 1 << 5;
const FLAG_MOUSE_MOTION: u8 = 1 << 6;
const FLAG_MOUSE_SGR_PIXELS: u8 = 1 << 7;
const MOUSE_FLAGS_MASK: u8 = FLAG_MOUSE_TRACKING | FLAG_MOUSE_MOTION | FLAG_MOUSE_SGR_PIXELS;

/// Narrow structural outer-shell digest of a [`TerminalTab`]: captures ONLY state rendered
/// outside the isolated `screen`, `scrollbar`, and `marks` [`RetainedRegion`]s.
///
/// Intentionally excludes per-PTY-tick `session.generation()`, `cursor_offset()`, live cell rows,
/// scrollbar thumb position, 2 Hz cursor blink phase, active drag anchors, and retained link hover
/// state so streaming output, selection moves, and hovered link changes never bust enclosing
/// `region_with` / `memo_with_hash` caches or trigger Psychoscript JS re-entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OuterShellStamp {
    failure_hash: u64,
    marks_hash: u64,
    preedit_hash: u64,
    quote_source: Option<QuoteSource>,
    mount: Mount,
    find_total: u32,
    find_selected: Option<NonZeroU32>,
    /// Populated only while AccessKit screen-reader mode renders the grid outside `RetainedRegion`.
    a11y_hover: HoverLink,
    quote_corner: Option<(u16, u16)>,
    ime_pos: Option<(u16, u16)>,
    cols: u16,
    rows: u16,
    flags: u8,
}

impl OuterShellStamp {
    #[inline]
    pub(crate) const fn has_quote_corner(self) -> bool {
        self.quote_corner.is_some()
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<OuterShellStamp>() <= 112);

/// Per-tab [`RetainedRegion`] owners, reactive [`Selector`], and structural diffing state.
#[derive(Default)]
pub(crate) struct TabRetained {
    /// Fixed-footprint island for `rune::grid`, cursor, find highlights, links, preedit, quote mark.
    pub(crate) screen: RetainedRegion,
    /// Fixed-footprint island for the scrollback scrollbar thumb.
    pub(crate) scrollbar: RetainedRegion,
    /// Fixed-footprint island for OSC 133 finished-command margin marks.
    pub(crate) marks: RetainedRegion,
    /// Fixed-footprint island extending full-screen (`alt_screen`) outer cell backgrounds into padding.
    pub(crate) edge: RetainedRegion,
    /// Reactive equality-cutoff selector for [`OuterShellStamp`].
    pub(crate) outer_selector: Selector<OuterShellStamp>,
    /// Last outer structural stamp rendered into the host tree.
    pub(crate) last_outer: Cell<Option<OuterShellStamp>>,
    /// Last snapshot generation processed by `poll_terminal`.
    pub(crate) last_gen: Cell<u64>,
    /// Last scrollbar snapshot observed by `poll_terminal` / outer render.
    pub(crate) last_scrollbar: Cell<ScrollbarSnapshot>,
    /// Last OSC 133 marks hash observed by `poll_terminal` / outer render.
    pub(crate) last_marks_hash: Cell<u64>,
    /// Last edge-fill background hash painted into `terminal-edge-region`.
    pub(crate) last_edge_hash: Cell<u64>,
    /// Explicit resting-cursor sync machine for out-of-region `terminal-ime`.
    pub(crate) ime_sync: Cell<ImeSyncState>,
    /// Whether the last outer render bypassed `RetainedRegion` for AccessKit screen-reader mode.
    pub(crate) a11y_active: Cell<bool>,
    /// Last `(col, row, packed_button_and_mods)` forwarded to the PTY for UI-side same-cell move
    /// deduplication (bypassed when SGR-pixel `?1016` reporting is active).
    pub(crate) last_mouse_cell: Cell<Option<(u16, u16, u8)>>,
    /// Last visible whole-row count measured for this tab (`0` before the first layout pass).
    pub(crate) vis_rows: Cell<u16>,
    /// Last fitted whole-column count measured for this tab (`0` before the first layout pass).
    pub(crate) fit_cols: Cell<u16>,
    /// Last top-row offset applied when windowing a snapshot taller than `vis_rows`.
    pub(crate) row_offset: Cell<u16>,
    /// Owned keys currently held while Kitty `report_event_types` is active (zero-heap inline).
    pub(crate) held_keys: RefCell<crate::input::HeldKeys>,
}

impl TabRetained {
    #[inline]
    pub(crate) fn all_mounted(&self) -> bool {
        self.screen.is_mounted()
            && self.scrollbar.is_mounted()
            && self.marks.is_mounted()
            && self.edge.is_mounted()
    }

    #[inline]
    pub(crate) fn both_mounted(&self) -> bool {
        self.all_mounted()
    }

    #[inline]
    pub(crate) fn rendered_ime_pos(&self) -> Option<(u16, u16)> {
        self.ime_sync.get().rendered_pos()
    }

    #[inline]
    pub(crate) fn has_rendered_quote_corner(&self) -> bool {
        self.last_outer
            .get()
            .is_some_and(OuterShellStamp::has_quote_corner)
    }

    #[inline]
    pub(crate) fn held_keys_empty(&self) -> bool {
        self.held_keys.borrow().is_empty()
    }

    #[inline]
    pub(crate) fn clear_held_keys(&self) {
        self.held_keys.borrow_mut().clear();
    }

    /// Resets cached generation and structural snapshots after a PTY session reattaches.
    pub(crate) fn reset_for_reattach(&self) {
        self.last_gen.set(u64::MAX);
        self.last_outer.set(None);
        self.last_scrollbar.set(ScrollbarSnapshot::default());
        self.last_marks_hash.set(0);
        self.last_edge_hash.set(0);
        self.ime_sync.set(ImeSyncState::Unsynced);
        self.a11y_active.set(false);
        self.last_mouse_cell.set(None);
        self.vis_rows.set(0);
        self.fit_cols.set(0);
        self.row_offset.set(0);
        self.clear_held_keys();
    }

    /// Records the structural state committed by an outer full rebuild of `tab`.
    /// `snap_gen` MUST be read before `snap` so concurrent publishes never skip a frame.
    pub(crate) fn note_outer_rendered(
        &self,
        tab: &TerminalTab,
        snap_gen: u64,
        snap: &TerminalSnapshot,
        ime_pos: Option<(u16, u16)>,
        a11y_active: bool,
    ) {
        let mut ime = self.ime_sync.get();
        let event = match ime_pos {
            Some(pos) => ImeSyncEvent::Rendered { pos },
            None => ImeSyncEvent::Hidden,
        };
        let _ = ime.step(event);
        self.ime_sync.set(ime);
        self.a11y_active.set(a11y_active);
        let prev_mouse = self.last_outer.get().map_or(0, |s| s.flags & MOUSE_FLAGS_MASK);
        let stamp = compute_outer_stamp(tab, snap, ime_pos, a11y_active);
        if prev_mouse != (stamp.flags & MOUSE_FLAGS_MASK) {
            self.last_mouse_cell.set(None);
            if (stamp.flags & FLAG_MOUSE_TRACKING) == 0
                && tab.drag.get().reporting_button().is_some()
            {
                tab.drag.set(TextDrag::Idle);
            }
        }
        self.last_outer.set(Some(stamp));
        self.last_scrollbar.set(snap.scrollbar);
        if a11y_active || !self.marks.is_mounted() {
            self.last_marks_hash.set(0);
        }
        if a11y_active || !self.edge.is_mounted() {
            self.last_edge_hash.set(0);
        }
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

/// Effective visible row count, falling back to `snap.rows` before the first layout pass.
#[inline]
pub(crate) fn effective_vis_rows(snap: &TerminalSnapshot, vis_rows: u16) -> u16 {
    if vis_rows == 0 {
        snap.rows.max(1)
    } else {
        vis_rows
    }
}

/// First snapshot row shown at the top of a viewport fitting `vis_rows` rows. Only shifts down
/// when the live cursor is in the viewport past `vis_rows`, keeping top prompts anchored at row 0.
#[inline]
pub(crate) fn visible_row_offset(snap: &TerminalSnapshot, vis_rows: u16) -> u16 {
    let vis = vis_rows.max(1);
    if snap.cursor.in_viewport && snap.cursor.row >= vis {
        let max_off = (snap.screen_rows.len().min(u16::MAX as usize) as u16).saturating_sub(vis);
        (snap.cursor.row - vis + 1).min(max_off)
    } else {
        0
    }
}

#[inline]
pub(crate) fn tab_row_offset(tab: &TerminalTab, snap: &TerminalSnapshot) -> u16 {
    visible_row_offset(snap, effective_vis_rows(snap, tab.retained.vis_rows.get()))
}

#[inline]
pub(crate) fn tab_edge_hash(tab: &TerminalTab, snap: &TerminalSnapshot, row_offset: u16) -> u64 {
    let vis_rows = effective_vis_rows(snap, tab.retained.vis_rows.get());
    let fit_cols = tab.retained.fit_cols.get();
    let fit_cols = if fit_cols == 0 { snap.cols } else { fit_cols };
    crate::grid::hash_edges(snap, row_offset, vis_rows, fit_cols)
}

#[inline]
pub(crate) fn cursor_ime_cell(snap: &TerminalSnapshot, vis_rows: u16) -> (u16, u16) {
    let vis = effective_vis_rows(snap, vis_rows);
    let max_row = vis.saturating_sub(1);
    let off = visible_row_offset(snap, vis);
    if snap.cursor.in_viewport {
        (snap.cursor.col, snap.cursor.row.saturating_sub(off).min(max_row))
    } else {
        (0, snap.rows.saturating_sub(1).saturating_sub(off).min(max_row))
    }
}

#[inline]
pub(crate) fn hash_marks(snap: &TerminalSnapshot, row_offset: u16) -> u64 {
    if snap.marks.is_empty() {
        return 0;
    }
    let mut h = DefaultHasher::new();
    row_offset.hash(&mut h);
    snap.marks.len().hash(&mut h);
    for &(row, mark) in &snap.marks {
        (row, mark.exit, mark.ms).hash(&mut h);
    }
    h.finish()
}

#[inline]
fn hash_preedit(tab: &TerminalTab, snap: Option<&TerminalSnapshot>) -> u64 {
    let Some(pre) = &tab.preedit else {
        return 0;
    };
    let mut h = DefaultHasher::new();
    (&pre.text, pre.cursor).hash(&mut h);
    match snap {
        Some(snap) => cursor_ime_cell(snap, tab.retained.vis_rows.get()).hash(&mut h),
        None => tab.retained.vis_rows.get().hash(&mut h),
    }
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
    a11y_active: bool,
) -> OuterShellStamp {
    let (status_failed, failure_hash) = status_failure_stamp(tab);
    let find_open = tab.find.is_some();
    let find_counts = find_open
        .then(|| snap.find.as_ref().map(|f| (f.total, f.selected)))
        .flatten();
    let row_offset = tab_row_offset(tab, snap);
    let quote_corner = if !tab.drag.get().is_selecting() {
        crate::grid::selection_corner(snap)
            .and_then(|(left, last)| last.checked_sub(row_offset).map(|row| (left, row)))
    } else {
        None
    };
    let a11y_hover = if a11y_active {
        tab.hover.get()
    } else {
        HoverLink::None
    };
    let mut flags = 0u8;
    if snap.mouse_tracking {
        flags |= FLAG_MOUSE_TRACKING;
    }
    if snap.mouse_motion {
        flags |= FLAG_MOUSE_MOTION;
    }
    if snap.mouse_sgr_pixels {
        flags |= FLAG_MOUSE_SGR_PIXELS;
    }
    if snap.cursor.password_input {
        flags |= FLAG_PASSWORD_INPUT;
    }
    if tab.session.revealed() {
        flags |= FLAG_REVEALED;
    }
    if status_failed {
        flags |= FLAG_STATUS_FAILED;
    }
    if find_open {
        flags |= FLAG_FIND_OPEN;
    }
    let (find_total, find_selected) = match find_counts {
        Some((total, selected)) => {
            flags |= FLAG_HAS_FIND_COUNTS;
            let total = total.min(u32::MAX as usize) as u32;
            let selected = selected.map(|i| {
                let n = i.min((u32::MAX - 1) as usize) as u32 + 1;
                NonZeroU32::new(n).unwrap_or(NonZeroU32::MAX)
            });
            (total, selected)
        }
        None => (0, None),
    };
    OuterShellStamp {
        failure_hash,
        marks_hash: if a11y_active { hash_marks(snap, row_offset) } else { 0 },
        preedit_hash: hash_preedit(tab, Some(snap)),
        quote_source: tab.quote_source.get().filter(|s| s.matches_snap(snap)),
        mount: tab.mount,
        find_total,
        find_selected,
        a11y_hover,
        quote_corner,
        ime_pos,
        cols: snap.cols,
        rows: snap.rows,
        flags,
    }
}

/// Pulls `tab`'s structural [`OuterShellStamp`] through `tab.retained.outer_selector` with
/// `PartialEq` early cutoff so enclosing `rune::region` / `memo_with_hash` scopes stay clean when
/// live PTY output, cursor blink, selection drags, or hovered link changes stay viewport-local.
pub fn outer_shell_stamp(tab: &TerminalTab) -> OuterShellStamp {
    let ime_pos = tab.retained.rendered_ime_pos();
    let a11y = tab.retained.a11y_active.get();
    let drag_idle = !tab.drag.get().is_selecting();
    let a11y_hover = if a11y {
        tab.hover.get()
    } else {
        HoverLink::None
    };
    let key = (
        tab.session.generation(),
        drag_idle,
        tab.mount,
        a11y_hover,
        tab.find.is_some(),
        hash_preedit(tab, None),
        tab.quote_source.get(),
        ime_pos,
        (a11y, tab.retained.vis_rows.get()),
    );
    *tab.retained.outer_selector.get_or_compute_eq(key, || {
        let snap = tab.session.peek();
        compute_outer_stamp(tab, &snap, ime_pos, a11y)
    })
}
