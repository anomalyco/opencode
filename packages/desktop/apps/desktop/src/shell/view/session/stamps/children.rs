//! Narrow descendant-subagent activity and metadata stamps for session-page regions.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use rune::Tracked;

use super::tls::{
    SubagentChildrenEntry, SubagentChildrenKey, TranscriptRefsKey,
    with_subagent_children_cache_mut,
};
use crate::App;

/// Elapsed-time stamp mode for a visible running subagent tile.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ClockContext {
    visible: bool,
    polled: bool,
    timer: u8,
}

impl ClockContext {
    const OFF: Self = Self { visible: false, polled: false, timer: 0 };

    #[inline]
    fn key(self) -> (bool, bool, u8) {
        (self.visible, self.polled, self.timer)
    }
}

/// Per-child elapsed-time stamp component: hashes `polled_ms` only for `Rolling` (or assistive),
/// and `(handle_id, tier)` (`0..=3`) for `LiveText`-driven modes so 1 Hz ticks stay cold while
/// evicted/replaced handles invalidate immediately.
#[derive(Clone, Copy, Hash)]
pub(super) enum ChildClock {
    Off,
    Polled(Option<i64>),
    Tier(u8, Option<(u64, Option<u8>)>),
}

/// Session-wide elapsed-time stamp component for `timeline_fx_stamp`.
#[derive(Clone, Copy, Hash)]
pub(super) enum SessionClock {
    Off,
    Polled(Option<i64>),
    Tier(u8, u64),
}

/// Per-child activity stamp for subagent rows (`child_stamp_in`, background job running, running
/// flag, and mode-appropriate live clock stamp gated on `ClockContext`).
#[derive(Clone, Copy, Hash)]
pub(super) struct ChildActivity {
    pub(super) stamp: u64,
    pub(super) job: bool,
    pub(super) clock: ChildClock,
    pub(super) running: bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready: bool,
}

fn subagent_clock_context_for_tiles(s: &App, shown: &str, tiles: bool) -> ClockContext {
    if !tiles
        || (Tracked::untracked(&s.running).is_empty()
            && s.running_jobs_untracked().next().is_none())
    {
        return ClockContext::OFF;
    }
    let _paused = rune::tracked::Paused::new();
    if !crate::agent_rows::has_shown_running_subagent_row(s, shown)
        || !crate::agent_rows::has_drawn_running_subagent_row(s, shown)
    {
        return ClockContext::OFF;
    }
    let timer = session_view::activity::tiles::timer_of(
        rune::Tracked::untracked(&s.diag.knobs).as_ref(),
    );
    let polled = timer == session_view::activity::tiles::SubagentTimer::Rolling
        || crate::speech::listening(s);
    ClockContext { visible: true, polled, timer: timer as u8 }
}

/// Resolves whether `shown` has a drawn running subagent tile and whether it needs 1 Hz
/// `polled_ms()` invalidation (`Rolling` or assistive) or only width-tier invalidation.
pub(super) fn subagent_clock_context(s: &App, shown: &str) -> ClockContext {
    let tiles = Tracked::untracked(&s.settings).timeline_tiles();
    subagent_clock_context_for_tiles(s, shown, tiles)
}

#[inline]
fn activity_key<'a>(
    s: &'a App,
    shown: &str,
    tiles: bool,
    descendants_only: bool,
) -> (ClockContext, SubagentChildrenKey, &'a str, &'a str) {
    let clock = subagent_clock_context_for_tiles(s, shown, tiles);
    // Replays `s.checkout.state`'s tracked read across O(1) stamp cache hits.
    let scope = crate::agent_rows::active_server_scope(s);
    let active = s.checkout.active_untracked().as_str();
    let tier_gen = if clock.visible && !clock.polled {
        s.kernel
            .slots
            .untracked(&crate::agent_rows::AGENT_ROWS)
            .live_timer_tier_gen()
    } else {
        0
    };
    let key = SubagentChildrenKey {
        sessions_structural: crate::session_cost::sessions_structural_version(s),
        agent_rows: (
            s.kernel.slots.cell_id(&crate::agent_rows::AGENT_ROWS),
            s.kernel.slots.version(&crate::agent_rows::AGENT_ROWS),
        ),
        tier_gen,
        subagent_jobs: s.subagent_jobs_stamp(descendants_only.then_some(shown)),
        running: (Tracked::id(&s.running), Tracked::version(&s.running)),
        tiles,
        is_fixture: matches!(Tracked::untracked(&s.source), crate::Source::Fixture),
        clock: clock.key(),
    };
    (clock, key, scope, active)
}

