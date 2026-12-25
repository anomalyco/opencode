//! Turn-end `Working -> Copy` handoff state (`LandingOwner`, `Handoff`) and active reply-row lookup.

use opencode_kit::model::{Assistant, Message, NoticeKind, Part, TextPhase, Transcript};

use super::ops::{WorkingOps, with_transcript};
use crate::TimelineHost;
use crate::detail::{Category, Detail, Placement};
use crate::run_state::LiveActivity;

/// A missing growth callback can release Copy only after this long without
/// a change in the owning row's presented size.
pub(super) const STALL: f64 = 0.28;

/// Spacing between saved [`TurnFold`] checkpoints inside the active turn after `last_anchor`.
const CHECKPOINT_STRIDE: usize = 64;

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
pub(super) type TurnInfoRef<'a> = (&'a str, Option<&'a LandingOwner>, &'a str);
type BusyInputs = (bool, bool, bool, bool);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TextHit {
    mi: usize,
    pi: usize,
    ord: usize,
}

#[derive(Clone, Copy)]
struct FoldCfg<'a> {
    detail: &'a Detail,
    turn_diffs: bool,
    executing: bool,
    comm_separate: bool,
}

impl<'a> FoldCfg<'a> {
    fn new(detail: &'a Detail, turn_diffs: bool, executing: bool) -> Self {
        Self {
            detail,
            turn_diffs,
            executing,
            comm_separate: detail.placement(Category::Commentary) == Placement::Separate,
        }
    }
}

/// Exact single-pass left-to-right fold state over `vis[last_anchor + 1..]` matching
/// `turns::last_separate_text` (and `turns::commentary` / `turns::run_commentary`) without
/// allocating `Vec<Entry>` or a commentary table on every streaming token delta.
#[derive(Clone, Copy, Default)]
struct TurnFold {
    has_changed: bool,
    /// Carries the 1-message lookahead (`vis[mi]` interrupted assistant followed by assistant)
    /// backward-free so every saved checkpoint depends strictly on `vis[base..checkpoint]`.
    prev_interrupted_assistant: bool,
    turn_start: Option<usize>,
    step_live: bool,
    prev_run_sep: Option<TextHit>,
    cur_last_visible: Option<TextHit>,
    cur_last_final: Option<TextHit>,
    cur_last_plain_after_tool: Option<TextHit>,
    cur_last_step_aborted: bool,
}

impl TurnFold {
    fn new(has_changed_prefix: bool) -> Self {
        Self { has_changed: has_changed_prefix, ..Self::default() }
    }

    fn reset_run(&mut self) {
        self.cur_last_visible = None;
        self.cur_last_final = None;
        self.cur_last_plain_after_tool = None;
        self.cur_last_step_aborted = false;
    }

    fn reset_turn(&mut self) {
        self.turn_start = None;
        self.step_live = false;
        self.prev_run_sep = None;
        self.reset_run();
    }

    fn run_winner(&self, comm_separate: bool, run_settled: bool) -> Option<TextHit> {
        if comm_separate {
            return self.cur_last_visible;
        }
        if let Some(ans) = self.cur_last_final.max(self.cur_last_plain_after_tool) {
            return Some(ans);
        }
        if run_settled && !self.cur_last_step_aborted {
            return self.cur_last_visible;
        }
        None
    }

