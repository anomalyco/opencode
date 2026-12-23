//! Object-safe host boundary and pure-data DTOs for incremental cold-chunk transcript packing and
//! transparent near-top unpacking.
//!
//! All state transitions, eligibility checks, candidate selection, and pagination coordination
//! operate on `&dyn ColdPackHost` / `&mut dyn ColdPackHost` with zero dependency on desktop-only
//! state, routing, kernel slots, or other feature crates.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use opencode_kit::model::{Message, SessionInfo, Transcript};
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rune::{Tx, Waker};
use session_view::jump::Ends;
use session_view::line_reveal::Hold;

use super::driver::Driver;
use super::near_top::NearTopState;

/// Narrow structural fingerprint for parked servers (omits active-window `route`, `ends`, and
/// modal versions so scrolling or typing on the active server never wakes parked servers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParkedFingerprint {
    pub active_server_ver: u64,
    pub running_ver: u64,
    pub sessions_ver: (u64, u64),
    pub transcripts_len: usize,
    pub unpack_seq: u64,
    pub turn_or_tool_settled_seq: u64,
}

/// Untracked snapshot avoiding both allocations and `Tracked<pages>` mutations on steady-state
/// frames. Re-evaluates automatically when route, scroll follow, running set, pending starts,
/// session metadata (e.g. `revert`), modal overlays, unpack sequence, or resident transcript count
/// changes — zero perpetual idle polling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fingerprint {
    pub route_ver: u64,
    pub ends_ver: u64,
    pub running_ver: u64,
    pub starts_ver: u64,
    pub sessions_ver: (u64, u64),
    pub find_ver: u64,
    pub fork_ver: u64,
    pub jump_ver: u64,
    pub rewind_ver: u64,
    pub transcripts_len: usize,
    pub unpack_seq: u64,
    pub turn_or_tool_settled_seq: u64,
    pub active_server_ver: u64,
}

impl Fingerprint {
    #[inline]
    pub fn parked(self) -> ParkedFingerprint {
        ParkedFingerprint {
            active_server_ver: self.active_server_ver,
            running_ver: self.running_ver,
            sessions_ver: self.sessions_ver,
            transcripts_len: self.transcripts_len,
            unpack_seq: self.unpack_seq,
            turn_or_tool_settled_seq: self.turn_or_tool_settled_seq,
        }
    }
}

/// Tri-state non-swapping readiness of a parked or idle cold-pack driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColdPackReadiness {
    #[default]
    Idle,
    ReadyNow,
    DueAt(Instant),
}

impl ColdPackReadiness {
    #[inline]
    pub fn from_instant_due(due: Instant, now_inst: Instant) -> Self {
        if now_inst >= due {
            Self::ReadyNow
        } else {
            Self::DueAt(due)
        }
    }
}

/// Bounded deferral gate for native desktop cold-pack candidate scans during active interaction.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum NativePackGate {
    #[default]
    Ready,
    Deferred {
        since: Instant,
    },
}

/// Untracked read-only references into the active window's cold-pack inputs (zero allocations,
/// zero reactive subscriptions or version bumps).
#[derive(Clone, Copy)]
pub struct PackRefs<'a> {
    pub driver: &'a RefCell<Driver>,
    pub near_top: &'a RefCell<NearTopState>,
    pub transcripts: &'a HashMap<String, Transcript>,
    pub sessions: &'a [SessionInfo],
    pub running: &'a HashSet<String>,
    pub ends: &'a Ends,
    pub line_hold: &'a Hold,
    /// Routed session ID when currently viewing a session on the active server (untracked).
    pub active_session: Option<&'a str>,
}

/// Tracked routed session and its optional revert boundary for `load_older`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoutedSession<'a> {
    pub id: &'a str,
    pub revert: Option<&'a str>,
}

/// Lazily evaluated window-level predicate for cold-pack gating and history fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackGuard {
    /// Untracked check for an active session-open transition or held launch trace.
    OpeningOrTraceHeld,
    /// Whether a window/pane resize drag or timeline scroll/drag is currently active.
    ResizeOrScrollActive,
    /// Untracked check for an open Find, Fork, Jump, or Rewind modal/menu.
    ModalOpen,
    /// Whether another live window exists besides the current window.
    AnyOtherLiveWindow,
    /// Whether the session timeline viewport is currently visible.
    SessionTimelineVisible,
}

/// Lazily evaluated per-session predicate for cold-pack eligibility and history paging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionGuard {
    /// Untracked check for a pending prompt start queued on `id`.
    HasPendingStart,
    /// Untracked structural blocker (pending start, gap, bridge, in-flight history read, revert
    /// boundary, composer attach echo, active rewind, or active fork).
    BlockedStructural,
    /// Untracked check that a page pool exists and `id`'s history is `Idle` or `Failed`.
    CanFillHistory,
    /// Tracked check that `id` is live-synced with `History::Exhausted` and no pending work.
    ReturnHistoryExhausted,
}

