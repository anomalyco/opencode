//! Read-only cold-pack eligibility inspector shared between `cold_pack::Driver` and export-time
//! transcript attribution (`shell/perf/breakdown/tool_outputs.rs`).

#![forbid(unsafe_code)]

use std::cell::OnceCell;
use std::collections::HashSet;

use opencode_kit::model::{Message, Part, SessionInfo, ToolPart, Transcript};
use rune::time::Instant;
use rustc_hash::FxHashMap;

use super::driver::TabIdle;
use super::host::{ColdPackHost, PackGuard, RunningWork, SessionGuard};
use super::near_top::NearTopState;
use super::{
    ACTIVE_HEAVY_KEEP_TAIL, ACTIVE_HEAVY_MIN_BYTES, ACTIVE_IDLE, ACTIVE_KEEP_TAIL,
    ACTIVE_MIN_PACK_EXTRA, ACTIVE_VIEWPORT_MARGIN, ANCHOR_MARGIN, BG_HEAVY_KEEP_TAIL,
    BG_HEAVY_MIN_BYTES, BG_IDLE, BG_KEEP_TAIL, BG_MIN_PACK_EXTRA, CHUNK_PACE, UNPACK_GRACE,
};

/// Non-identifying reason why a background transcript is not currently eligible for cold packing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IneligibleReason {
    #[cfg(feature = "perf-monitor")]
    ParkedServer,
    BelowMinMessages,
    OtherWindow,
    BlockedLive,
    NoAnchor,
    ProtectedTail,
    SingleTurn,
    UnsettledWork,
}

/// Read-only cold-pack classification for one resident transcript during export attribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptPackClass {
    /// Currently visible active session in this window.
    Foreground,
    /// Background transcript with a complete-turn prefix `0..avail` ready to pack.
    BgEligibleReady { avail: usize },
    /// Background transcript with a complete-turn prefix `0..avail` structurally eligible, waiting
    /// on cooldown or post-unpack grace (`remaining_ms: Some(ms)` while cooling, `None` if untracked).
    BgEligibleCooling { avail: usize, remaining_ms: Option<u64> },
    /// Background transcript not currently eligible for cold packing.
    BgIneligible(IneligibleReason),
}

/// Read-only snapshot of `cold_pack::Driver` policy constants and live cooldown timing for export.
#[cfg(feature = "perf-monitor")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColdPackTiming {
    pub cooldown_ms: u64,
    pub chunk_pace_ms: u64,
    pub keep_tail_messages: u64,
    pub min_pack_extra_messages: u64,
    pub driver_phase: &'static str,
    pub wake_slot: &'static str,
    pub next_due_in_ms: Option<u64>,
    pub cooling_tracked_count: u64,
    pub cooling_cooled_count: u64,
    pub max_cooldown_elapsed_ms: Option<u64>,
}

/// Read-only evaluator sharing the exact cold-pack guard rules between `pick_cold_candidate`
/// and export-time transcript attribution (zero mutation, zero `Tracked` bumps, zero decode).
pub struct ColdPackInspector<'a> {
    host: &'a dyn ColdPackHost,
    active_id: Option<&'a str>,
    active_root: OnceCell<&'a str>,
    parents: OnceCell<FxHashMap<&'a str, Option<&'a str>>>,
    other_shown: Vec<String>,
    near_top: Option<std::cell::Ref<'a, NearTopState>>,
}

impl<'a> ColdPackInspector<'a> {
    pub(super) fn capture_with_active(host: &'a dyn ColdPackHost, active_id: Option<&'a str>) -> Self {
        let other_shown = host.other_windows_shown();
        let near_top = host.refs().near_top.try_borrow().ok();
        Self {
            host,
            active_id,
            active_root: OnceCell::new(),
            parents: OnceCell::new(),
            other_shown,
            near_top,
        }
    }

    fn parents(&self) -> &FxHashMap<&'a str, Option<&'a str>> {
        let sessions = self.host.refs().sessions;
        self.parents.get_or_init(|| build_parent_map(sessions))
    }