    fn step(&mut self, t: &Transcript, shown: usize, mi: usize, m: &Message, cfg: FoldCfg<'_>) {
        if self.prev_interrupted_assistant && matches!(m, Message::Assistant(_)) {
            self.reset_turn();
        }
        self.prev_interrupted_assistant = false;
        match m {
            Message::Assistant(a) => {
                if cfg.turn_diffs && !a.changed().is_empty() {
                    self.has_changed = true;
                }
                self.turn_start.get_or_insert(mi);
                let interrupted = is_interrupted(a);
                self.prev_interrupted_assistant = interrupted;
                self.cur_last_step_aborted = interrupted;
                self.step_live = (!a.has_error() || a.retry().is_some())
                    && !interrupted
                    && (a.completed.is_none() || cfg.executing);
                let mut ord = 0usize;
                for (pi, part) in a.parts.iter().enumerate() {
                    match part {
                        Part::Text { text } => {
                            let text_ord = ord;
                            ord += 1;
                            if text.is_blank() {
                                continue;
                            }
                            let hit = TextHit { mi, pi, ord: text_ord };
                            self.cur_last_visible = Some(hit);
                            if !cfg.comm_separate {
                                match a.text_phase(pi) {
                                    Some(TextPhase::FinalAnswer) => self.cur_last_final = Some(hit),
                                    Some(TextPhase::Commentary) => {}
                                    None => self.cur_last_plain_after_tool = Some(hit),
                                }
                            }
                        }
                        Part::Tool(_) => {
                            self.cur_last_plain_after_tool = None;
                        }
                        Part::Reasoning { .. } => {}
                    }
                }
            }
            Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_)) => {
                if cfg.turn_diffs && self.has_changed {
                    self.has_changed = false;
                    self.reset_turn();
                } else if self.turn_start.is_some() {
                    if let Some(winner) = self.run_winner(cfg.comm_separate, true) {
                        self.prev_run_sep = Some(winner);
                    }
                    self.reset_run();
                    self.step_live = false;
                }
            }
            Message::Notice(n) if crate::timeline::echoes_user_shell_in(t, shown, n) => {}
            Message::Notice(n) if crate::detail::notice_folds(n, cfg.detail) => {
                self.turn_start.get_or_insert(mi);
            }
            Message::Notice(n) => {
                if self.turn_start.is_some()
                    && crate::detail::notice_placement(n, cfg.detail) != Placement::Hidden
                {
                    self.reset_turn();
                }
            }
            Message::Compaction(_) | Message::Note { .. } | Message::User { .. } => {
                self.reset_turn();
            }
        }
    }
}

struct FoldCache {
    base: usize,
    /// Index of the cached [`Self::prefix`] snapshot (strictly before the trailing message when
    /// `vis.len() > base`, so deltas into the final streaming message step only 1 message).
    prefix_end: usize,
    prefix: TurnFold,
    /// `checkpoints[k]` stores the fold state immediately before
    /// `base + (k + 1) * CHECKPOINT_STRIDE`.
    checkpoints: Vec<TurnFold>,
    owner_hit: Option<TextHit>,
}

impl FoldCache {
    fn new(base: usize, has_changed_prefix: bool) -> Self {
        Self {
            base,
            prefix_end: base,
            prefix: TurnFold::new(has_changed_prefix),
            checkpoints: Vec::new(),
            owner_hit: None,
        }
    }

    fn advance(
        &mut self,
        t: &Transcript,
        vis: &[Message],
        changed_from: usize,
        has_changed_prefix: bool,
        cfg: FoldCfg<'_>,
    ) -> TurnFold {
        let tail_at = changed_from.clamp(self.base, vis.len());
        let (resume_at, mut fold) = if tail_at >= self.prefix_end {
            (self.prefix_end, self.prefix)
        } else {
            let slot = (tail_at - self.base) / CHECKPOINT_STRIDE;
            match slot.checked_sub(1).and_then(|k| self.checkpoints.get(k).copied()) {
                Some(saved) => (self.base + slot * CHECKPOINT_STRIDE, saved),
                None => (self.base, TurnFold::new(has_changed_prefix)),
            }
        };
        let next_prefix_end = vis.len().saturating_sub(1).max(self.base);
        let keep = (resume_at - self.base).div_ceil(CHECKPOINT_STRIDE).saturating_sub(1);
        self.checkpoints.truncate(keep);
        let mut next_prefix = fold;
        for (delta, m) in vis[resume_at..].iter().enumerate() {
            let mi = resume_at + delta;
            let off = mi - self.base;
            if off > 0 && off.is_multiple_of(CHECKPOINT_STRIDE) {
                self.checkpoints.push(fold);
            }
            if mi == next_prefix_end {
                next_prefix = fold;
            }
            fold.step(t, vis.len(), mi, m, cfg);
        }
        self.prefix_end = next_prefix_end;
        self.prefix = next_prefix;
        fold
    }
}

