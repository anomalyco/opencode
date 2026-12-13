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
use settled::{copy_button, interrupted_tail, meta_row};

use opencode_kit::model::{CompactionStatus, Message, Retry, Transcript};
use rune::{El, col, el, row, text};

use super::parts::{footer_top, last_reply_text, reply_meta, settled_hover, sources_of};
use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::palette::Pal;
use crate::run_state::{LiveActivity, TurnTailState};
use crate::style::{INSTANT, UI};
use crate::working::{COPY, COPY_AT};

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

/// How `RowContent::TurnTail` wraps its row spring: the actions tail spring for normal
/// status/footer transitions, `Landing` (`SLIDE` + `0.0` feather) while mounting directly below a
/// freshly launched prompt so `[gap, u-msg, tail]` link into one sequential growth run, or the
/// disclosure fold spring while its live thinking body is open or shutting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TailFold {
    Actions,
    Landing,
    Open,
    Closing,
}

/// Interactive disclosure target for the live `Thinking <heading>` status lane when
/// `Category::Thinking` is `Placement::Grouped`, matching `ThoughtRow`
/// (`packages/session-ui/src/timeline-next/tools/thought.tsx`).
struct ThoughtToggle {
    key: String,
    default_open: bool,
    open: bool,
    row: String,
    hold: String,
    hint: f32,
    label: String,
}

fn wrap_tail(lane_anchor: Option<El>, lane: El, thought_body: Option<El>, turn_media: Option<El>, extra: Vec<El>) -> El {
    // Keep `lane` under a stable `col` parent and key so opening or closing the live thinking
    // body never remounts `Drum` or resets the status shimmer phase. The `-3.0` overlap lives
    // inside `reasoning_body`'s `body_slot` so a closing `h(0.0)` slot takes exact `0.0` height
    // rather than shortening `TurnTail` by 3 pt until `shut_secs` unmounts it.
    col()
        .w_full()
        .children(turn_media)
        .children(lane_anchor)
        .child(lane.key("lane"))
        .children(thought_body.map(|body| col().key("thought-body").w_full().child(body)))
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
    let last_text = last_reply_text(&t.messages[reply]).filter(|p| p.may_have_tick()).map_or(std::borrow::Cow::Borrowed(""), opencode_kit::model::ProseText::as_cow);
    let tid = crate::media::turn::turn_id(t, reply);
    let media = crate::media::turn::turn_gallery_media(tid, &t.messages[range], &last_text, &cfg, s.timeline_detail())?;
    crate::media::gallery::turn_gallery(s, p, &t.session, &media, &cfg, crate::style::content_w().max(0.0))
}

/// Advances the active session's `Fades` state machine for `(tk, tail_state, shown, interrupted)`
/// and returns its post-transition `[working, interrupted, footer]` visibility mask.
///
/// Running this before `RowContent::TurnTail`'s `rune::memo` lookup guarantees `Fade::show` is
/// never skipped on a memo hit and `fades_mask` / `meta` always reflect the current frame's phase.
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