    #[cfg(feature = "perf-monitor")]
    pub fn capture(host: &'a dyn ColdPackHost) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self::capture_with_active(host, host.refs().active_session)
        }
        #[cfg(target_arch = "wasm32")]
        {
            if let Some(hooks) = super::split::hooks() {
                return (hooks.inspector_capture)(host);
            }
            super::split::request_load();
            Self {
                host,
                active_id: host.refs().active_session,
                active_root: OnceCell::new(),
                parents: OnceCell::new(),
                other_shown: Vec::new(),
                near_top: None,
            }
        }
    }

    #[cfg(all(feature = "perf-monitor", target_arch = "wasm32"))]
    pub(super) fn capture_impl(host: &'a dyn ColdPackHost) -> Self {
        Self::capture_with_active(host, host.refs().active_session)
    }

    #[cfg(feature = "perf-monitor")]
    pub fn timing(&self, now: Instant) -> ColdPackTiming {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.host.refs().driver.borrow().timing(now)
        }
        #[cfg(target_arch = "wasm32")]
        {
            if let Some(hooks) = super::split::hooks() {
                return (hooks.inspector_timing)(self, now);
            }
            super::split::request_load();
            ColdPackTiming {
                cooldown_ms: BG_IDLE.as_millis() as u64,
                chunk_pace_ms: CHUNK_PACE.as_millis() as u64,
                keep_tail_messages: BG_KEEP_TAIL as u64,
                min_pack_extra_messages: BG_MIN_PACK_EXTRA as u64,
                driver_phase: "idle",
                wake_slot: "synced",
                next_due_in_ms: None,
                cooling_tracked_count: 0,
                cooling_cooled_count: 0,
                max_cooldown_elapsed_ms: None,
            }
        }
    }

    #[cfg(all(feature = "perf-monitor", target_arch = "wasm32"))]
    pub(super) fn timing_impl(&self, now: Instant) -> ColdPackTiming {
        self.host.refs().driver.borrow().timing(now)
    }

    #[cfg(feature = "perf-monitor")]
    pub fn classify_active(&self, sid: &str, t: &Transcript, now: Instant) -> TranscriptPackClass {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.evaluate(sid, t, now).0
        }
        #[cfg(target_arch = "wasm32")]
        {
            if let Some(hooks) = super::split::hooks() {
                return (hooks.inspector_classify_active)(self, sid, t, now);
            }
            super::split::request_load();
            if self.active_id == Some(sid) {
                TranscriptPackClass::Foreground
            } else {
                TranscriptPackClass::BgEligibleCooling { avail: 0, remaining_ms: None }
            }
        }
    }

    #[cfg(all(feature = "perf-monitor", target_arch = "wasm32"))]
    pub(super) fn classify_active_impl(
        &self,
        sid: &str,
        t: &Transcript,
        now: Instant,
    ) -> TranscriptPackClass {
        self.evaluate(sid, t, now).0
    }

    fn modal_open(&self) -> bool {
        self.host.guard(PackGuard::ModalOpen)
    }

    pub(super) fn is_live_running(&self, sid: &str, t: &Transcript) -> bool {
        self.host.refs().running.contains(sid) || t.busy()
    }

    /// Full commit-time eligibility recheck for an off-UI compressed chunk: re-runs the exact
    /// foreground or background eligibility rules (viewport margin, line-reveal, running
    /// descendants, `in_active_family`, `modal_open`, `ends.place` scroll anchor, unfinished
    /// todos, unsettled work, `count <= avail`, and `messages.len() - count >= keep_tail`).
    pub(super) fn can_apply_job(
        &self,
        sid: &str,
        t: &Transcript,
        count: usize,
        is_active: bool,
        now: Instant,
    ) -> bool {
        if count == 0 || count >= t.messages.len() {
            return false;
        }
        if is_active {
            if self.active_id != Some(sid) {
                return false;
            }
            let Some((avail, keep_tail, due)) = self.evaluate_foreground(sid, t, now) else {
                return false;
            };
            due.is_none() && count <= avail && t.messages.len().saturating_sub(count) >= keep_tail
        } else {
            if self.active_id == Some(sid) {
                return false;
            }
            let (class, keep_tail, _) = self.evaluate(sid, t, now);
            matches!(class, TranscriptPackClass::BgEligibleReady { avail }
                if count <= avail && t.messages.len().saturating_sub(count) >= keep_tail)
        }
    }

    /// True when `sid` belongs to the active session's parent/child family tree. Busy child
    /// subagents must stay hot (never cold-packing even older completed turns) because:
    /// - `agent_rows::calls` (`earlier_run` / `finished`) and `agent_rows::steps_of`
    ///   (`features/timeline-extras/src/agent_rows/`) scan child `&t.messages` newest-first
    ///   without unpacking cold chunks to compute `Done`/`Steered`, earlier-call steps, answer,
    ///   and duration for multi-call steered children;
    /// - `ChildSummary::new` / `ChildSummary::sync_from` (`session/events/child_summary.rs`) walk
    ///   hot messages from index `0` (`mix_slot(abs_idx, ...)`), so draining older turns shifts
    ///   slot indices and invalidates the parent's `shown_transcript_stamp`.
    fn in_active_family(&self, sid: &str) -> bool {
        let Some(active_id) = self.active_id else {
            return false;
        };
        let parents = self.parents();
        let active_root = *self
            .active_root
            .get_or_init(|| root_session_id(parents, active_id));
        root_session_id(parents, sid) == active_root
    }

    fn has_running_shell_or_job(&self, sid: &str) -> bool {
        self.host.any_running_work(sid, &mut |_| true)
    }

    /// Returns the `keep_tail` required to keep the active final turn (`last_user..`) and every
    /// turn that initiated a running background shell or job for `sid` hot in `t.messages`.
    /// Returns `None` (blocking packing as `BlockedLive`) when no older completed turn precedes
    /// the protected boundary or when any running shell/job cannot be matched to a hot tool call.
    fn live_work_min_keep(&self, sid: &str, t: &Transcript) -> Option<usize> {
        let last_user = t.messages.iter().rposition(|m| matches!(m, Message::User { .. }))?;
        if last_user == 0 {
            return None;
        }
        let mut hot_from = last_user;
        let missing = self.host.any_running_work(sid, &mut |work| {
            let mi = match work {
                RunningWork::Shell { id, call } => t.messages.iter().position(|m| {
                    message_has_tool(m, |tool| {
                        (!call.is_empty() && &*tool.id == call)
                            || tool.payload.summary().shell_id() == Some(id)
                    })
                }),
                RunningWork::Job { id, shell_id } => t.messages.iter().position(|m| {
                    message_has_tool(m, |tool| {
                        tool.payload.summary().job_id_str() == Some(id)
                            || shell_id.is_some_and(|s| tool.payload.summary().shell_id() == Some(s))
                    })
                }),
            };
            let Some(mi) = mi else {
                return true;
            };
            let turn_start = turn_start_of(&t.messages, mi);
            if turn_start == 0 || !matches!(t.messages[turn_start], Message::User { .. }) {
                return true;
            }
            hot_from = hot_from.min(turn_start);
            false
        });
        if missing {
            return None;
        }
        Some(t.messages.len().saturating_sub(hot_from))
    }

    fn blocked_structural(&self, sid: &str) -> bool {
        self.near_top.as_ref().is_some_and(|n| n.wants_poll(sid))
            || self.host.session_guard(sid, SessionGuard::BlockedStructural)
    }

    fn blocked_live(&self, sid: &str, t: &Transcript) -> bool {
        self.blocked_structural(sid)
            || self.is_live_running(sid, t)
            || self.has_running_shell_or_job(sid)
    }

    pub(super) fn evaluate(
        &self,
        sid: &str,
        t: &Transcript,
        now: Instant,
    ) -> (TranscriptPackClass, usize, Option<Instant>) {
        if self.active_id == Some(sid) {
            return (TranscriptPackClass::Foreground, 0, None);
        }
        if t.messages.len() <= BG_HEAVY_KEEP_TAIL {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::BelowMinMessages), 0, None);
        }
        // Never pack a transcript displayed in another window (it may be scrolled up there).
        if self.other_shown.iter().any(|o| o.as_str() == sid) {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::OtherWindow), 0, None);
        }
        if self.blocked_structural(sid) {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::BlockedLive), 0, None);
        }
        let live_work = self.is_live_running(sid, t) || self.has_running_shell_or_job(sid);
        if live_work && (self.modal_open() || self.in_active_family(sid)) {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::BlockedLive), 0, None);
        }
        // For busy background sessions (or sessions with a running shell/job), strictly protect
        // from `min(last_user, earliest running shell/job turn)` onward so only older completed
        // turns strictly before the active work may pack.
        let live_min_keep = if live_work {
            let Some(min_keep) = self.live_work_min_keep(sid, t) else {
                return (TranscriptPackClass::BgIneligible(IneligibleReason::BlockedLive), 0, None);
            };
            min_keep
        } else {
            0
        };
        let refs = self.host.refs();
        let ends = refs.ends;
        let normal_floor = BG_KEEP_TAIL.max(live_min_keep);
        let Some(mut normal_keep) = background_keep_tail(ends, sid, &t.messages, normal_floor) else {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::NoAnchor), 0, None);
        };
        if let Some(todo_keep) = t.unfinished_todo_keep_tail(normal_keep) {
            normal_keep = normal_keep.max(todo_keep);
        }
        let normal_pick = (t.messages.len() > normal_keep.saturating_add(BG_MIN_PACK_EXTRA))
            .then(|| t.packable_turn_prefix(normal_keep).map(|avail| (avail, normal_keep)))
            .flatten();
        let chosen = normal_pick.or_else(|| {
            let heavy_floor = BG_HEAVY_KEEP_TAIL.max(live_min_keep);
            let mut heavy_keep = background_keep_tail(ends, sid, &t.messages, heavy_floor)?;
            if let Some(todo_keep) = t.unfinished_todo_keep_tail(heavy_keep) {
                heavy_keep = heavy_keep.max(todo_keep);
            }
            let avail = t.packable_turn_prefix(heavy_keep)?;
            (t.prefix_retained_bytes(avail) >= BG_HEAVY_MIN_BYTES).then_some((avail, heavy_keep))
        });
        let Some((avail, keep_tail)) = chosen else {
            let reason = if t.messages.len() <= BG_KEEP_TAIL + BG_MIN_PACK_EXTRA {
                IneligibleReason::BelowMinMessages
            } else if live_work && t.messages.len() <= live_min_keep.saturating_add(BG_MIN_PACK_EXTRA) {
                IneligibleReason::BlockedLive
            } else if t.messages.len() <= normal_keep.saturating_add(BG_MIN_PACK_EXTRA) {
                IneligibleReason::ProtectedTail
            } else {
                IneligibleReason::SingleTurn
            };
            return (TranscriptPackClass::BgIneligible(reason), normal_keep, None);
        };
        let check_end = if live_work { avail } else { t.messages.len() };
        if t.has_unsettled_work(0..check_end) {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::UnsettledWork), keep_tail, None);
        }
        let tab_idle = refs.driver.borrow().idle.get(sid).copied();
        match tab_idle {
            Some(TabIdle::Cooling { since, grace_until }) => {
                let mut due = since + BG_IDLE;
                if let Some(g) = grace_until {
                    due = due.max(g);
                }
                if let Some(at) = self.host.unpacked_at(sid) {
                    due = due.max(at + UNPACK_GRACE);
                }
                if now < due {
                    let rem = u64::try_from(due.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
                    (TranscriptPackClass::BgEligibleCooling { avail, remaining_ms: Some(rem) }, keep_tail, Some(due))
                } else {
                    (TranscriptPackClass::BgEligibleReady { avail }, keep_tail, None)
                }
            }
            _ => (TranscriptPackClass::BgEligibleCooling { avail, remaining_ms: None }, keep_tail, None),
        }
    }

    /// Evaluates whether the currently visible active tab is completely idle, bottom-pinned, free
    /// of active modals/overlays/subagents/line-reveal, and has settled complete turns strictly
    /// above the visible viewport ready for off-viewport cold packing.
    pub(super) fn evaluate_foreground(
        &self,
        sid: &str,
        t: &Transcript,
        now: Instant,
    ) -> Option<(usize, usize, Option<Instant>)> {
        if t.messages.len() <= ACTIVE_HEAVY_KEEP_TAIL
            || self.host.guard(PackGuard::AnyOtherLiveWindow)
            || self.blocked_live(sid, t)
        {
            return None;
        }
        let refs = self.host.refs();
        if !refs.running.is_empty() && has_running_descendant_in(self.parents(), refs.running, sid) {
            return None;
        }
        if self.modal_open() {
            return None;
        }
        let ends = refs.ends;
        if !ends.at_end(sid) || ends.due(sid) || t.has_unsettled_work(0..t.messages.len()) {
            return None;
        }
        // Strictly above the visible viewport: defer when viewport/visible-rows are unknown,
        // row 0 is still visible (`scrolled_above().is_some()`), or anchor cannot be verified.
        let marks = ends.recall.marks(sid);
        marks.viewport_height()?;
        if marks.scrolled_above().is_some() {
            return None;
        }
        let (first_visible_key, _) = ends.recall.place(sid)?;
        let first_visible_msg = t.messages.iter().position(|m| {
            let id = m.id();
            !id.is_empty() && row_key_has_id(&first_visible_key, id)
        })?;
        let first_visible_turn = turn_start_of(&t.messages, first_visible_msg);
        let safe_before = first_visible_turn.saturating_sub(ACTIVE_VIEWPORT_MARGIN);
        if safe_before == 0 {
            return None;
        }
        let viewport_keep = t.messages.len().saturating_sub(safe_before);
        let (avail, keep_tail) = active_pack_selection(t, viewport_keep)?;

        if is_line_draining(refs.line_hold, sid, &t.messages) {
            return Some((0, 0, Some(now + CHUNK_PACE)));
        }

        let tab_idle = refs.driver.borrow().idle.get(sid).copied();
        let Some(TabIdle::Active { idle_since, grace_until }) = tab_idle else {
            return None;
        };
        let mut due = idle_since + ACTIVE_IDLE;
        if let Some(g) = grace_until {
            due = due.max(g);
        }
        if let Some(at) = self.host.unpacked_at(sid) {
            due = due.max(at + UNPACK_GRACE);
        }
        if now < due {
            Some((avail, keep_tail, Some(due)))
        } else {
            Some((avail, keep_tail, None))
        }
    }
}

