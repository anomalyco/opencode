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
    let last_text = last_reply_text(&t.messages[reply]).filter(|p| p.may_have_tick()).map_or(std::borrow::Cow::Borrowed(""), opencode_kit::model::ProseText::as_cow);
    let tid = crate::media::turn::turn_id(t, reply);
    let media = crate::media::turn::turn_gallery_media(tid, &t.messages[range], &last_text, &cfg, s.timeline_detail())?;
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
    pub copy: bool,
    pub mask: Option<[bool; 3]>,
    pub words: &'static str,
    pub heading: Option<String>,
    pub retry: Option<(String, String)>,
}

pub(super) fn lane_state<S: TimelineHost>(
    s: &S, t: &Transcript, tk: &str, reply: Option<usize>, anchor: usize, detail: &super::TurnTailDetail,
) -> Lane {
    let session = t.session.as_str();
    let run = s.run_state(session);
    let draining = reply.is_some_and(|i| s.line_hold().is_draining(session, t.messages[i].id()));
    let settling = s.working_state().is_settling(session, &detail.run);
    let state = tail_state(s, session, run, detail.busy || draining, settling, &t.messages[anchor]);
    let interrupted = state == TurnTailState::Interrupted;
    let copy = reply.is_some() && state.status().is_none() && !draining && !settling
        && run != crate::run_state::SessionRunState::Stopping;
    let thinking = state.status() == Some(LiveActivity::Thinking);
    let settings = s.timeline_detail();
    // A grouped thought can acquire ink before Steady's label dwell expires.
    // Suppress the status as soon as the measured row owns that ink.
    let thought_row = match settings.placement(crate::detail::Category::Thinking) {
        crate::detail::Placement::Separate => thinking,
        crate::detail::Placement::Grouped if detail.busy && s.working_label_for(session).is_none()
            && s.subagents_awaited(session) == 0 && s.session_revert(session).is_none()
            && !matches!(state.status(), Some(LiveActivity::Retrying | LiveActivity::WaitingUser(_))) =>
        {
            crate::working::walk_trailing_thoughts(&t.messages, &settings, s.is_session_executing(session), |_, _, body, _| body.is_blank())
        }
        _ => false,
    };
    let compacting = state.status() == Some(LiveActivity::Working) && live_compaction(t, s.session_revert(session));
    let working = state.status().is_some() && !thought_row && !compacting;
    let heading = match state.status() {
        Some(activity @ (LiveActivity::Thinking | LiveActivity::WaitingBackground)) if working => {
            s.working_state().steady.borrow().heading(session, activity).map(str::to_owned)
        }
        _ => None,
    };
    let retry = (state.status() == Some(LiveActivity::Retrying))
        .then(|| crate::run_state::open_retry(t, s.session_revert(session)).map(|r| crate::turn_errors::retry_copy_for(s, r)))
        .flatten();
    let words = crate::working::status(s, run);
    let mask = (s.active_session_id() == Some(session)).then(|| {
        let w = s.working_state();
        let f = &w.fades;
        let now = w.poll_clock();
        let quiet = s.reduced_motion() || s.software_decorative_reduced();
        f.working.show_fresh_in(tk, working, now, quiet);
        f.interrupted.show(tk, interrupted, now, quiet);
        f.footer.show(tk, copy, now, quiet);
        f.visible_mask(tk)
    });
    Lane { state, working, copy, mask, words, heading, retry }
}

/// A nonblank trailing thought owns a measured Thought row, even when grouped.
pub(crate) fn grouped_live_thoughts<'a, S: TimelineHost>(
    s: &S, t: &'a Transcript, turn_running: bool, is_thinking: bool, detail: &crate::detail::Detail,
) -> Option<crate::working::LiveThoughts<'a>> {
    if !turn_running || !is_thinking
        || detail.placement(crate::detail::Category::Thinking) != crate::detail::Placement::Grouped
        || s.session_revert(&t.session).is_some() || s.subagents_awaited(&t.session) > 0
    {
        return None;
    }
    crate::working::live_thoughts(&t.messages, detail, s.is_session_executing(&t.session))
}

