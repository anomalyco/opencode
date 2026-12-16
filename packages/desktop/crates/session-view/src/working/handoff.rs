//! Turn-end `Working -> Copy` handoff state (`LandingOwner`, `Handoff`) and active reply-row lookup.

use crate::TimelineHost;
use crate::detail::Detail;
use crate::run_state::LiveActivity;

/// A missing growth callback can release Copy only after this long without
/// a change in the owning row's presented size.
pub(super) const STALL: f64 = 0.28;

/// The reply row that owns a `Working -> Copy` handoff: the one that must land before Copy
/// shows. A streaming row's completion releases nothing unless it is this row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LandingOwner {
    pub session: String,
    pub run_key: String,
    pub reply_id: String,
    pub part: usize,
    pub row_key: String,
}

/// Explicit turn-end handoff state machine synchronizing `Working -> Copy` with the streaming
/// reply row's `GrowTrack` visual landing (`El::on_growth_settled`), with a stall watchdog.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Handoff {
    #[default]
    Idle,
    /// Turn is actively running or Adaptive Drip is still draining buffered bytes.
    Active { session: String, run_key: String },
    /// The reply is complete but its growth row is still moving.
    Settling { owner: LandingOwner, deadline: f64, height: Option<f32> },
    /// Visual ink landed (or unpinned / Esc / Reduced Motion / tool-only bypassed settling).
    Settled { session: String, run_key: String },
}

pub(super) type TurnInfo = (String, Option<LandingOwner>, String);
type BusyInputs = (bool, bool, bool, bool);

pub(super) struct TurnInfoCache {
    source_id: u64,
    session: String,
    version: u64,
    revert: Option<String>,
    detail: Detail,
    turn_diffs: bool,
    busy: BusyInputs,
    vis_len: usize,
    last_anchor: Option<usize>,
    has_changed_prefix: bool,
    info: Option<TurnInfo>,
}

#[derive(Default)]
struct ActiveTurnScan {
    vis_len: usize,
    last_anchor: Option<usize>,
    has_changed_prefix: bool,
    info: Option<TurnInfo>,
}

fn busy_inputs<S: TimelineHost>(s: &S, session: &str, revert: Option<&str>) -> BusyInputs {
    let run = s.run_state(session);
    let base = run.is_running()
        && revert.is_none()
        && s.working_label_for(session).is_none()
        && s.subagents_awaited(session) == 0;
    let blocked = matches!(run.activity(), Some(LiveActivity::WaitingUser(_) | LiveActivity::Retrying));
    (base, blocked, s.is_session_executing(session), run.stopped())
}

fn resolve_turn_reply<'a>(
    session: &str,
    vis: &'a [opencode_kit::model::Message],
    last_anchor: usize,
    has_changed_prefix: bool,
    detail: &Detail,
    turn_diffs: bool,
    busy: BusyInputs,
) -> Option<(&'a str, usize, String)> {
    use opencode_kit::model::{Message, NoticeKind};
    let mut user_shells = crate::timeline::UserShells::new(vis);
    let mut has_changed = has_changed_prefix;
    let mut turn_start: Option<usize> = None;
    for (mi, m) in vis.iter().enumerate().skip(last_anchor + 1) {
        match m {
            Message::Assistant(a) => {
                if turn_diffs && !a.changed().is_empty() { has_changed = true; }
                turn_start.get_or_insert(mi);
                if a.failure().is_some_and(|f| crate::timeline::interrupted(&f.kind))
                    && matches!(vis.get(mi + 1), Some(Message::Assistant(_)))
                {
                    turn_start = None;
                }
            }
            Message::Notice(n) if n.kind == NoticeKind::Idle => {
                if turn_diffs && has_changed {
                    turn_start = None;
                    has_changed = false;
                }
            }
            Message::Notice(n) if user_shells.echoes(n) => {}
            Message::Notice(n) if crate::detail::notice_folds(n, detail) => { turn_start.get_or_insert(mi); }
            Message::Notice(n) => {
                if turn_start.is_some() && crate::detail::notice_placement(n, detail) != crate::detail::Placement::Hidden {
                    turn_start = None;
                }
            }
            Message::Compaction(_) | Message::Note { .. } | Message::User { .. } => turn_start = None,
        }
    }
    let start = turn_start?;
    let entries = crate::timeline::entries_in(vis, &vis[start..], detail);
    let (base_busy, blocked, executing, stopped) = busy;
    let step_live = entries.iter().rev().find_map(|e| match e {
        crate::turns::Entry::Step(a) => Some(
            (!a.has_error() || a.retry().is_some())
                && !a.failure().is_some_and(|f| crate::timeline::interrupted(&f.kind))
                && (a.completed.is_none() || executing),
        ),
        crate::turns::Entry::Idle => Some(false),
        crate::turns::Entry::Notice(_) | crate::turns::Entry::Skip => None,
    }).unwrap_or(false);
    let trailing_live = base_busy && step_live && !(blocked && crate::turns::ends_in_thought(vis, detail, executing));
    let (entry_off, part, row_key) = crate::turns::last_separate_text((session, start), &entries, !trailing_live && !stopped, detail)?;
    let Message::Assistant(a) = vis.get(start + entry_off)? else { return None };
    Some((a.id.as_str(), part, row_key))
}