/// One running background shell or job owned by a session, carrying only the identifiers needed
/// to match its initiating tool call in a hot transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunningWork<'a> {
    Shell { id: &'a str, call: &'a str },
    Job { id: &'a str, shell_id: Option<&'a str> },
}

/// Mode for pruning and synchronizing the host's per-session unpack-grace timestamps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnpackSync {
    /// Drop stale or evicted entries without collecting active timestamps.
    Prune,
    /// Drop stale or evicted entries and return active `(session_id, unpacked_at)` pairs.
    Collect,
}

/// Host-side pagination or scroll-place transition requested by cold-pack unpacking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageAction {
    /// Record that a cold chunk landed (`note_page_landed`).
    NoteLanded,
    /// Record that a cold chunk landed and try to finish a pending scroll-place return; calls
    /// `ends.progress` when not yet landed. Returns `true` when `land_place` landed.
    LandOrProgress,
    /// Record that a cold chunk landed and advance pending scroll-place return progress.
    NoteLandedAndProgress,
    /// Abandon a due scroll-place return whose live history is exhausted.
    ForgetReturn,
    /// Request the next older history page when a page pool exists; returns `true` when changed.
    RequestOlder,
}

/// Object-safe per-window host boundary for incremental cold-chunk transcript packing and
/// transparent near-top unpacking.
pub trait ColdPackHost {
    /// Untracked read-only references into the active window's cold-pack inputs.
    fn refs(&self) -> PackRefs<'_>;

    /// Untracked parent session ID for `id`, matching the first-seen row in `PackRefs::sessions`.
    fn parent_of(&self, id: &str) -> Option<&str>;

    /// Tracked active server key for the window.
    fn active_server(&self) -> &ServerKey;

    /// Tracked routed session and its optional revert boundary (used by `load_older`).
    fn routed_session(&self) -> Option<RoutedSession<'_>>;

    /// Reconciles `NearTopState` for `id` (tracked `pages` read) and touches its reactive signal
    /// when active near-top flips; returns whether `id` is currently near the top.
    fn reconcile_near_top(
        &self,
        id: &str,
        at_end_or_due: bool,
        landed_this_poll: bool,
        rect_near: Option<bool>,
    ) -> bool;

    /// Captures an untracked structural fingerprint avoiding allocations and reactive bumps.
    fn fingerprint(&self) -> Fingerprint;

    /// Lazily evaluates a window-level cold-pack predicate.
    fn guard(&self, kind: PackGuard) -> bool;

    /// Lazily evaluates a per-session cold-pack or history-paging predicate.
    fn session_guard(&self, id: &str, kind: SessionGuard) -> bool;

    /// Returns session IDs currently displayed in other live windows on the active server.
    fn other_windows_shown(&self) -> Vec<String>;

    /// Visits running background shells and jobs owned by `id` on the active server,
    /// short-circuiting and returning `true` on the first match.
    fn any_running_work(&self, id: &str, visit: &mut dyn FnMut(RunningWork<'_>) -> bool) -> bool;

    /// Returns the last recorded unpack timestamp for `id`, if still retained.
    fn unpacked_at(&self, id: &str) -> Option<Instant>;

    /// Returns the transcript edit tracker's current per-session version for a present `id`.
    fn transcript_own_version(&self, id: &str) -> u64;

    /// Returns the lowest edited message index in `id` since `since`, if any.
    fn transcript_changed_from(&self, id: &str, since: u64) -> Option<usize>;

    /// Prunes stale/evicted unpack timestamps, optionally returning active `(id, at)` pairs.
    fn sync_unpacked(
        &mut self,
        now: Instant,
        max_age: Duration,
        mode: UnpackSync,
    ) -> Vec<(String, Instant)>;

    /// Mutates `id`'s transcript through the host's edit tracker if present; `edit` returns the
    /// lowest dirty message index (`Some(0)` when the prefix changed).
    fn edit_transcript(&mut self, id: &str, edit: &mut dyn FnMut(&mut Transcript) -> Option<usize>);

    /// Offloads drained hot messages for background drop after a cold chunk commits.
    fn drop_messages_off_ui(&self, messages: Vec<Message>) {
        drop(messages);
    }

    /// Returns the window or page async waker when off-UI compression is permitted.
    fn async_waker(&self) -> Option<Waker>;

    /// Performs a pagination or scroll-place transition for `id`.
    fn page_action(&mut self, id: &str, action: PageAction, tx: &mut Tx) -> bool;

    /// Touches the `pages` reactive cell after packing a chunk from the active transcript.
    fn touch_pages(&self);

    /// Per-window untracked bounded deferral gate cell for native desktop candidate scans.
    #[cfg(not(target_arch = "wasm32"))]
    fn native_pack_gate(&self) -> &Cell<NativePackGate>;
}

const _: Option<&dyn ColdPackHost> = None;