pub(super) fn refs_activity_key<'a>(
    s: &'a App,
    shown: &str,
) -> (ClockContext, SubagentChildrenKey, &'a str, &'a str) {
    activity_key(s, shown, Tracked::untracked(&s.settings).timeline_tiles(), false)
}

pub(super) fn transcript_refs_key(s: &App, activity: SubagentChildrenKey) -> TranscriptRefsKey {
    let unsynced = !matches!(Tracked::untracked(&s.source), crate::Source::Live { .. })
        || !Tracked::untracked(&s.stops).active_sync.synced();
    let has_unsent = Tracked::untracked(&s.unsent).session_ids().next().is_some();
    TranscriptRefsKey {
        activity,
        session_states: (
            Tracked::id(&s.services.session_states),
            Tracked::version(&s.services.session_states),
        ),
        stops: (Tracked::id(&s.stops), Tracked::version(&s.stops)),
        inboxes: (Tracked::id(&s.inboxes), Tracked::version(&s.inboxes)),
        starts: (Tracked::id(&s.queue.starts), Tracked::version(&s.queue.starts)),
        pending: (Tracked::id(&s.pending), Tracked::version(&s.pending)),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        unsent: (Tracked::id(&s.unsent), Tracked::version(&s.unsent)),
        live_t_ver: (unsynced || has_unsent)
            .then(|| (Tracked::id(&s.transcripts), Tracked::version(&s.transcripts))),
    }
}

/// Session-wide subagent clock stamp for `timeline_fx_stamp`.
pub(super) fn subagent_session_clock(
    s: &App,
    shown: &str,
    rows: &crate::agent_rows::Live,
) -> SessionClock {
    let ctx = subagent_clock_context(s, shown);
    if !ctx.visible {
        return SessionClock::Off;
    }
    if ctx.polled {
        return SessionClock::Polled(rows.polled_ms());
    }
    let scope = crate::agent_rows::AgentRowsHost::server_scope(s);
    SessionClock::Tier(ctx.timer, rows.parent_timer_tier_stamp_in(scope, shown))
}

const INLINE_JOB_CAP: usize = 6;