fn active_pack_selection(t: &Transcript, viewport_keep: usize) -> Option<(usize, usize)> {
    let mut normal_keep = ACTIVE_KEEP_TAIL.max(viewport_keep);
    if let Some(todo_keep) = t.unfinished_todo_keep_tail(normal_keep) {
        normal_keep = normal_keep.max(todo_keep);
    }
    if t.messages.len() > normal_keep.saturating_add(ACTIVE_MIN_PACK_EXTRA)
        && let Some(avail) = t.packable_turn_prefix(normal_keep)
    {
        return Some((avail, normal_keep));
    }
    let mut heavy_keep = ACTIVE_HEAVY_KEEP_TAIL.max(viewport_keep);
    if let Some(todo_keep) = t.unfinished_todo_keep_tail(heavy_keep) {
        heavy_keep = heavy_keep.max(todo_keep);
    }
    let avail = t.packable_turn_prefix(heavy_keep)?;
    (t.prefix_retained_bytes(avail) >= ACTIVE_HEAVY_MIN_BYTES).then_some((avail, heavy_keep))
}

pub(super) fn is_line_draining(
    line_hold: &session_view::line_reveal::Hold,
    sid: &str,
    messages: &[Message],
) -> bool {
    messages.iter().rev().take(8).any(|m| match m {
        Message::Assistant(a) => line_hold.is_draining(sid, &a.id),
        _ => false,
    })
}

