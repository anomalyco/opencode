//! Narrow descendant-subagent activity and metadata stamps for session-page regions.

use std::hash::{Hash, Hasher};

use super::tls::{SubagentChildrenEntry, with_subagent_children_cache_mut};
use crate::App;

/// Per-child activity stamp for subagent rows (`child_stamp_in`, background job running, running
/// flag, and 1 Hz `polled_ms` gated on `clock_visible`).
#[derive(Clone, Copy, Hash)]
pub(super) struct ChildActivity {
    pub(super) stamp: u64,
    pub(super) job: bool,
    /// `None` when hidden or settled; `Some(polled_ms)` when a visible tile renders a live timer
    /// so transitioning from hidden (`None`) to visible with a disarmed clock (`Some(None)`) still
    /// triggers one rebuild to refresh the row and re-arm `run_clock`.
    pub(super) clock: Option<Option<i64>>,
    pub(super) running: bool,
}

fn subagent_clock_visible_for_tiles(s: &App, shown: &str) -> bool {
    let _paused = rune::tracked::Paused::new();
    // Conservative: `Marks` lacks child IDs; a drawn completed row keeps 1 Hz on if another runs.
    crate::agent_rows::has_shown_running_subagent_row(s, shown)
        && rune::Tracked::untracked(&s.timeline_fx.ends)
            .recall
            .has_drawn_subagent_row(shown)
}

/// Whether `shown` should keep the 1 Hz subagent elapsed-seconds stamp armed.
/// Classic rows (`!timeline_tiles()`) render no elapsed duration; tile rows (`timeline_tiles()`)
/// do, so the 1 Hz stamp stays armed only while tiles are enabled, a child subagent is running,
/// and any subagent row is in the drawn viewport window (or before a drawn window is retained).
pub(super) fn subagent_clock_visible(s: &App, shown: &str) -> bool {
    rune::Tracked::untracked(&s.settings).timeline_tiles()
        && subagent_clock_visible_for_tiles(s, shown)
}

/// Computes per-child activity for subagent rows, gating `rows.polled_ms()` on `clock_visible`.
pub(super) fn child_activity(s: &App, id: &str, clock_visible: bool) -> ChildActivity {
    use crate::agent_rows::AgentRowsHost;
    let rows = s.kernel.slots.untracked(&crate::agent_rows::AGENT_ROWS);
    let scope = AgentRowsHost::server_scope(s);
    let job = s.child_job_running(id);
    let running = job
        || rows.is_child_running_in(scope, id)
        || rune::Tracked::untracked(&s.running).contains(id);
    let clock = (running && clock_visible).then(|| rows.polled_ms());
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
        let clock_visible = tiles && subagent_clock_visible_for_tiles(s, shown);
        let mut h = std::hash::DefaultHasher::new();
        kids.len().hash(&mut h);
        for &i in kids {
            if let Some(info) = sessions.get(i) {
                let act = child_activity(s, &info.id, clock_visible);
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