/// Whether the tail status line (`Working`, `Thinking`, `Waiting...`) should show: steps aside
/// when a separate live `Thought` row stands in for `Thinking`, or when a running compaction
/// shows its own Compacting indicator during `Working` (`opencode#68921`).
fn working_shown(tail_state: TurnTailState, detail: &crate::detail::Detail, compacting: bool) -> bool {
    let separate_thinking = matches!(tail_state, TurnTailState::Live(LiveActivity::Thinking))
        && detail.placement(crate::detail::Category::Thinking) == crate::detail::Placement::Separate;
    let hidden_by_compaction = matches!(tail_state, TurnTailState::Live(LiveActivity::Working)) && compacting;
    tail_state.status().is_some() && !separate_thinking && !hidden_by_compaction
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sync_fades<S: TimelineHost>(
    s: &S,
    session: &str,
    tk: &str,
    tail_state: TurnTailState,
    detail: &crate::detail::Detail,
    compacting: bool,
    shown: bool,
    interrupted: bool,
    has_text: bool,
) -> Option<[bool; 3]> {
    if s.active_session_id() != Some(session) {
        return None;
    }
    let f = &s.working_state().fades;
    let poll_clock = s.working_state().poll_clock();
    let quiet = s.reduced_motion() || s.software_decorative_reduced();
    let working = working_shown(tail_state, detail, compacting);
    f.working.show_fresh_in(tk, working, poll_clock, quiet);
    f.interrupted.show(tk, interrupted, poll_clock, quiet);
    if !interrupted || has_text {
        f.footer.show(tk, shown, poll_clock, quiet);
    }
    Some(f.visible_mask(tk))
}

/// Trailing live thoughts owned by `TurnTail` when `Category::Thinking` is `Placement::Grouped`:
/// strictly gated on the exact turn-liveness conditions under which `span::project` and
/// `turns::fold_with_flags` withhold those thoughts (`inp.turn_busy`), so a reasoning part is
/// never rendered by both a timeline row and `TurnTail`.
pub(crate) fn grouped_live_thoughts<'a, S: TimelineHost>(
    s: &S,
    t: &'a Transcript,
    turn_running: bool,
    is_thinking: bool,
    detail: &crate::detail::Detail,
) -> Option<crate::working::LiveThoughts<'a>> {
    grouped_live_thoughts_indexed(s, t, turn_running, is_thinking, detail).map(|it| it.thoughts)
}

pub(super) fn grouped_live_thoughts_indexed<'a, S: TimelineHost>(
    s: &S,
    t: &'a Transcript,
    turn_running: bool,
    is_thinking: bool,
    detail: &crate::detail::Detail,
) -> Option<crate::working::IndexedLiveThoughts<'a>> {
    let session = t.session.as_str();
    if !turn_running
        || !is_thinking
        || detail.placement(crate::detail::Category::Thinking) != crate::detail::Placement::Grouped
        || s.session_revert(session).is_some()
        || s.subagents_awaited(session) > 0
    {
        return None;
    }
    crate::working::live_thoughts_indexed(&t.messages, detail, s.is_session_executing(session))
}

/// Inline heading for a grouped `Thinking` status line when collapsed (`!thought_open`): the live
/// trailing thought's heading if present, else the heading `working::Steady` holds across its dwell
/// after the thought folded into an activity group.
pub(super) fn thought_heading<S: TimelineHost>(
    s: &S,
    session: &str,
    live_thought: Option<&crate::working::LiveThoughts<'_>>,
    thought_open: bool,
) -> Option<String> {
    if thought_open {
        return None;
    }
    if let Some(h) = live_thought.and_then(|lt| lt.heading.as_deref()) {
        return Some(h.to_owned());
    }
    s.working_state().steady.borrow().heading(session).map(str::to_owned)
}