/// Both the memo key and the row must agree on static opacity vs a Live binding.
pub(super) fn live_tracks<S: TimelineHost>(s: &S, session: &str, f: &Fades, on: bool, landing: bool) -> bool {
    !(s.reduced_motion() || s.software_decorative_reduced())
        && (on || landing || !f.resting() || s.working_state().has_session_state(session))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn turn_tail<S: TimelineHost>(
    s: &S, p: &Pal, t: &Transcript, row_key: &str, detail: &super::TurnTailDetail, reply: Option<usize>, anchor: usize,
) -> (El, TailFold) {
    let session = t.session.as_str();
    let tk = format!("{session}\0{}", detail.run);
    let state = lane_state(s, t, &tk, reply, anchor, detail);
    let live = state.state.status().is_some();
    let interrupted = state.state == TurnTailState::Interrupted;
    let fades = state.mask.map(|_| &s.working_state().fades);
    let landing = fades.is_some_and(|f| row_key.strip_prefix("tail-").is_some_and(|turn| f.launched(turn)));
    let tail_fold = if landing && reply.is_none()
        && (detail.prompt_lead != super::rhythm::PromptLead::None || detail.tail >= super::rhythm::L - crate::working::LANE_TEXT_TOP - 0.5)
        && s.smooth_timeline() && !s.reduced_motion()
    {
        TailFold::Landing
    } else { TailFold::Actions };
    let drawn = state.mask.map_or(state.working, |m| m[0]);
    let delay = state.mask.is_some_and(|m| m[1] || m[2]);
    let mut activity = Activity::Label { words: state.words, heading: state.heading, retry: state.retry };
    if let Some(f) = fades {
        if state.working {
            *f.activity.borrow_mut() = std::mem::take(&mut activity);
        } else if !drawn {
            *f.activity.borrow_mut() = Activity::Empty;
        }
    }
    let frozen = fades.map(|f| f.activity.borrow());
    let status = status_row(s, p, session, &tk, frozen.as_deref().unwrap_or(&activity), state.working, drawn, delay, live || fades.is_some(), landing, fades);
    let status = if reply.is_some() && !live { status.ride_bottom(f32::MAX) } else { status };
    let tracks = fades.filter(|f| live_tracks(s, session, f, live, landing));
    let sources = reply.filter(|_| !interrupted).and_then(|i| sources_of(s, t, i));
    let (y, height) = geometry(t, reply, sources.is_some(), interrupted, detail.tail);
    let lane_h = if reply.is_none() && !interrupted && !drawn { 0.0 } else { height };
    let copy_id = t.messages[reply.unwrap_or(anchor)].id();
    let footer = settled::footer(s, p, t, reply, sources.as_ref(), interrupted, state.copy, true, tracks, state.mask, y);
    let lane = el().w_full().h(lane_h).frame_motion(INSTANT).opacity_motion(INSTANT)
        .hover_group_shared(settled_hover(copy_id)).hover_group_focus().hover_motion(INSTANT, INSTANT)
        .child(status).child(footer);
    let plugin_footer = if s.message_footer_version() != 0 {
        turn_footer_info(t, reply.unwrap_or(anchor), !live).map_or_else(Vec::new, |info| s.message_footer(p, &info))
    } else { Vec::new() };
    let media = reply.filter(|_| state.copy && !interrupted).and_then(|i| render_turn_media(s, p, t, i));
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

/// A retry's countdown beside the status line (`session-retry.tsx`): "Attempt 2 · retrying in
/// 5s · what failed", faint, cut to the lane's width, the whole message in a tooltip above it.
/// The countdown moves in place (`turn_errors::poll` wakes for each second).
fn retry_note(p: &Pal, message: &str, info: &str) -> El {
    let line = crate::tools::plain::one_line_owned(message.to_owned());
    row().key("retry").h(crate::working::H).gap(4.0).center_y().shrink().min_w(0.0).role("status")
        .hit().cursor(rune::Cursor::Help).help(message.to_owned()).help_above()
        .child(text(info.to_owned()).key("info").font(UI.features("\"tnum\"")).color(p.faint))
        .child(text("\u{00b7}").key("sep").font(UI).color(p.faint))
        .child(text(line).key("what").font(UI).color(p.faint).shrink().min_w(0.0).truncate_fade())
}

/// The lane's row, as official's `StatusLane` lays it out (`timeline-status-lane`: flex, centred,
/// 8 apart): Working's `words`, then what the host puts beside them (the background hint),
/// centred on the 16 pt line, which sits at `LANE_TEXT_TOP` either way. Hidden, Working takes no
/// room, so the hint starts the lane while a thought stands in for the words. On the active
/// session's last lane Working and its frozen retry hint fade together; what sits beside it shows there too, the hint fading out
/// once the run ends. A retry's countdown (`retry`) stands where the hint would. The lane of
/// the turn a launched prompt opens (`landing`) waits, unseen, until that prompt's bubble lands.
#[allow(clippy::too_many_arguments)]
fn status_row<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, turn_key: &str, activity: &Activity, working: bool, drawn: bool,
    delay_in: bool, hint_lane: bool, landing: bool, fades: Option<&crate::working::Fades>,
) -> El {
    use crate::working::{H, LANE, ROW_TOP};
    let quiet = s.reduced_motion() || s.software_decorative_reduced();
    let (words, heading, retry) = match activity {
        Activity::Label { words, heading, retry } => (*words, heading.as_deref(), retry.as_ref()),
        Activity::Empty => ("", None, None),
    };
    let word_el = crate::working::row(s, p, session, working, words, fades.map(|_| turn_key)).key("working");
    let heading_text = heading.unwrap_or_default();
    let heading_el = crate::working::heading_row_edge(
        s, p, &format!("status-thought-{session}"), heading_text, 8.0, crate::working::HEADING_STAGGER, opencode_ui::roll::EDGE_X,
    ).key("thought-heading");
    let mut status_pair = row().key("status-pair").h(H).center_y().gap(0.0);
    if !heading_text.is_empty() || retry.is_some() { status_pair = status_pair.shrink().min_w(0.0); }
    if !quiet { status_pair = status_pair.animate_layout().animated_changes().motion(opencode_ui::roll::SLIDE); }
    status_pair = status_pair.child(word_el).child(heading_el);
    if let Some((message, info)) = retry {
        status_pair = status_pair.child(retry_note(p, message, info).ml(8.0));
    }
    let launch = fades.filter(|_| landing && !quiet);
    let wipe = launch.filter(|_| s.smooth_timeline() && opencode_i18n::direction() != opencode_i18n::Direction::Rtl);
    if let Some(f) = wipe {
        status_pair = crate::working::reveal(s, f, words, status_pair);
    }
    if !working { status_pair = status_pair.inert().a11y_hidden(); }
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
        Some(f) if live_tracks(s, session, f, working || drawn, landing) => {
            status_pair.live_opacity(f.working.binding_working(delay_in))
        }
        _ => status_pair.opacity(if working { 1.0 } else { 0.0 }).opacity_motion(INSTANT),
    };
    let hint = if retry.is_none() && hint_lane { s.turn_tail_extra(p, session, hint_lane) } else { None };
    let hint = match (wipe, hint) {
        (Some(f), Some(hint)) => Some(row().key("hint-gate").center_y().live_opacity(f.binding_pending()).child(hint)),
        (_, hint) => hint,
    };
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
    status = status.ride_bottom(ROW_TOP);
    // The turn a launched prompt opens shows its lane once that prompt's bubble lands.
    if let Some(f) = launch.filter(|_| wipe.is_none()) {
        status = status.live_opacity(f.binding_pending());
    }
    status
}
