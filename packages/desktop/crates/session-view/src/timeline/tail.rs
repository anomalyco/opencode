//! A turn's tail, one row per turn for the session's life (keyed `tail-{turn}`). On the run's
//! turn (`RowContent::TurnTail`) it is the status line while the turn runs (Working, Thinking
//! where thoughts group, what the run waits on with Move to background beside it, a retry's
//! countdown), and it seals in place as the reply's footer, Copy and its meta, or Interrupted,
//! at the same height. On a finished turn (`RowContent::TurnFooter`) it is that turn's settled
//! footer under its words. A later prompt opens its own tail below it, so a tail never moves
//! across a prompt, a notice or a steer. All of it goes by the session's one
//! [`crate::run_state::SessionRunState`].

mod settled;

pub use settled::settled_tail;
pub(super) use settled::sealed_row;


use opencode_kit::model::{CompactionStatus, Message, Transcript};
use opencode_ui::virtual_key::with_stack_key_parts;
use rune::{El, col, el, row, text};

use super::parts::{footer_top, last_reply_text, settled_hover, sources_of};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::run_state::{LiveActivity, TurnTailState};
use crate::style::{INSTANT, UI};
use crate::working::{Activity, COPY, Fades};

/// Aggregated assistant turn metrics passed to [`TimelineHost::message_footer`].
#[derive(Clone, Debug, PartialEq)]
pub struct MessageFooterInfo<'a> {
    pub session_id: &'a str,
    pub message_id: &'a str,
    pub model: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost: f64,
    pub steps: u32,
    pub completed: bool,
}

impl std::hash::Hash for MessageFooterInfo<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (
            self.session_id,
            self.message_id,
            self.model,
            self.provider,
            [
                self.input_tokens,
                self.output_tokens,
                self.reasoning_tokens,
                self.cache_read_tokens,
                self.cache_write_tokens,
            ],
            self.cost.to_bits(),
            self.steps,
            self.completed,
        )
            .hash(state);
    }
}