/// Active turn's `(run_key, reply)` for synchronizing `Handoff` in `working::sync`. Only claims a
/// text part that projects as a top-level `TurnText` row (`turns::last_separate_text`).
fn active_turn_info<S: TimelineHost>(
    s: &S,
    session: &str,
    revert: Option<&str>,
    detail: &Detail,
    turn_diffs: bool,
    busy: BusyInputs,
) -> ActiveTurnScan {
    use opencode_kit::model::{Message, NoticeKind};
    s.with_transcript(session, |t| {
        let vis = &t.messages[..t.visible_len(revert)];
        let Some(last_anchor) = vis.iter().rposition(|m| matches!(m, Message::User { .. } | Message::Note { .. })) else {
            return ActiveTurnScan { vis_len: vis.len(), ..Default::default() };
        };
        let (run_start, run_key) = match &vis[last_anchor] {
            Message::User { .. } => {
                let idle = vis[..last_anchor]
                    .iter()
                    .rposition(|m| matches!(m, Message::Notice(n) if n.kind == NoticeKind::Idle))
                    .map_or(0, |i| i + 1);
                let rs = (idle..=last_anchor).find(|&i| matches!(vis[i], Message::User { .. })).unwrap_or(last_anchor);
                (rs, vis[rs].id())
            }
            other => (last_anchor, other.id()),
        };
        let has_changed_prefix = turn_diffs
            && (run_start..=last_anchor).any(|i| matches!(&vis[i], Message::Assistant(a) if !a.changed().is_empty()));
        let reply = resolve_turn_reply(session, vis, last_anchor, has_changed_prefix, detail, turn_diffs, busy)
            .map(|(reply_id, part, row_key)| LandingOwner {
                session: session.to_owned(),
                run_key: run_key.to_owned(),
                reply_id: reply_id.to_owned(),
                part,
                row_key,
            });
        ActiveTurnScan {
            vis_len: vis.len(),
            last_anchor: Some(last_anchor),
            has_changed_prefix,
            info: Some((run_key.to_owned(), reply, vis[last_anchor].id().to_owned())),
        }
    })
    .unwrap_or_default()
}