struct AnchorState {
    index: usize,
    has_changed_prefix: bool,
    fold: FoldCache,
}

pub(super) struct TurnInfoCache {
    source_id: u64,
    session: String,
    version: u64,
    revert: Option<String>,
    detail: Detail,
    turn_diffs: bool,
    busy: BusyInputs,
    vis_len: usize,
    last_anchor: Option<AnchorState>,
    info: Option<TurnInfo>,
}

#[derive(Default)]
struct ActiveTurnScan {
    vis_len: usize,
    last_anchor: Option<AnchorState>,
    info: Option<TurnInfo>,
}

fn is_interrupted(a: &Assistant) -> bool {
    a.failure().is_some_and(|f| crate::timeline::interrupted(&f.kind))
}

fn busy_inputs(s: &dyn WorkingOps, session: &str, revert: Option<&str>) -> BusyInputs {
    let run = s.run_state(session);
    let base = run.is_running()
        && revert.is_none()
        && s.working_label_for(session).is_none();
    let blocked = matches!(run.activity(), Some(LiveActivity::WaitingUser(_) | LiveActivity::Retrying));
    (base, blocked, s.is_session_executing(session), run.stopped())
}

fn is_settled(vis: &[Message], step_live: bool, detail: &Detail, busy: BusyInputs) -> bool {
    let (base_busy, blocked, executing, stopped) = busy;
    let trailing_live = base_busy
        && step_live
        && !(blocked && crate::turns::ends_in_thought(vis, detail, executing));
    !trailing_live && !stopped
}

fn fold_reply_hit(
    vis: &[Message],
    fold: &TurnFold,
    detail: &Detail,
    busy: BusyInputs,
    comm_separate: bool,
) -> Option<TextHit> {
    fold.turn_start?;
    let settled = is_settled(vis, fold.step_live, detail, busy);
    fold.run_winner(comm_separate, settled).or(fold.prev_run_sep)
}

/// Matches `turns::text_placement_and_key` / `fallback_step_id` for `Placement::Separate`
/// (`LocKind::Direct`).
fn separate_text_key(session: &str, a_id: &str, hit: TextHit) -> String {
    if !a_id.is_empty() {
        return format!("t-{a_id}-{}", hit.ord);
    }
    if session.is_empty() {
        format!("t-{}-{}-{}", hit.mi, hit.pi, hit.ord)
    } else {
        format!("t-{session}:{}-{}-{}", hit.mi, hit.pi, hit.ord)
    }
}

fn owner_from_hit(vis: &[Message], session: &str, run_key: &str, hit: TextHit) -> Option<LandingOwner> {
    let Message::Assistant(a) = vis.get(hit.mi)? else { return None };
    Some(LandingOwner {
        session: session.to_owned(),
        run_key: run_key.to_owned(),
        reply_id: a.id.clone(),
        part: hit.pi,
        row_key: separate_text_key(session, &a.id, hit),
    })
}

fn resolve_anchor(t: &Transcript, vis: &[Message], turn_diffs: bool) -> Option<(usize, usize, bool)> {
    let last_anchor = t.prev_turn_boundary_before(vis.len())?;
    let run_start = match &vis[last_anchor] {
        Message::User { .. } => {
            let idle = t.prev_idle_before(last_anchor).map_or(0, |i| i + 1);
            t.first_user_in(idle..last_anchor + 1).unwrap_or(last_anchor)
        }
        _ => last_anchor,
    };
    let has_changed_prefix = turn_diffs
        && (run_start..last_anchor).any(|i| matches!(&vis[i], Message::Assistant(a) if !a.changed().is_empty()));
    Some((last_anchor, run_start, has_changed_prefix))
}