/// The run's turn's tail (`StatusLane`): the status line while it runs (`busy`; Working, or what
/// it waits on, `working::status`), then reply `reply`'s Copy footer in the same lane. `run_key`:
/// the run's first prompt, which keys its fades, so a new run's lane lands at once and a steer
/// delivered mid-run leaves them be.
#[allow(clippy::too_many_arguments)]
pub(super) fn turn_tail<S: TimelineHost>(s: &S, p: &Pal, t: &Transcript, row_key: &str, run_key: &str, reply: Option<usize>, anchor: usize, busy: bool, tail_extra: f32, fade: f32) -> (El, TailFold) {
    let session = t.session.as_str();
    let anchor_msg = &t.messages[anchor];
    let turn_running = busy;
    // Copy and Working share a footprint: Copy waits for Working to fade out, since a crossfade
    // would lay the copy icon's outline over the W in Working.
    let has_text = reply.is_some();
    let copy_id = t.messages[reply.unwrap_or(anchor)].id();
    // The active session's lane fades Working, Interrupted and Copy on their own tracks
    // (`working::Fades`), keyed per run so a new run's lane lands at once with no ghost Copy
    // from the last, and a steer delivered mid-run doesn't snap Working.
    let fades = (s.active_session_id() == Some(session)).then(|| &s.working_state().fades);
    let tk = format!("{session}\u{0}{run_key}");
    // What the tail shows, synchronized across server state, Adaptive Drip drain, and GrowTrack
    // visual landing (`Handoff::Settling`).
    let draining = reply.is_some_and(|i| s.line_hold().is_draining(session, t.messages[i].id()));
    let settling = s.working_state().is_settling(session, run_key);
    let raw_busy = busy || draining;
    let run = s.run_state(session);
    let tail_state = tail_state(s, session, run, raw_busy, settling, anchor_msg);
    // Copy shows once the tail stops being live: a stopped turn's while a steer waits too.
    let live = tail_state.status().is_some();
    let shown = !live && has_text;
    let interrupted = matches!(tail_state, TurnTailState::Interrupted);
    let detail = s.timeline_detail();
    let revert = s.session_revert(session);
    let is_thinking = matches!(tail_state, TurnTailState::Live(LiveActivity::Thinking));
    let compacting = live_compaction(t, revert);
    let working = working_shown(tail_state, &detail, compacting);
    let words = crate::working::status(s, run);
    let retry = match tail_state {
        TurnTailState::Live(LiveActivity::Retrying) => crate::run_state::open_retry(t, revert).map(|r| retry_note(s, p, r)),
        _ => None,
    };
    let fades_mask = sync_fades(s, session, &tk, tail_state, &detail, compacting, shown, interrupted, has_text);
    let footer_vis = fades_mask.is_some_and(|m| m[2]);
    let hint_lane = match tail_state {
        TurnTailState::Live(_) => true,
        TurnTailState::Completed | TurnTailState::Interrupted => fades.is_some(),
    };
    let items = reply
        .filter(|_| shown || interrupted || footer_vis)
        .map_or_else(Vec::new, |i| reply_meta(s, t, i));
    let sources = reply.filter(|_| !interrupted).and_then(|i| sources_of(s, t, i));
    let copy_y = footer_top(t, reply, sources.is_some());
    // The extra margin only applies on CLOSED trailing fences, so closed-code (44 pt) and Sources
    // (39.4 pt) lane heights settle while the reply is still climbing -> 0.0 pt shift at turn end!
    let footer = lane_footer(copy_y, has_text, interrupted);
    let delay_working_in = fades.is_some_and(|f| f.footer.is_visible_for(&tk) || f.interrupted.is_visible_for(&tk));
    let grouped_thinking = is_thinking && detail.placement(crate::detail::Category::Thinking) == crate::detail::Placement::Grouped;
    let live_thought = grouped_live_thoughts_indexed(s, t, turn_running, is_thinking, &detail);
    let lt_ref = live_thought.as_ref().map(|it| &it.thoughts);
    let default_open = detail.expanded(crate::detail::Category::Thinking);
    let thought_open = lt_ref.is_some_and(|lt| lt.has_details && crate::disclosure::is_open(s, &lt.key, default_open));
    let thought_closing = lt_ref.is_some_and(|lt| lt.has_details && !thought_open && crate::disclosure::is_shutting(s, &lt.key));
    let heading = grouped_thinking.then(|| thought_heading(s, session, lt_ref, thought_open)).flatten();
    let thought_heading = heading.as_ref().map(|h| (format!("status-thought-{session}"), h.clone()));
    let thought_hold = format!("{row_key}/lane");
    // Collapse-only fallback for `sweeps_end`: skip walking reasoning text while shut or closing.
    let thought_hint = lt_ref.filter(|_| thought_open).map_or(0.0, |lt| crate::style::thought_height_hint(&lt.parts));
    let thought_toggle = lt_ref.filter(|lt| lt.has_details).map(|lt| ThoughtToggle {
        key: lt.key.clone(),
        default_open,
        open: thought_open,
        row: row_key.to_owned(),
        hold: thought_hold.clone(),
        hint: thought_hint,
        label: match heading.as_deref() {
            Some(head) => format!("{} {head}", opencode_i18n::t!("ui.sessionTurn.status.thinking")),
            None => opencode_i18n::t!("ui.sessionTurn.status.thinking").to_string(),
        },
    });
    // The turn the prompt in flight opens (`tail-{turn}` names its prompt): its lane waits for
    // the bubble to land. A steer flying to `Pending` under a running turn leaves that turn be.
    let landing = fades.is_some_and(|f| row_key.strip_prefix("tail-").is_some_and(|turn| f.launched(turn)));
    // Directly below a user prompt (`L - LANE_TEXT_TOP = 21 pt`) with no assistant row yet, a
    // freshly launched turn's tail shares `(SLIDE, 0.0)` with `[gap, u-msg]` so Rune links all
    // three into one sequential growth run instead of opening `tail` in parallel on frame 1.
    let tail_fold = if thought_open {
        TailFold::Open
    } else if thought_closing {
        TailFold::Closing
    } else if landing
        && !has_text
        && tail_extra >= super::rhythm::L - crate::working::LANE_TEXT_TOP - 0.5
        && s.smooth_timeline()
        && !s.reduced_motion()
    {
        TailFold::Landing
    } else {
        TailFold::Actions
    };
    let has_retry = retry.is_some();
    let (status_el, working_drawn) = status_row(s, p, session, &tk, words, thought_heading, thought_toggle, tail_fold, working, delay_working_in, hint_lane, landing, fades, retry);
    // Once the reply has words and the turn is sealing (`!live`), its settled lane lays out taller
    // (the gap under Copy) than this one; riding that row's growing bottom would lift the retiring
    // line 9 pt onto Copy's slot. Keep it gated on `!live` so a live turn whose `tail_extra` grows
    // (`3 -> 9 pt` when streaming prose mounts) still rides `TurnTail`'s growing bottom instead of
    // teleporting down on frame 1. (Rune follow-up: leaving nodes shouldn't ride_bottom.)
    // When a live thinking body is open or closing, `status` is the top header above `thought-body`
    // and must never ride `TurnTail`'s bottom edge.
    let status_el = if has_text && !live && matches!(tail_fold, TailFold::Actions | TailFold::Landing) { status_el.ride_bottom(f32::MAX) } else { status_el };
    // Collapse empty tool-only lanes once Working finishes its 90 ms exit.
    let lane_h = if !has_text && !interrupted && !working && !working_drawn && !has_retry {
        0.0
    } else {
        (tail_extra + crate::working::LANE).max(footer)
    };
    let thought_body = live_thought.as_ref().filter(|it| it.thoughts.has_details && (thought_open || thought_closing)).map(|it| {
        let lt = &it.thoughts;
        let stream_meta: Vec<_> = lt
            .parts
            .iter()
            .zip(&it.locs)
            .map(|(part, &(mi, pi, msg_id))| {
                if !part.streaming && part.body.is_settled() {
                    return crate::style::ThoughtStreamMeta::default();
                }
                let cow = part.body.as_cow();
                super::row_build::reasoning_scan_and_meta(s, t, mi, pi, msg_id, row_key, cow.as_ref(), part.streaming).1
            })
            .collect();
        crate::style::reasoning_body(s, p, &lt.key, default_open, row_key.to_owned(), thought_hold, thought_hint, &lt.parts, &stream_meta, thought_closing, fade, -3.0)
    });
    let mut lane = el().w_full().h(lane_h)
        .frame_motion(INSTANT)
        .opacity_motion(INSTANT)
        .hover_group_shared(settled_hover(copy_id))
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .child(status_el);
    let mut lane_anchor = None;
    if thought_body.is_some() {
        let sticky = crate::style::sticky_top();
        let soft = rune::Shadow { y: 10.0, blur: 20.0, color: p.bg_base, ..Default::default() };
        lane = lane.fill(p.bg_base).sticky_top(sticky).stuck_shadow(soft);
        let (anc, tracked) = s.ends().recall.marks(session).sticky_header(&format!("{row_key}/lane"), sticky, lane);
        lane_anchor = Some(anc);
        lane = tracked;
    }
    let poll_clock = s.working_state().poll_clock();
    let quiet = s.reduced_motion() || s.software_decorative_reduced();
    // Keep `.live_opacity(...)` continuously bound on any live, landing, fading, or active-session
    // turn so enter and exit handoffs never hit `LatchOp::Snap`; emit static `.opacity(...)` only
    // when the turn is opened already settled (no live-session fade state) or under `quiet`, so
    // settled `TurnTail` rows stay `PaintKeep`-keepable (`static_ok == true`).
    let use_live_fades = !quiet
        && fades.is_some_and(|f| live || landing || !f.resting() || s.working_state().has_session_state(session));
    let faded_interrupted = |tail: El, on: bool| match fades {
        Some(f) if use_live_fades => {
            f.interrupted.show(&tk, on, poll_clock, quiet);
            tail.live_opacity(f.interrupted.binding_after_fade())
        }
        Some(f) => {
            f.interrupted.show(&tk, on, poll_clock, quiet);
            tail.opacity(if on { 1.0 } else { 0.0 }).opacity_motion(INSTANT)
        }
        None => tail.opacity(if on { 1.0 } else { 0.0 }).opacity_motion(INSTANT),
    };
    let plugin_footer = if s.message_footer_version() != 0 {
        turn_footer_info(t, reply.unwrap_or(anchor), !live).map_or_else(Vec::new, |info| s.message_footer(p, &info))
    } else {
        Vec::new()
    };
    let button = copy_button(s, p, session, copy_id, shown);
    let footer_row = |content: El| match fades {
        Some(f) if use_live_fades => {
            f.footer.show(&tk, shown, poll_clock, quiet);
            content.live_opacity(f.footer.binding_after_fade())
        }
        Some(f) => {
            f.footer.show(&tk, shown, poll_clock, quiet);
            content.opacity(if shown { 1.0 } else { 0.0 }).opacity_motion(INSTANT)
        }
        None => content.opacity(if shown { 1.0 } else { 0.0 }).opacity_motion(INSTANT),
    };
    if interrupted {
        // Left-aligned copy footer: Interrupted sits beside Copy, its meta after it on hover
        // (`message-part.css:645`, `opencode#68044`).
        let copy_el = has_text.then(|| footer_row(row().key("reply-footer-items").h(COPY).gap(4.0).center_y().child(button.ml(COPY_AT.0))));
        let tail = faded_interrupted(interrupted_tail(p, items), true);
        let combined = row()
            .key("reply-footer")
            .h(COPY)
            .gap(4.0)
            .center_y()
            .children(copy_el)
            .child(tail)
            .pin(Some(0.0), Some(copy_y), Some(0.0), None);
        let lane = lane.child(combined);
        return (wrap_tail(lane_anchor, lane, None, None, plugin_footer), TailFold::Actions);
    }
    let lane = if use_live_fades {
        lane.child(faded_interrupted(interrupted_tail(p, Vec::new()).pin(Some(0.0), Some(copy_y), Some(0.0), None), false).inert().a11y_hidden())
    } else {
        if let Some(f) = fades {
            f.interrupted.show(&tk, false, poll_clock, quiet);
        }
        lane
    };
    // Unified `reply-footer / reply-footer-items / copy` structure matching `settled_tail`, so
    // `seal()` keeps hover and identity seamless with zero flicker.
    let copy = button.ml(if sources.is_some() { 4.0 } else { COPY_AT.0 });
    let items_row = row().key("reply-footer-items").h(COPY).gap(4.0).center_y()
        .frame_motion(INSTANT)
        .child(copy)
        .children((!items.is_empty()).then(|| meta_row(p, items)));
    let wrapper = row().key("reply-footer").h(COPY).gap(4.0).center_y()
        .children(sources.as_ref().filter(|_| shown || footer_vis).map(|c| crate::sources_chip::chip(s, p, c)))
        .child(items_row)
        .pin(Some(0.0), Some(copy_y), Some(0.0), None);
    let wrapper = if shown { wrapper } else { wrapper.inert().a11y_hidden() };
    let turn_media = if shown { reply.and_then(|i| render_turn_media(s, p, t, i)) } else { None };
    let lane = lane.child(footer_row(wrapper));
    (wrap_tail(lane_anchor, lane, thought_body, turn_media, plugin_footer), tail_fold)
}