/// Maps each session ID to its first-seen `parent` so ancestor walks stay `O(1)` per hop while
/// matching `sessions.iter().find(|s| s.id == cur).and_then(|s| s.parent.as_deref())`.
fn build_parent_map(sessions: &[SessionInfo]) -> FxHashMap<&str, Option<&str>> {
    let mut parents = FxHashMap::with_capacity_and_hasher(sessions.len(), Default::default());
    for s in sessions {
        parents.entry(s.id.as_str()).or_insert(s.parent.as_deref());
    }
    parents
}

/// Walks `SessionInfo::parent` links (capped at 8 hops) to the root ancestor of `sid`.
fn root_session_id<'a, 'b>(parents: &FxHashMap<&'a str, Option<&'a str>>, sid: &'b str) -> &'b str
where
    'a: 'b,
{
    let mut cur = sid;
    for _ in 0..8 {
        let Some(parent) = parents.get(cur).copied().flatten() else {
            break;
        };
        cur = parent;
    }
    cur
}

pub(super) fn has_running_descendant(
    sessions: &[SessionInfo],
    running: &HashSet<String>,
    ancestor: &str,
) -> bool {
    if running.is_empty() || sessions.is_empty() {
        return false;
    }
    let parents = build_parent_map(sessions);
    has_running_descendant_in(&parents, running, ancestor)
}

fn has_running_descendant_in(
    parents: &FxHashMap<&str, Option<&str>>,
    running: &HashSet<String>,
    ancestor: &str,
) -> bool {
    if running.is_empty() || parents.is_empty() {
        return false;
    }
    running.iter().any(|rid| {
        let mut cur = rid.as_str();
        for _ in 0..8 {
            let Some(parent) = parents.get(cur).copied().flatten() else {
                return false;
            };
            if parent == ancestor {
                return true;
            }
            cur = parent;
        }
        false
    })
}

fn background_keep_tail(
    ends: &session_view::jump::Ends,
    sid: &str,
    messages: &[Message],
    floor: usize,
) -> Option<usize> {
    if ends.at_end(sid) {
        return Some(floor);
    }
    let (row_key, _) = ends.place(sid)?;
    let anchor = messages.iter().position(|m| {
        let id = m.id();
        !id.is_empty() && row_key_has_id(&row_key, id)
    })?;
    let turn_start = turn_start_of(messages, anchor);
    let hot_from = turn_start.saturating_sub(ANCHOR_MARGIN);
    Some(messages.len().saturating_sub(hot_from).max(floor))
}

/// Exact token-boundary match for message `id` inside a timeline `row_key` (e.g. `u-msg_1` matches
/// `msg_1` while `u-msg_10` and `u-xmsg_1` do not).
fn row_key_has_id(row_key: &str, id: &str) -> bool {
    let is_id_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = row_key.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = row_key[start..].find(id) {
        let pos = start + rel;
        let end = pos + id.len();
        let left_ok = pos == 0 || !is_id_byte(bytes[pos - 1]);
        let right_ok = end == bytes.len() || !is_id_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = pos + row_key[pos..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn message_has_tool(m: &Message, mut pred: impl FnMut(&ToolPart) -> bool) -> bool {
    let parts = match m {
        Message::Assistant(a) => &a.parts,
        Message::Note { step, .. } => &step.parts,
        _ => return false,
    };
    parts.iter().any(|p| matches!(p, Part::Tool(t) if pred(t)))
}

fn turn_start_of(messages: &[Message], idx: usize) -> usize {
    messages[..=idx]
        .iter()
        .rposition(|m| matches!(m, Message::User { .. }))
        .unwrap_or(idx)
}