fn resolve_turn_reply<'a>(
    t: &Transcript,
    vis: &'a [Message],
    fold: &TurnFold,
    session: &str,
    detail: &Detail,
    busy: BusyInputs,
) -> Option<(&'a str, usize, String)> {
    let start = fold.turn_start?;
    let entries = crate::timeline::entries_for(t, vis.len(), &vis[start..], detail);
    let settled = is_settled(vis, fold.step_live, detail, busy);
    let (entry_off, part, row_key) =
        crate::turns::last_separate_text((session, start), &entries, settled, detail)?;
    let Message::Assistant(a) = vis.get(start + entry_off)? else { return None };
    Some((a.id.as_str(), part, row_key))
}

/// Active turn's `(run_key, reply)` for synchronizing `Handoff` in `working::sync`. Only claims a
/// text part that projects as a top-level `TurnText` row (`turns::last_separate_text`).
fn active_turn_info(
    s: &dyn WorkingOps,
    session: &str,
    revert: Option<&str>,
    detail: &Detail,
    turn_diffs: bool,
    busy: BusyInputs,
) -> ActiveTurnScan {
    with_transcript(s, session, |t| {
        let vis = &t.messages[..t.visible_len(revert)];
        let Some((last_anchor, run_start, has_changed_prefix)) = resolve_anchor(t, vis, turn_diffs) else {
            return ActiveTurnScan { vis_len: vis.len(), ..Default::default() };
        };
        let cfg = FoldCfg::new(detail, turn_diffs, busy.2);
        let mut fold_cache = FoldCache::new(last_anchor + 1, has_changed_prefix);
        let fold = fold_cache.advance(t, vis, last_anchor + 1, has_changed_prefix, cfg);
        let run_key = vis[run_start].id();
        let hit = fold_reply_hit(vis, &fold, detail, busy, cfg.comm_separate);
        let reply = hit.and_then(|h| owner_from_hit(vis, session, run_key, h));
        fold_cache.owner_hit = hit.filter(|_| reply.is_some());
        ActiveTurnScan {
            vis_len: vis.len(),
            last_anchor: Some(AnchorState { index: last_anchor, has_changed_prefix, fold: fold_cache }),
            info: Some((run_key.to_owned(), reply, vis[last_anchor].id().to_owned())),
        }
    })
    .unwrap_or_default()
}

/// Unversioned host lookup, delegating directly to `turns::last_separate_text` with no cache.
fn uncached_turn_info(
    s: &dyn WorkingOps,
    session: &str,
    revert: Option<&str>,
    detail: &Detail,
    turn_diffs: bool,
    busy: BusyInputs,
) -> Option<TurnInfo> {
    with_transcript(s, session, |t| {
        let vis = &t.messages[..t.visible_len(revert)];
        let (last_anchor, run_start, has_changed_prefix) = resolve_anchor(t, vis, turn_diffs)?;
        let cfg = FoldCfg::new(detail, turn_diffs, busy.2);
        let mut fold = TurnFold::new(has_changed_prefix);
        for (delta, m) in vis[last_anchor + 1..].iter().enumerate() {
            fold.step(t, vis.len(), last_anchor + 1 + delta, m, cfg);
        }
        let run_key = vis[run_start].id();
        let reply = resolve_turn_reply(t, vis, &fold, session, detail, busy).map(
            |(reply_id, part, row_key)| LandingOwner {
                session: session.to_owned(),
                run_key: run_key.to_owned(),
                reply_id: reply_id.to_owned(),
                part,
                row_key,
            },
        );
        Some((run_key.to_owned(), reply, vis[last_anchor].id().to_owned()))
    })
    .flatten()
}