/// How tall the footer a run's lane holds stands: none with no reply or interruption, else Copy
/// under the reply's last words, or the Sources chip's row (`sources`). Changed files under the
/// lane (`span`) read the same.
pub(super) fn lane_footer(copy_y: f32, has_text: bool, interrupted: bool) -> f32 {
    if !(has_text || interrupted) { 0.0 } else { copy_y + COPY }
}

/// A retry's countdown beside the status line (`session-retry.tsx`): "Attempt 2 · retrying in
/// 5s · what failed", faint, cut to the lane's width, the whole message in a tooltip above it.
/// The countdown moves in place (`turn_errors::poll` wakes for each second).
fn retry_note<S: TimelineHost>(s: &S, p: &Pal, r: &Retry) -> El {
    let (message, info) = crate::turn_errors::retry_copy_for(s, r);
    let message = crate::tools::plain::one_line_owned(message);
    row().key("retry").h(crate::working::H).gap(4.0).center_y().shrink().min_w(0.0).role("status")
        .hit().cursor(rune::Cursor::Help).help(r.message.clone()).help_above()
        .child(text(info).key("info").font(UI.features("\"tnum\"")).color(p.faint))
        .child(text("\u{00b7}").key("sep").font(UI).color(p.faint))
        .child(text(message).key("what").font(UI).color(p.faint).shrink().min_w(0.0).truncate_fade())
}