/// Updates `TurnInfoCache` in place on streaming deltas strictly after `last_anchor`, avoiding
/// per-token history rescans (`0..=last_anchor`) and `LandingOwner` / `run_key` string clones.
fn try_update_turn_cache_incremental<S: TimelineHost>(
    s: &S,
    session: &str,
    version: u64,
    revert: Option<&str>,
    c: &mut TurnInfoCache,
) -> bool {
    use opencode_kit::model::Message;
    let Some(last_anchor) = c.last_anchor else { return false };
    if c.info.is_none() { return false; }
    let Some(changed_from) = s.transcript_changed_from(session, c.version) else { return false };
    if changed_from <= last_anchor { return false; }
    s.with_transcript(session, |t| {
        let vis = &t.messages[..t.visible_len(revert)];
        if vis.len() < c.vis_len
            || !matches!(vis.get(last_anchor), Some(Message::User { .. } | Message::Note { .. }))
        {
            return false;
        }
        let tail_start = changed_from.min(vis.len());
        // Steered user prompts or user shell notes can be inserted inside `changed_from..c.vis_len`
        // between prose and a trailing tool message, not only appended after `c.vis_len`.
        if vis[tail_start..].iter().any(|m| matches!(m, Message::User { .. } | Message::Note { .. })) {
            return false;
        }
        let next = resolve_turn_reply(session, vis, last_anchor, c.has_changed_prefix, &c.detail, c.turn_diffs, c.busy);
        c.vis_len = vis.len();
        c.version = version;
        if let Some((ref run_key, ref mut slot, _)) = c.info {
            match next {
                Some((reply_id, part, row_key)) => {
                    let same = slot.as_ref().is_some_and(|o| {
                        o.reply_id == reply_id && o.part == part && o.row_key == row_key
                    });
                    if !same {
                        *slot = Some(LandingOwner {
                            session: session.to_owned(),
                            run_key: run_key.clone(),
                            reply_id: reply_id.to_owned(),
                            part,
                            row_key,
                        });
                    }
                }
                None => *slot = None,
            }
        }
        true
    })
    .unwrap_or(false)
}

/// Reads `active_turn_info` from `Working::turn_cache` when all projection inputs match, updating
/// incrementally on streaming deltas after `last_anchor`. Unversioned hosts scan directly.
pub(super) fn read_turn_info<S: TimelineHost, R>(
    s: &S,
    session: &str,
    f: impl FnOnce(Option<(&str, Option<&LandingOwner>, &str)>) -> R,
) -> R {
    let (source_id, revert) = (s.transcript_source_id(), s.session_revert(session));
    let (detail, turn_diffs, busy) = (s.timeline_detail(), s.turn_diffs(), busy_inputs(s, session, revert));
    if let Some(version) = s.transcript_version(session) {
        let cache = &s.working_state().turn_cache;
        let mut guard = cache.borrow_mut();
        let needs_full = match guard.as_mut() {
            Some(c)
                if c.source_id == source_id
                    && c.session == session
                    && c.revert.as_deref() == revert
                    && c.detail == detail
                    && c.turn_diffs == turn_diffs
                    && c.busy == busy =>
            {
                c.version != version && !try_update_turn_cache_incremental(s, session, version, revert, c)
            }
            _ => true,
        };
        if needs_full {
            let scan = active_turn_info(s, session, revert, &detail, turn_diffs, busy);
            *guard = Some(TurnInfoCache {
                source_id,
                session: session.to_owned(),
                version,
                revert: revert.map(str::to_owned),
                detail,
                turn_diffs,
                busy,
                vis_len: scan.vis_len,
                last_anchor: scan.last_anchor,
                has_changed_prefix: scan.has_changed_prefix,
                info: scan.info,
            });
        }
        drop(guard);
        let guard = cache.borrow();
        return f(guard.as_ref().and_then(|c| c.info.as_ref()).map(|(rk, r, turn)| (rk.as_str(), r.as_ref(), turn.as_str())));
    }
    let scan = active_turn_info(s, session, revert, &detail, turn_diffs, busy);
    f(scan.info.as_ref().map(|(rk, r, turn)| (rk.as_str(), r.as_ref(), turn.as_str())))
}

/// The owner of reply text row `row_key` (`message_id`'s `part`) when it is the turn's last
/// top-level `TurnText` row. `None` for every other row.
pub fn row_owner<S: TimelineHost>(s: &S, session: &str, row_key: &str, message_id: &str, part: usize) -> Option<LandingOwner> {
    read_turn_info(s, session, |info| {
        let (_, owner, _) = info?;
        let owner = owner?;
        (owner.reply_id == message_id && owner.part == part && owner.row_key == row_key).then(|| owner.clone())
    })
}