/// Updates `TurnInfoCache` in place on streaming deltas strictly after `last_anchor`, resuming
/// from the nearest cached [`TurnFold`] checkpoint at or before `changed_from` and falling back
/// to a full scan on shrinks or edits at/before `last_anchor`.
fn try_update_turn_cache_incremental(
    s: &dyn WorkingOps,
    session: &str,
    version: u64,
    revert: Option<&str>,
    c: &mut TurnInfoCache,
) -> bool {
    let Some(last_anchor) = c.last_anchor.as_ref().map(|a| a.index) else { return false };
    if c.info.is_none() { return false; }
    let Some(changed_from) = s.transcript_changed_from(session, c.version) else { return false };
    if changed_from <= last_anchor { return false; }
    with_transcript(s, session, |t| {
        let vis = &t.messages[..t.visible_len(revert)];
        if vis.len() < c.vis_len
            || !matches!(vis.get(last_anchor), Some(Message::User { .. } | Message::Note { .. }))
        {
            return false;
        }
        if vis.len() == c.vis_len && changed_from >= vis.len() {
            c.version = version;
            return true;
        }
        let tail_start = changed_from.min(c.vis_len);
        // Cover both steered prompts or shell notes inserted inside `changed_from..c.vis_len` and
        // newly revealed messages in `c.vis_len..changed_from` when an unloaded revert boundary
        // resolves later in the transcript.
        if vis[tail_start..].iter().any(|m| matches!(m, Message::User { .. } | Message::Note { .. })) {
            return false;
        }
        let Some(anchor) = c.last_anchor.as_mut() else { return false };
        let cfg = FoldCfg::new(&c.detail, c.turn_diffs, c.busy.2);
        let fold = anchor.fold.advance(t, vis, tail_start, anchor.has_changed_prefix, cfg);
        let next_hit = fold_reply_hit(vis, &fold, &c.detail, c.busy, cfg.comm_separate);
        c.vis_len = vis.len();
        c.version = version;
        if let Some((ref run_key, ref mut slot, _)) = c.info {
            match next_hit {
                Some(hit) => {
                    let same = anchor.fold.owner_hit == Some(hit)
                        && matches!(
                            vis.get(hit.mi),
                            Some(Message::Assistant(a)) if slot.as_ref().is_some_and(|o| o.reply_id == a.id && o.part == hit.pi)
                        );
                    if !same {
                        *slot = owner_from_hit(vis, session, run_key, hit);
                    }
                    anchor.fold.owner_hit = slot.is_some().then_some(hit);
                }
                None => {
                    *slot = None;
                    anchor.fold.owner_hit = None;
                }
            }
        }
        true
    })
    .unwrap_or(false)
}

/// Reads `active_turn_info` from `Working::turn_cache` when all projection inputs match, updating
/// incrementally on streaming deltas after `last_anchor`. Unversioned hosts scan directly.
#[inline(never)]
pub(super) fn read_turn_info(
    s: &dyn WorkingOps,
    session: &str,
    f: &mut dyn FnMut(Option<TurnInfoRef<'_>>),
) {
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
                info: scan.info,
            });
        }
        drop(guard);
        let guard = cache.borrow();
        f(guard.as_ref().and_then(|c| c.info.as_ref()).map(|(rk, r, turn)| (rk.as_str(), r.as_ref(), turn.as_str())));
        return;
    }
    let info = uncached_turn_info(s, session, revert, &detail, turn_diffs, busy);
    f(info.as_ref().map(|(rk, r, turn)| (rk.as_str(), r.as_ref(), turn.as_str())));
}

#[inline(never)]
fn row_owner_impl(s: &dyn WorkingOps, session: &str, row_key: &str, message_id: &str, part: usize) -> Option<LandingOwner> {
    let mut out = None;
    read_turn_info(s, session, &mut |info| {
        out = info.and_then(|(_, owner, _)| {
            let owner = owner?;
            (owner.reply_id == message_id && owner.part == part && owner.row_key == row_key).then(|| owner.clone())
        });
    });
    out
}

/// The owner of reply text row `row_key` (`message_id`'s `part`) when it is the turn's last
/// top-level `TurnText` row. `None` for every other row.
#[inline]
pub fn row_owner<S: TimelineHost>(s: &S, session: &str, row_key: &str, message_id: &str, part: usize) -> Option<LandingOwner> {
    row_owner_impl(s, session, row_key, message_id, part)
}