/// Running `JobKind::Subagent` child session IDs snapshotted once per stamp pass so descendant
/// and transcript-ref loops stay `O(D + J)` instead of `O(D × J)`, with zero heap allocation
/// for up to `INLINE_JOB_CAP` concurrent subagent jobs.
enum RunningSubagentJobs<'a> {
    Empty,
    Inline([&'a str; INLINE_JOB_CAP], usize),
    Set(HashSet<&'a str>),
}

impl<'a> RunningSubagentJobs<'a> {
    fn collect(s: &'a App) -> Self {
        let mut jobs = Self::Empty;
        for j in s.running_jobs_untracked() {
            if let opencode_kit::model::JobKind::Subagent { child_session_id, .. } = &j.kind {
                jobs.insert(child_session_id.as_str());
            }
        }
        jobs
    }

    fn insert(&mut self, id: &'a str) {
        match self {
            Self::Empty => {
                let mut buf = [""; INLINE_JOB_CAP];
                buf[0] = id;
                *self = Self::Inline(buf, 1);
            }
            Self::Inline(buf, len) => {
                if buf[..*len].contains(&id) {
                    return;
                }
                if *len < INLINE_JOB_CAP {
                    buf[*len] = id;
                    *len += 1;
                } else {
                    let mut set = HashSet::with_capacity(INLINE_JOB_CAP * 2);
                    set.extend(buf.iter().copied());
                    set.insert(id);
                    *self = Self::Set(set);
                }
            }
            Self::Set(set) => {
                set.insert(id);
            }
        }
    }

    #[inline]
    fn contains(&self, id: &str) -> bool {
        match self {
            Self::Empty => false,
            Self::Inline(buf, len) => buf[..*len].contains(&id),
            Self::Set(set) => set.contains(id),
        }
    }
}

/// Hoisted per-pass state for per-child activity stamping across descendants and referenced IDs.
pub(super) struct ChildActivityCtx<'a> {
    rows: &'a crate::agent_rows::Live,
    scope: &'a str,
    running: &'a HashSet<String>,
    jobs: RunningSubagentJobs<'a>,
    clock: ClockContext,
    polled_ms: Option<i64>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready: bool,
}

impl<'a> ChildActivityCtx<'a> {
    /// Captures `AGENT_ROWS`, `s.running`, `polled_ms`, and running subagent job IDs once ahead
    /// of a descendant or transcript-ref stamp loop.
    pub(super) fn new(s: &'a App, scope: &'a str, clock: ClockContext) -> Self {
        let rows = s.kernel.slots.untracked(&crate::agent_rows::AGENT_ROWS);
        Self {
            rows,
            scope,
            running: Tracked::untracked(&s.running),
            jobs: RunningSubagentJobs::collect(s),
            clock,
            polled_ms: (clock.visible && clock.polled).then(|| rows.polled_ms()).flatten(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            ready: crate::todos::split::ready_module(s).is_some(),
        }
    }

    /// Computes per-child activity for subagent rows, gating `rows.polled_ms()` strictly on
    /// `Rolling` or assistive mode and hashing only the width tier for `LiveText` timers.
    #[inline]
    pub(super) fn activity(&self, id: &str) -> ChildActivity {
        let job = self.jobs.contains(id);
        let running = job
            || (!self.running.is_empty() && self.running.contains(id))
            || self.rows.is_child_running_in(self.scope, id);
        let clock = if !running || !self.clock.visible {
            ChildClock::Off
        } else if self.clock.polled {
            ChildClock::Polled(self.polled_ms)
        } else {
            ChildClock::Tier(self.clock.timer, self.rows.child_timer_tier_in(self.scope, id))
        };
        ChildActivity {
            stamp: self.rows.child_stamp_in(self.scope, id),
            job,
            clock,
            running,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            ready: self.ready,
        }
    }
}

fn collect_descendant_indices(
    s: &App,
    sessions: &[opencode_kit::model::SessionInfo],
    shown: &str,
    out: &mut Vec<usize>,
) {
    if sessions.len() >= crate::session_catalog::THRESHOLD
        && s.kernel
            .slots
            .untracked(&crate::session_catalog::CATALOG)
            .descendants_into(
                &s.sessions,
                shown,
                crate::session_cost::sessions_catalog_epochs(s),
                out,
            )
    {
        return;
    }
    out.clear();
    for (i, info) in sessions.iter().enumerate() {
        if info.parent.is_some()
            && info.id.as_str() != shown
            && (info.parent.as_deref() == Some(shown) || s.descends(&info.id, shown))
        {
            out.push(i);
        }
    }
}

/// Narrow stamp of descendant subagent `SessionInfo` fields read by `AgentRowsHost::session_info`
/// and subagent rows (`title`, `agent`, `revert`, `archived`, `outcome_str`, `busy`, `idle`,
/// `created`, plus `updated` only when `!running && idle.is_none()` so finished subagent fallback
/// durations stay fresh without live `updated` churn). Caches descendant indices per
/// `(sessions_cell_id, lineage, shown)` so sessions without subagents return `0` in O(1) and
/// gates `polled_ms()` on `has_shown_running_subagent_row(s, shown)`.
pub(in crate::shell::view::session) fn subagent_children_stamp(
    s: &App,
    shown: &str,
    lineage: (u64, u64),
) -> u64 {
    const CAP: usize = 32;
    let sessions = rune::Tracked::untracked(&s.sessions);
    with_subagent_children_cache_mut(|entries| {
        let pos = entries
            .iter()
            .position(|e| e.shown == shown && e.lineage.0 == lineage.0);
        let idx = match pos {
            Some(i) if entries[i].lineage == lineage => i,
            Some(i) => {
                let e = &mut entries[i];
                collect_descendant_indices(s, sessions, shown, &mut e.indices);
                if e.indices.is_empty()
                    || e.indices.capacity() > e.indices.len().saturating_mul(2).saturating_add(8)
                {
                    e.indices.shrink_to_fit();
                }
                e.lineage = lineage;
                e.cached_key = None;
                e.model_less.clear();
                i
            }
            None => {
                let mut indices = Vec::new();
                collect_descendant_indices(s, sessions, shown, &mut indices);
                indices.shrink_to_fit();
                if entries.len() >= CAP {
                    entries.pop_front();
                }
                entries.push_back(SubagentChildrenEntry {
                    lineage,
                    shown: shown.to_owned(),
                    indices,
                    cached_key: None,
                    cached_scope: String::new(),
                    cached_active: String::new(),
                    cached_t_ver: (0, 0),
                    model_less: Vec::new(),
                    cached_stamp: 0,
                });
                entries.len() - 1
            }
        };
        let entry = &mut entries[idx];
        if entry.indices.is_empty() {
            return 0;
        }
        // Keep `s.settings` tracked read on cache hits.
        let tiles = s.settings.timeline_tiles();
        let (clock, key, scope, active) = activity_key(s, shown, tiles, true);
        let cur_t_ver = if entry.model_less.is_empty() {
            (0, 0)
        } else {
            (Tracked::id(&s.transcripts), Tracked::version(&s.transcripts))
        };
        if entry.cached_key == Some(key)
            && entry.cached_scope == scope
            && entry.cached_active == active
            && (entry.model_less.is_empty()
                || entry.cached_t_ver == cur_t_ver
                || entry.model_less.iter().all(|&(i, v)| {
                    sessions
                        .get(i)
                        .is_some_and(|info| s.own_transcript_summary_version(&info.id) == v)
                }))
        {
            entry.cached_t_ver = cur_t_ver;
            return entry.cached_stamp;
        }
        let t_ver = (Tracked::id(&s.transcripts), Tracked::version(&s.transcripts));
        entry.model_less.clear();
        let act_ctx = ChildActivityCtx::new(s, scope, clock);
        // Keep SipHash (`DefaultHasher`) for untrusted server/session strings (opencode#74213).
        let mut h = DefaultHasher::new();
        entry.indices.len().hash(&mut h);
        for &i in &entry.indices {
            if let Some(info) = sessions.get(i) {
                let act = act_ctx.activity(&info.id);
                if tiles {
                    // A child can acquire its model after its row first appears.
                    if let Some(m) = info.model.as_deref().filter(|m| !m.id.is_empty()) {
                        (&m.provider, &m.id).hash(&mut h);
                    } else {
                        let sv = s.own_transcript_summary_version(&info.id);
                        entry.model_less.push((i, sv));
                        sv.hash(&mut h);
                    }
                }
                let settled_updated =
                    (!act.running && info.idle.get().is_none()).then_some(info.updated);
                (
                    info.id.as_str(),
                    &*info.title,
                    info.agent.as_str(),
                    info.revert(),
                    info.archived(),
                    info.outcome_str(),
                    info.busy,
                    info.idle,
                    info.created,
                    settled_updated,
                    act,
                )
                    .hash(&mut h);
            }
        }
        let stamp = h.finish();
        entry.cached_key = Some(key);
        if entry.cached_scope != scope {
            entry.cached_scope.clear();
            entry.cached_scope.push_str(scope);
        }
        if entry.cached_active != active {
            entry.cached_active.clear();
            entry.cached_active.push_str(active);
        }
        entry.cached_t_ver = if entry.model_less.is_empty() { (0, 0) } else { t_ver };
        entry.cached_stamp = stamp;
        stamp
    })
}