/// The lane's row, as official's `StatusLane` lays it out (`timeline-status-lane`: flex, centred,
/// 8 apart): Working's `words`, then what the host puts beside them (the background hint),
/// centred on the 16 pt line, which sits at `LANE_TEXT_TOP` either way. Hidden, Working takes no
/// room, so the hint starts the lane while a thought stands in for the words. On the active
/// session's last lane (`fades`) Working fades on its track, its sweep running until it is out,
/// its words changing in one slot; what sits beside it shows there too, the hint fading out
/// once the run ends. A retry's countdown (`retry`) stands where the hint would. The lane of
/// the turn a launched prompt opens (`landing`) waits, unseen, until that prompt's bubble lands.
#[allow(clippy::too_many_arguments)]
fn status_row<S: TimelineHost>(s: &S, p: &Pal, session: &str, turn_key: &str, words: &'static str, thought_heading: Option<(String, String)>, thought_toggle: Option<ThoughtToggle>, tail_fold: TailFold, working: bool, delay_in: bool, hint_lane: bool, landing: bool, fades: Option<&crate::working::Fades>, retry: Option<El>) -> (El, bool) {
    use crate::working::{H, LANE, ROW_TOP};
    let quiet = s.reduced_motion() || s.software_decorative_reduced();
    let drawn = match fades {
        Some(f) => f.working.show_fresh_in(turn_key, working, s.working_state().poll_clock(), quiet),
        None => working,
    };
    let word_el = crate::working::row(s, p, session, drawn, words, fades.map(|_| turn_key)).key("working");
    let (heading_key, heading_text) = match thought_heading {
        Some((k, h)) if drawn => (k, h),
        _ => (format!("status-thought-{session}"), String::new()),
    };
    let interactive_toggle = if drawn { thought_toggle } else { None };
    let edge_x = if interactive_toggle.is_some() { 6.0 } else { opencode_ui::roll::EDGE_X };
    // Always keep the heading drum mounted while the lane draws so opening/closing glides
    // smoothly with its own 8 pt leading pad instead of popping or leaving a dangling gap.
    let heading_el = crate::working::heading_row_edge(
        s,
        p,
        &heading_key,
        &heading_text,
        8.0,
        crate::working::HEADING_STAGGER,
        edge_x,
    )
    .key("thought-heading");
    // Only a thought heading shrinks: with a retry note or "Move to background ⌃B" beside the
    // status words, shrinking the pair would squeeze the words under what sits after them.
    let status_pair = row().key("status-pair").h(H).center_y().gap(0.0);
    let status_pair = if !heading_text.is_empty() { status_pair.shrink().min_w(0.0) } else { status_pair };
    let mut status_pair = if quiet {
        status_pair
    } else {
        status_pair.animate_layout().animated_changes().motion(opencode_ui::roll::SLIDE)
    }
    .child(word_el)
    .child(heading_el);
    if let Some(toggle) = &interactive_toggle {
        // Disclosure triangle 6 pt after the heading/label, shown on hover/focus and while open
        // (`packages/ui/src/components/collapsible.css:26-45`, matching `style::reasoning_at`).
        let a = el().key("arrow").w(16.0).h(24.0).ml(6.0).width_leads().center().child(crate::style::arrow(p, toggle.open));
        status_pair = status_pair.child(if toggle.open || crate::style::hover_none() { a } else { a.group_opacity(0.0, 1.0) });
    }
    // Only a line still on flies: one leaving (a stopped run's, fading for 90 ms) when the steer
    // the stop resumed opens its turn would otherwise fly down across that steer's bubble.
    if working && drawn && !quiet {
        // Floating matched Working status: when a steer delivers and opens a new turn below,
        // the exact same Working label glides smoothly downward into its new space while Copy
        // fades cleanly into the vacated spot above. The line keeps its own size as it flies
        // (`matched_crop`): a plain flight scales its contents to cover the moving frame, so
        // "Thinking" with a heading flying to a narrower "Working" drew the words twice as big.
        status_pair = status_pair
            // Keyed by launch (`Fades::launches`): a prompt launched into the timeline opens its
            // turn under a new key, so the line doesn't fly from the last turn across the rising
            // bubble; it waits there for the bubble instead (`landing`, below).
            .matched(format!("working-status/{session}/{}", fades.map_or(0, |f| f.launches())))
            // Activity stays in the scroll mask (packages/app/src/session/timeline/message-timeline.tsx).
            // An inbox handoff can put the destination below the viewport: never lift
            // Working above the stationary fade, pills or composer on its way there.
            .matched_in_place()
            .matched_crop()
            .matched_motion(opencode_ui::roll::SLIDE);
    }
    let status_pair = match fades {
        Some(f) if !quiet && (working || drawn || landing || !f.resting() || s.working_state().has_session_state(session)) => {
            status_pair.live_opacity(f.working.binding_working(delay_in))
        }
        _ => status_pair.opacity(if working { 1.0 } else { 0.0 }).opacity_motion(INSTANT),
    };
    let hint = retry.or_else(|| s.turn_tail_extra(p, session, hint_lane));
    let gap = if drawn && hint.is_some() { 8.0 } else { 0.0 };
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
    // While `thought-body` is open or closing, `status` is the top header of a folding disclosure:
    // riding `TurnTail`'s bottom edge would snap it up by `tail_extra` on open and drag it down
    // across the collapsing body on close. Keep `frame_motion(INSTANT)` so it stays locked to `lane`.
    status = match tail_fold {
        TailFold::Open | TailFold::Closing => status.frame_motion(INSTANT),
        TailFold::Actions | TailFold::Landing => status.ride_bottom(ROW_TOP),
    };
    if let Some(toggle) = interactive_toggle {
        status = status
            .role("button")
            .label(toggle.label)
            .expanded(toggle.open)
            .busy(true)
            .radius(4.0)
            .focus_default(p)
            .hover_group_focus()
            .hover_motion(crate::style::HOVER_FADE, crate::style::HOVER_FADE)
            .on_press(crate::disclosure::set_in_row::<S>(toggle.key, toggle.default_open, toggle.row, toggle.hold, toggle.hint));
    }
    // The turn a launched prompt opens shows its lane once that prompt's bubble lands.
    if let Some(f) = fades.filter(|_| landing && !quiet) {
        status = status.live_opacity(f.binding_pending());
    }
    (status, drawn)
}