/// Sums assistant step tokens, cost, model/provider, and step count for the turn containing `idx`.
/// Returns `None` unless `t.messages[idx]` is an assistant message, so a pending user prompt
/// without an assistant step yet never inherits the previous turn's metrics. Uses the first
/// assistant message id in the turn so `messageId` stays stable across steps.
pub(super) fn turn_footer_info<'a>(t: &'a Transcript, idx: usize, completed: bool) -> Option<MessageFooterInfo<'a>> {
    if !matches!(t.messages.get(idx), Some(Message::Assistant(_))) {
        return None;
    }
    let prompt = t.messages[..idx].iter().rposition(|m| matches!(m, Message::User { .. } | Message::Note { .. }));
    let from = prompt.map_or(0, |i| i + 1);
    let end = t.messages[idx..]
        .iter()
        .position(|m| matches!(m, Message::User { .. } | Message::Note { .. }))
        .map_or(t.messages.len(), |n| idx + n);
    let mut message_id = None;
    let mut model = None;
    let mut provider = None;
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    let mut reasoning_tokens = 0u64;
    let mut cache_read_tokens = 0u64;
    let mut cache_write_tokens = 0u64;
    let mut cost = 0.0f64;
    let mut steps = 0u32;
    for msg in t.messages.get(from..end).into_iter().flatten() {
        if let Message::Assistant(a) = msg {
            if message_id.is_none() {
                message_id = Some(a.id.as_str());
            }
            steps = steps.saturating_add(1);
            cost += a.cost;
            if let Some(tok) = a.tokens() {
                input_tokens = input_tokens.saturating_add(tok.input);
                output_tokens = output_tokens.saturating_add(tok.output);
                reasoning_tokens = reasoning_tokens.saturating_add(tok.reasoning);
                cache_read_tokens = cache_read_tokens.saturating_add(tok.cache_read);
                cache_write_tokens = cache_write_tokens.saturating_add(tok.cache_write);
            }
            if let Some(m) = &a.model {
                if !m.id.is_empty() {
                    model = Some(m.id.as_str());
                }
                if !m.provider.is_empty() {
                    provider = Some(m.provider.as_str());
                }
            }
        }
    }
    Some(MessageFooterInfo {
        session_id: &t.session,
        message_id: message_id?,
        model,
        provider,
        input_tokens,
        output_tokens,
        reasoning_tokens,
        cache_read_tokens,
        cache_write_tokens,
        cost,
        steps,
        completed,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TailFold { Actions, Landing }

fn wrap_tail(lane: El, turn_media: Option<El>, extra: Vec<El>) -> El {
    col().w_full().children(turn_media).child(lane.key("lane"))
        .children((!extra.is_empty()).then(|| col().key("plugin-message-footer").w_full().mt(4.0).gap(4.0).children(extra)))
}

fn render_turn_media<S: TimelineHost>(s: &S, p: &Pal, t: &Transcript, reply: usize) -> Option<El> {
    if !s.transcript_media() {
        return None;
    }
    let cfg = crate::media::Config::read(true, s.knobs());
    if !cfg.turn {
        return None;
    }
    let range = crate::media::turn::turn_range(t, reply);
    let last_text = last_reply_text(&t.messages[reply]).filter(|p| p.may_have_inline_media() || s.reply_index(&t.session).is_some()).map_or(std::borrow::Cow::Borrowed(""), opencode_kit::model::ProseText::as_cow);
    let tid = crate::media::turn::turn_id(t, reply);
    let media = crate::media::turn::gallery_for_turn(tid, &t.messages[range], &last_text, &cfg, s.timeline_detail(), s.reply_index(&t.session))?;
    crate::media::gallery::turn_gallery(s, p, &t.session, &media, &cfg, crate::style::content_w().max(0.0))
}

/// Whether the active turn currently shows a running compaction row (`liveCompaction`,
/// `packages/app/src/session/timeline/message-timeline.tsx`, `opencode#68921`), which renders
/// its own Compacting indicator so `Working` steps aside.
pub(super) fn live_compaction(t: &Transcript, revert: Option<&str>) -> bool {
    let visible = &t.messages[..t.visible_len(revert)];
    for msg in visible.iter().rev() {
        match msg {
            Message::Compaction(c) if c.status == CompactionStatus::Running => return true,
            Message::User { .. } | Message::Note { .. } => return false,
            _ => {}
        }
    }
    false
}

/// Resolves `TurnTailState` across server state, Adaptive Drip drain, and `Handoff::Settling`
/// without letting `settling && !raw_busy` pull an already-aborted or stopped turn back into `Live`.
pub(super) fn tail_state<S: TimelineHost>(
    s: &S,
    session: &str,
    run: crate::run_state::SessionRunState,
    raw_busy: bool,
    settling: bool,
    anchor_msg: &Message,
) -> TurnTailState {
    match TurnTailState::of(run, raw_busy || settling, anchor_msg) {
        TurnTailState::Live(_) if settling && !raw_busy => {
            TurnTailState::Live(s.working_state().settling_activity(session).unwrap_or(LiveActivity::Working))
        }
        state => state,
    }
}

/// Shared by the memo stamp and both builders. A stopped producer has no
/// activity even while its last part still owns the reveal and growth tracks.
#[derive(Hash)]
pub(super) struct Lane {
    pub state: TurnTailState,
    pub working: bool,
    pub thought_row: bool,
    pub copy: bool,
    pub mask: Option<[bool; 3]>,
    pub words: &'static str,
    pub heading: Option<String>,
    pub retry: Option<(String, String)>,
    pub shell: Option<crate::working::ShellNote>,
}

/// Whether `turns::fold_turn` projects a trailing live `Block::Thought` under `Placement::Separate`:
/// either a nonblank trailing reasoning part, or a blank/uncompleted one that is literally the final
/// part of the active uncompleted, unhalted assistant step (a blank reasoning followed by an empty
/// text part or hidden/stopped-empty tool is skipped by `turns::fold_turn`).
fn separate_thought_row(messages: &[Message], detail: &crate::detail::Detail, executing: bool) -> bool {
    use opencode_kit::model::{NoticeKind, Part};
    if crate::working::walk_trailing_thoughts(messages, detail, executing, |_, _, body, _| body.is_blank()) {
        return true;
    }
    for m in messages.iter().rev() {
        match m {
            Message::Assistant(a) => {
                return !crate::turns::step_halted(a)
                    && a.completed.is_none()
                    && matches!(
                        a.parts.last(),
                        Some(Part::Reasoning { text, completed, .. }) if completed.is_none() || text.is_blank()
                    );
            }
            Message::Notice(n)
                if !matches!(n.kind, NoticeKind::Idle(_))
                    && (crate::detail::notice_placement(n, detail) == crate::detail::Placement::Hidden
                        || super::echoes_user_shell(n, messages)) => {}
            _ => return false,
        }
    }
    false
}

/// Whether a projected trailing live `Block::Thought` owns the status slot for `t`. A grouped
/// thought can acquire ink before the label dwell expires; the poll timer and the lane must agree
/// on the first frame the row actually exists.
pub(crate) fn thought_row<S: TimelineHost>(s: &S, t: &Transcript, busy: bool, activity: Option<LiveActivity>) -> bool {
    let session = t.session.as_str();
    if !busy || s.working_label_for(session).is_some() || s.session_revert(session).is_some() {
        return false;
    }
    let settings = s.timeline_detail();
    match settings.placement(crate::detail::Category::Thinking) {
        crate::detail::Placement::Separate => {
            activity == Some(LiveActivity::Thinking)
                && separate_thought_row(&t.messages, &settings, s.is_session_executing(session))
        }
        crate::detail::Placement::Grouped
            if !matches!(activity, Some(LiveActivity::Retrying | LiveActivity::WaitingUser(_))) =>
        {
            crate::working::walk_trailing_thoughts(&t.messages, &settings, s.is_session_executing(session), |_, _, body, _| body.is_blank())
        }
        _ => false,
    }
}

struct StatusRowArgs<'a> {
    session: &'a str,
    turn_key: &'a str,
    activity: &'a Activity,
    working: bool,
    drawn: bool,
    delay_in: bool,
    hint: Option<El>,
    landing: bool,
    fades: Option<&'a Fades>,
}

struct FooterArgs<'a> {
    reply: Option<usize>,
    sources: Option<&'a crate::sources_chip::Chip>,
    interrupted: bool,
    shown: bool,
    tracks: Option<&'a Fades>,
    mask: Option<[bool; 3]>,
    y: f32,
}

