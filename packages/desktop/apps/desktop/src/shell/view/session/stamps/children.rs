//! Narrow descendant-subagent activity and metadata stamps for session-page regions.

use std::hash::{Hash, Hasher};

use super::tls::{SubagentChildrenEntry, with_subagent_children_cache_mut};
use crate::App;

/// Elapsed-time stamp mode for a visible running subagent tile.
#[derive(Clone, Copy)]
pub(super) struct ClockContext {
    visible: bool,
    polled: bool,
    timer: u8,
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
}

fn subagent_clock_context_for_tiles(s: &App, shown: &str, tiles: bool) -> ClockContext {
    let off = ClockContext { visible: false, polled: false, timer: 0 };
    if !tiles {
        return off;
    }
    let _paused = rune::tracked::Paused::new();
    if !crate::agent_rows::has_shown_running_subagent_row(s, shown)
        || !crate::agent_rows::has_drawn_running_subagent_row(s, shown)
    {
        return off;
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
    let tiles = rune::Tracked::untracked(&s.settings).timeline_tiles();
    subagent_clock_context_for_tiles(s, shown, tiles)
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

/// Computes per-child activity for subagent rows, gating `rows.polled_ms()` strictly on
/// `Rolling` or assistive mode and hashing only the width tier for `LiveText` timers.
pub(super) fn child_activity(s: &App, id: &str, ctx: ClockContext) -> ChildActivity {
    use crate::agent_rows::AgentRowsHost;
    let rows = s.kernel.slots.untracked(&crate::agent_rows::AGENT_ROWS);
    let scope = AgentRowsHost::server_scope(s);
    let job = s.child_job_running(id);
    let running = job
        || rows.is_child_running_in(scope, id)
        || rune::Tracked::untracked(&s.running).contains(id);
    let clock = if !running || !ctx.visible {
        ChildClock::Off
    } else if ctx.polled {
        ChildClock::Polled(rows.polled_ms())
    } else {
        ChildClock::Tier(ctx.timer, rows.child_timer_tier_in(scope, id))
    };
    ChildActivity {
        stamp: rows.child_stamp_in(scope, id),
        job,
        clock,
        running,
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
            existing => {
                let mut indices = Vec::new();
                for (i, info) in sessions.iter().enumerate() {
                    if info.parent.is_some()
                        && info.id.as_str() != shown
                        && (info.parent.as_deref() == Some(shown) || s.descends(&info.id, shown))
                    {
                        indices.push(i);
                    }
                }
                indices.shrink_to_fit();
                if let Some(i) = existing {
                    entries[i].lineage = lineage;
                    entries[i].indices = indices;
                    i
                } else {
                    if entries.len() >= CAP {
                        entries.pop_front();
                    }
                    entries.push_back(SubagentChildrenEntry {
                        lineage,
                        shown: shown.to_owned(),
                        indices,
                    });
                    entries.len() - 1
                }
            }
        };
        let kids = &entries[idx].indices;
        if kids.is_empty() {
            return 0;
        }
        let tiles = s.settings.timeline_tiles();
        let clock = subagent_clock_context_for_tiles(s, shown, tiles);
        let mut h = std::hash::DefaultHasher::new();
        kids.len().hash(&mut h);
        for &i in kids {
            if let Some(info) = sessions.get(i) {
                let act = child_activity(s, &info.id, clock);
                if tiles {
                    // A child can acquire its model after its row first appears.
                    if let Some(m) = info.model.as_deref().filter(|m| !m.id.is_empty()) {
                        (&m.provider, &m.id).hash(&mut h);
                    } else {
                        s.own_transcript_summary_version(&info.id).hash(&mut h);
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
        h.finish()
    })
}