mod ops {
    use opencode_kit::model::{Message, Transcript};
    use rune::El;

    use super::{
        FooterArgs, MessageFooterInfo, StatusRowArgs, render_turn_media, settled, sources_of, status_row, tail_state,
        thought_row,
    };
    use crate::TimelineHost;
    use crate::palette::Pal;
    use crate::run_state::{LiveActivity, SessionRunState, TurnTailState};
    use crate::sources_chip::Chip;

    pub(super) trait TailOps: 'static {
        fn run_state(&self, session: &str) -> SessionRunState;
        fn line_hold(&self) -> &crate::line_reveal::Hold;
        fn working_state(&self) -> &crate::working::Working;
        fn tail_state(&self, session: &str, run: SessionRunState, flags: (bool, bool), anchor: &Message) -> TurnTailState;
        fn thought_row(&self, t: &Transcript, busy: bool, activity: Option<LiveActivity>) -> bool;
        fn session_revert(&self, session: &str) -> Option<&str>;
        fn open_retry_copy(&self, t: &Transcript, revert: Option<&str>) -> Option<(String, String)>;
        fn working_status(&self, run: SessionRunState) -> &'static str;
        fn active_session_id(&self) -> Option<&str>;
        fn reduced_motion(&self) -> bool;
        fn software_decorative_reduced(&self) -> bool;
        fn smooth_timeline(&self) -> bool;
        fn turn_tail_extra(&self, p: &Pal, session: &str, turn: &str) -> Option<El>;
        fn status_row(&self, p: &Pal, args: StatusRowArgs<'_>) -> El;
        fn sources_of(&self, t: &Transcript, index: usize) -> Option<Chip>;
        fn settled_footer(&self, p: &Pal, t: &Transcript, args: FooterArgs<'_>) -> El;
        fn message_footer_version(&self) -> u64;
        fn message_footer(&self, p: &Pal, info: &MessageFooterInfo<'_>) -> Vec<El>;
        fn render_turn_media(&self, p: &Pal, t: &Transcript, reply: usize) -> Option<El>;
    }

    const _: Option<&dyn TailOps> = None;

    impl<S: TimelineHost> TailOps for S {
        fn run_state(&self, session: &str) -> SessionRunState { <S as TimelineHost>::run_state(self, session) }
        fn line_hold(&self) -> &crate::line_reveal::Hold { <S as TimelineHost>::line_hold(self) }
        fn working_state(&self) -> &crate::working::Working { <S as TimelineHost>::working_state(self) }
        fn tail_state(
            &self, session: &str, run: SessionRunState, (raw_busy, settling): (bool, bool), anchor: &Message,
        ) -> TurnTailState {
            tail_state(self, session, run, raw_busy, settling, anchor)
        }
        fn thought_row(&self, t: &Transcript, busy: bool, activity: Option<LiveActivity>) -> bool {
            thought_row(self, t, busy, activity)
        }
        fn session_revert(&self, session: &str) -> Option<&str> { <S as TimelineHost>::session_revert(self, session) }
        fn open_retry_copy(&self, t: &Transcript, revert: Option<&str>) -> Option<(String, String)> {
            crate::run_state::open_retry(t, revert).map(|r| crate::turn_errors::retry_copy_for(self, r))
        }
        fn working_status(&self, run: SessionRunState) -> &'static str { crate::working::status(self, run) }
        fn active_session_id(&self) -> Option<&str> { <S as TimelineHost>::active_session_id(self) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn software_decorative_reduced(&self) -> bool { <S as TimelineHost>::software_decorative_reduced(self) }
        fn smooth_timeline(&self) -> bool { <S as TimelineHost>::smooth_timeline(self) }
        fn turn_tail_extra(&self, p: &Pal, session: &str, turn: &str) -> Option<El> {
            <S as TimelineHost>::turn_tail_extra(self, p, session, turn)
        }
        fn status_row(&self, p: &Pal, a: StatusRowArgs<'_>) -> El {
            status_row(self, p, a.session, a.turn_key, a.activity, a.working, a.drawn, a.delay_in, a.hint, a.landing, a.fades)
        }
        fn sources_of(&self, t: &Transcript, index: usize) -> Option<Chip> { sources_of(self, t, index) }
        fn settled_footer(&self, p: &Pal, t: &Transcript, a: FooterArgs<'_>) -> El {
            settled::footer(self, p, t, a.reply, a.sources, a.interrupted, a.shown, true, a.tracks, a.mask, a.y)
        }
        fn message_footer_version(&self) -> u64 { <S as TimelineHost>::message_footer_version(self) }
        fn message_footer(&self, p: &Pal, info: &MessageFooterInfo<'_>) -> Vec<El> {
            <S as TimelineHost>::message_footer(self, p, info)
        }
        fn render_turn_media(&self, p: &Pal, t: &Transcript, reply: usize) -> Option<El> {
            render_turn_media(self, p, t, reply)
        }
    }
}

#[inline]
pub(super) fn lane_state<S: TimelineHost>(
    s: &S, t: &Transcript, tk: &str, reply: Option<usize>, anchor: usize, detail: &super::TurnTailDetail,
) -> Lane {
    lane_state_inner(s, t, tk, reply, anchor, detail)
}

#[inline(never)]
fn lane_state_inner(
    s: &dyn ops::TailOps, t: &Transcript, tk: &str, reply: Option<usize>, anchor: usize, detail: &super::TurnTailDetail,
) -> Lane {
    let session = t.session.as_str();
    let run = s.run_state(session);
    let draining = reply.is_some_and(|i| s.line_hold().is_draining(session, t.messages[i].id()));
    let settling = s.working_state().is_settling(session, &detail.run);
    let state = s.tail_state(session, run, (detail.busy || draining, settling), &t.messages[anchor]);
    let interrupted = state == TurnTailState::Interrupted;
    let copy = reply.is_some() && state.status().is_none() && !draining && !settling
        && run != crate::run_state::SessionRunState::Stopping;
    let thought_row = s.thought_row(t, detail.busy, state.status());
    let compacting = state.status() == Some(LiveActivity::Working) && live_compaction(t, s.session_revert(session));
    let working = state.status().is_some() && !thought_row && !compacting;
    let heading = (working && state.status() == Some(LiveActivity::Thinking))
        .then(|| s.working_state().steady.borrow().heading(session, LiveActivity::Thinking).map(str::to_owned))
        .flatten();
    let retry = (state.status() == Some(LiveActivity::Retrying))
        .then(|| s.open_retry_copy(t, s.session_revert(session)))
        .flatten();
    let shell = (working && state.status() == Some(LiveActivity::WaitingShell))
        .then(|| s.working_state().shell_wait.note(session).cloned())
        .flatten();
    let words = s.working_status(run);
    let mask = (s.active_session_id() == Some(session)).then(|| {
        let w = s.working_state();
        let f = &w.fades;
        let now = w.poll_clock();
        let quiet = s.reduced_motion() || s.software_decorative_reduced();
        f.working.show_working(tk, working, now, quiet, thought_row && s.smooth_timeline());
        f.interrupted.show(tk, interrupted, now, quiet);
        f.footer.show(tk, copy, now, quiet);
        f.note_track_owner(session);
        f.visible_mask(tk)
    });
    Lane { state, working, thought_row, copy, mask, words, heading, retry, shell }
}

/// A nonblank trailing thought owns a measured Thought row, even when grouped.
pub(crate) fn grouped_live_thoughts<'a, S: TimelineHost>(
    s: &S, t: &'a Transcript, turn_running: bool, is_thinking: bool, detail: &crate::detail::Detail,
) -> Option<crate::working::LiveThoughts<'a>> {
    if !turn_running || !is_thinking
        || detail.placement(crate::detail::Category::Thinking) != crate::detail::Placement::Grouped
        || s.session_revert(&t.session).is_some()
    {
        return None;
    }
    crate::working::live_thoughts(&t.messages, detail, s.is_session_executing(&t.session))
}

/// Both the memo key and the row must agree on static opacity vs a Live binding.
pub(super) fn live_tracks<S: TimelineHost>(s: &S, session: &str, f: &Fades, on: bool, landing: bool) -> bool {
    live_tracks_ops(s, session, f, on, landing)
}

fn live_tracks_ops(s: &dyn ops::TailOps, session: &str, f: &Fades, on: bool, landing: bool) -> bool {
    !(s.reduced_motion() || s.software_decorative_reduced())
        && (on || landing || !f.resting() || s.working_state().has_session_state(session))
}

#[inline]
pub(super) fn turn_tail<S: TimelineHost>(
    s: &S, p: &Pal, t: &Transcript, row_key: &str, detail: &super::TurnTailDetail, reply: Option<usize>, anchor: usize,
) -> (El, TailFold) {
    turn_tail_inner(s, p, t, row_key, detail, (reply, anchor))
}

#[inline(never)]
fn turn_tail_inner(
    s: &dyn ops::TailOps, p: &Pal, t: &Transcript, row_key: &str, detail: &super::TurnTailDetail,
    (reply, anchor): (Option<usize>, usize),
) -> (El, TailFold) {
    let session = t.session.as_str();
    let run: &str = &detail.run;
    let state = with_stack_key_parts(&[session, "\0", run], |tk| lane_state_inner(s, t, tk, reply, anchor, detail));
    let live = state.state.status().is_some();
    let interrupted = state.state == TurnTailState::Interrupted;
    let fades = state.mask.map(|_| &s.working_state().fades);
    let landing = fades.is_some_and(|f| row_key.strip_prefix("tail-").is_some_and(|turn| f.launched(turn)));
    let tail_fold = if !state.thought_row && landing && reply.is_none()
        && (detail.prompt_lead != super::rhythm::PromptLead::None || detail.tail >= super::rhythm::L - crate::working::LANE_TEXT_TOP - 0.5)
        && s.smooth_timeline() && !s.reduced_motion()
    {
        TailFold::Landing
    } else { TailFold::Actions };
    let drawn = state.mask.map_or(state.working, |m| m[0]);
    let delay = state.mask.is_some_and(|m| m[1] || m[2]);
    let mut activity = Activity::Label { words: state.words, heading: state.heading, retry: state.retry, shell: state.shell };
    let hint = fades.and_then(|f| {
        if state.working {
            *f.activity.borrow_mut() = std::mem::take(&mut activity);
        }
        let hint = {
            let act = f.activity.borrow();
            if matches!(*act, Activity::Label { retry: Some(_), .. }) {
                None
            } else {
                row_key.strip_prefix("tail-").and_then(|turn| s.turn_tail_extra(p, session, turn))
            }
        };
        // Keep the anchor until the label and its hint have both left.
        if !state.working && !drawn && hint.is_none() {
            *f.activity.borrow_mut() = Activity::Empty;
        }
        hint
    });
    let hint_absent = hint.is_none();
    let frozen = fades.map(|f| f.activity.borrow());
    let status = s.status_row(p, StatusRowArgs {
        session, turn_key: row_key, activity: frozen.as_deref().unwrap_or(&activity),
        working: state.working, drawn, delay_in: delay, hint, landing, fades,
    });
    let status = if reply.is_some() && !live { status.ride_bottom(f32::MAX) } else { status };
    let tracks = fades.filter(|f| live_tracks_ops(s, session, f, live, landing));
    if let Some(f) = fades {
        let uses_live = landing || !f.resting() || tracks.is_some()
            || live_tracks_ops(s, session, f, state.working || drawn, landing);
        f.set_live_bound(session, uses_live);
    }
    let sources = reply.filter(|_| !interrupted).and_then(|i| s.sources_of(t, i));
    let (y, height) = geometry(t, reply, sources.is_some(), interrupted, detail.tail);
    // Collapse layout height as soon as a live thought row takes over so `TurnTail` shrinks on the
    // same frame the incoming `th-` row grows instead of holding `height` during the `Working` exit
    // fade; `drawn` still keeps `status_pair` mounted until the fade settles. The lane keeps the
    // room its words have below them beyond the thought row's, so the swap moves nothing above.
    let lane_h = if reply.is_none() && !interrupted && (!drawn || state.thought_row) && hint_absent {
        if state.thought_row { crate::working::LANE_UNDER_THOUGHT } else { 0.0 }
    } else { height };
    let copy_id = t.messages[reply.unwrap_or(anchor)].id();
    let footer = s.settled_footer(p, t, FooterArgs {
        reply, sources: sources.as_ref(), interrupted, shown: state.copy, tracks, mask: state.mask, y,
    });
    let lane = el().w_full().h(lane_h).frame_motion(INSTANT).opacity_motion(INSTANT)
        .hover_group_shared(settled_hover(copy_id)).hover_group_focus()
        .child(status).child(footer);
    let plugin_footer = if s.message_footer_version() != 0 {
        turn_footer_info(t, reply.unwrap_or(anchor), !live).map_or_else(Vec::new, |info| s.message_footer(p, &info))
    } else { Vec::new() };
    let media = reply.filter(|_| state.copy && !interrupted).and_then(|i| s.render_turn_media(p, t, i));
    (wrap_tail(lane, media, plugin_footer), tail_fold)
}

/// A wordless interruption replaces the status on its centre line, including
/// the preceding row's inset. Keep the same footprint when history takes over.
pub(super) fn geometry(t: &Transcript, reply: Option<usize>, sources: bool, interrupted: bool, extra: f32) -> (f32, f32) {
    use crate::working::{H, LANE, ROW_TOP};
    let y = if reply.is_none() {
        extra + ROW_TOP + (H - COPY) / 2.0
    } else { footer_top(t, reply, sources) };
    (y, (extra + LANE).max(lane_footer(y, reply.is_some(), interrupted)))
}

/// How tall the footer a run's lane holds stands: none with no reply or interruption, else Copy
/// under the reply's last words, or the Sources chip's row (`sources`). Changed files under the
/// lane (`span`) read the same.
pub(super) fn lane_footer(copy_y: f32, has_text: bool, interrupted: bool) -> f32 {
    if !(has_text || interrupted) { 0.0 } else { copy_y + COPY }
}

pub(super) fn extra_stamp<S: TimelineHost>(s: &S, session: &str, row_key: &str) -> u64 {
    s.turn_tail_extra_version(session)
        .filter(|(turn, _)| row_key.strip_prefix("tail-") == Some(*turn))
        .map_or(0, |(_, stamp)| stamp)
}

fn status_hint<S: TimelineHost>(s: &S, p: &Pal, session: &str, row_key: &str, activity: &Activity) -> Option<El> {
    if matches!(activity, Activity::Label { retry: Some(_), .. }) { return None; }
    s.turn_tail_extra(p, session, row_key.strip_prefix("tail-")?)
}

/// A retry's countdown beside the status line (`session-retry.tsx`): "Attempt 2 · retrying in
/// 5s · what failed", faint, cut to the lane's width, the whole message in a tooltip above it.
/// The countdown moves in place (`turn_errors::poll` wakes for each second).
fn retry_note(p: &Pal, message: &str, info: &str) -> El {
    let line = rune::text::collapse_whitespace(message);
    row().key("retry").h(crate::working::H).gap(4.0).center_y().shrink().min_w(0.0).role("status")
        .hit().cursor(rune::Cursor::Help).help(message).help_above()
        .child(text(info).key("info").font(UI.features("\"tnum\"")).color(p.faint))
        .child(text("\u{00b7}").key("sep").font(UI).color(p.faint))
        .child(text(line).key("what").font(UI).color(p.faint).shrink().min_w(0.0).truncate_fade())
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn status_row_inner(
    p: &Pal, session: &str, turn_key: &str, activity: &Activity, working: bool,
    delay_in: bool, hint: Option<El>, fades: Option<&Fades>, launch: Option<&Fades>,
    wipe: Option<&Fades>, pair: Option<(El, El)>, tracks: bool, quiet: bool,
) -> El {
    use crate::working::{H, LANE, ROW_TOP};
    let (words, heading, retry, shell) = match activity {
        Activity::Label { words, heading, retry, shell } => (*words, heading.as_deref(), retry.as_ref(), shell.as_ref()),
        Activity::Empty => ("", None, None, None),
    };
    // Sealed and live tails can share a run. Their drums must never share a reel.
    let mut status_pair = row().key("status-pair").h(H).center_y().gap(0.0);
    if let Some((word_el, heading_el)) = pair {
        if heading.is_some_and(|h| !h.is_empty()) || retry.is_some() || shell.is_some() { status_pair = status_pair.shrink().min_w(0.0); }
        if !quiet { status_pair = status_pair.animate_layout().animated_changes().motion(opencode_ui::roll::SLIDE); }
        status_pair = status_pair.child(word_el);
        let mut extra = row().key("status-extra").h(H).center_y().shrink().min_w(0.0)
            .transition(rune::Transition::none()).instant_entrances();
        // An empty heading's edge would push the background hint away from the note.
        if shell.is_none() { extra = extra.child(heading_el); }
        if let Some((message, info)) = retry {
            extra = extra.child(retry_note(p, message, info).ml(8.0));
        }
        if let Some(note) = shell {
            extra = extra.child(crate::working::shell_note(p, note).ml(8.0));
        }
        if let Some(f) = wipe { extra = extra.live_opacity(f.binding_pending()); }
        status_pair = status_pair.child(extra);
    } else {
        // Keep the zero-opacity binding mounted so Working can fade back
        // after a thought or footer. Only the hidden reels are finished.
        with_stack_key_parts(&["status/", session, "\0", turn_key], opencode_ui::drum::forget);
        with_stack_key_parts(&["heading/", session, "\0", turn_key], opencode_ui::drum::forget);
        status_pair = status_pair.instant_changes();
    }
    if !working { status_pair = status_pair.inert().a11y_hidden(); }
    // The tail is already keyed by prompt. Matching across turns would carry
    // the old status over a delivered steer while its own footer fades.
    let status_pair = match fades {
        Some(f) if tracks => status_pair.live_opacity(f.working.binding_working(delay_in)),
        _ => status_pair.opacity(if working { 1.0 } else { 0.0 }).opacity_motion(INSTANT),
    };
    let hint = hint.map(|hint| {
        let slot = row().key("hint-gate").center_y().transition(rune::Transition::none()).child(hint);
        if let Some(f) = wipe { slot.live_opacity(f.binding_pending()) } else { slot }
    });
    let gap = if !words.is_empty() && hint.is_some() { 8.0 } else { 0.0 };
    let status = row().key("status").w_full().h(H).center_y().gap(gap);
    let mut status = if quiet {
        status.transition(rune::Transition::none())
    } else {
        status
            .animate_layout()
            .animated_changes()
            .motion(opencode_ui::roll::SLIDE)
            .transition(
                rune::Transition::asymmetric(rune::Transition::identity(), rune::Transition::opacity())
                    .springs(rune::SpringPair::new(rune::Spring::NONE, rune::Spring::new(0.09, 0.0))),
            )
            .transition_opacity_motion(INSTANT, rune::Curve::tween(crate::working::STATUS_EXIT, rune::Easing::EXIT))
    }
    .child(status_pair)
    .children(hint)
    .pin(Some(0.0), None, Some(0.0), Some(LANE - ROW_TOP - H));
    status = status.ride_bottom(ROW_TOP);
    // The turn a launched prompt opens shows its lane once that prompt's bubble lands.
    if let Some(f) = launch.filter(|_| wipe.is_none()) {
        status = status.live_opacity(f.binding_pending());
    }
    status
}

/// The lane's row, as official's `StatusLane` lays it out (`timeline-status-lane`: flex, centred,
/// 8 apart): Working's `words`, then what the host puts beside them (the background hint),
/// centred on the 16 pt line at `LANE_TEXT_TOP`. A fading hint keeps the words' width on
/// its own turn. A retry's countdown stands where the hint would. The lane of
/// the turn a launched prompt opens (`landing`) waits, unseen, until that prompt's bubble lands.
#[allow(clippy::too_many_arguments)]
fn status_row<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, turn_key: &str, activity: &Activity, working: bool, drawn: bool,
    delay_in: bool, hint: Option<El>, landing: bool, fades: Option<&Fades>,
) -> El {
    let quiet = s.reduced_motion() || s.software_decorative_reduced();
    let launch = fades.filter(|_| landing && !quiet);
    let wipe = launch.filter(|_| s.smooth_timeline() && opencode_i18n::direction() != opencode_i18n::Direction::Rtl);
    let pair = (working || drawn || hint.is_some()).then(|| {
        let (words, heading_text) = match activity {
            Activity::Label { words, heading, .. } => (*words, heading.as_deref().unwrap_or_default()),
            Activity::Empty => ("", ""),
        };
        with_stack_key_parts(&[session, "\0", turn_key], |drum| {
            let word = crate::working::row(s, p, session, working, words, fades.map(|_| drum)).key("working");
            // The pair owns the fade, including when its contents return.
            let word_el = crate::working::reveal(s, wipe, words, word)
                .transition(rune::Transition::none()).instant_entrances();
            let heading_el = crate::working::heading_row_edge(
                s, p, drum, heading_text, 8.0, crate::working::HEADING_STAGGER, opencode_ui::roll::EDGE_X,
            ).key("thought-heading");
            (word_el, heading_el)
        })
    });
    let tracks = fades.is_some_and(|f| live_tracks(s, session, f, working || drawn, landing));
    status_row_inner(p, session, turn_key, activity, working, delay_in, hint, fades, launch, wipe, pair, tracks, quiet)
}
