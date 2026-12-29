//! Non-generic span projection engine outlined from [`super::span`].

use std::ops::Range;

use opencode_kit::model::{self, Inbox, Message, Transcript};

use super::super::{
    PendingKind, RowContent, RowSpec, TurnDiffDetail, TurnTailDetail, delivery, echoes_user_shell_in,
    entries_for, interrupted, prompt_images_in, prompts_join, rhythm, turn_cache,
};
use super::{Inputs, MsgIx, Open, SpanBuilder, SpanOut, TurnBuild, run_at, run_key};
use crate::compaction::Run;
use crate::detail::{Placement, notice_placement};
use crate::turns::{self, Entry};

pub(super) struct ProjectHost<'a> {
    pub(super) cache: turn_cache::TurnCacheHost<'a>,
    pub(super) sources_enabled: bool,
    pub(super) has_host_waiting: bool,
    pub(super) inbox: Option<&'a Inbox>,
}

fn has_sources(sources_enabled: bool, t: &Transcript, index: usize) -> bool {
    sources_enabled && crate::sources_chip::of(t, index).is_some()
}

fn last_run_step_has_error(before: &[Message]) -> bool {
    for m in before.iter().rev() {
        match m {
            Message::Assistant(a) => return a.has_error() && !a.failure().is_some_and(|f| interrupted(&f.kind)),
            Message::User { .. } => return false,
            Message::Notice(n) if n.is_idle() => return false,
            _ => {}
        }
    }
    false
}

#[inline(never)]
pub(super) fn project_inner(
    host: &ProjectHost<'_>,
    t: &Transcript,
    inp: &Inputs<'_>,
    range: Range<usize>,
    last: bool,
) -> SpanOut {
    // Rows stand above a span that doesn't start the transcript.
    let base = range.start > 0;
    let older = inp.older() || base;
    let mut out = SpanBuilder::new(inp.timeline_tiles(), older);
    let shown = inp.shown();
    let fork_at = inp.fork_at();
    let messages = &t.messages[..shown];
    let detail = &inp.detail;
    let script_diffs = inp.full_codemode();
    let flatten_cm = inp.flatten_code_mode();
    let turn_diffs = inp.turn_diffs();
    let mut turn_build = TurnBuild::Idle;
    // The run under way (`execution`): its first prompt and the files its steps changed.
    // Only needed when `turn_diffs` is enabled and an `Idle` notice inside `range` can flush it.
    let track_run = turn_diffs && t.prev_idle_before(range.end).is_some_and(|i| i >= range.start);
    let mut run = if base && track_run { run_at(t, range.start, fork_at) } else { None };
    let mut open = Open {
        turn: messages
            .get(range.start)
            .map_or_else(Box::<str>::default, |m| Box::from(m.id())),
        first: 0,
        reply: None,
        last_step: None,
        aborted: false,
        reply_emitted: false,
        can_reply: matches!(
            messages.get(range.start),
            Some(Message::User { .. } | Message::Assistant(_))
        ),
    };
    let mut at = messages[range.clone()]
        .iter()
        .enumerate()
        .map(|(i, m)| (range.start + i, m))
        .peekable();
    while let Some((mi, m)) = at.next() {
        if fork_at == Some(mi) {
            turn_build.flush(&host.cache, t, &mut out, mi, false, detail, script_diffs, flatten_cm, turn_diffs, !open.reply_emitted);
            seal(host.sources_enabled, t, &mut out, &open, inp.hint_footer);
            out.push(RowSpec { key: super::super::fork_origin::ROW_KEY.to_owned(), content: RowContent::ForkOrigin(Run::default()), streaming: false });
            open = Open {
                turn: Box::from(m.id()),
                first: u32::try_from(out.len()).unwrap_or(u32::MAX),
                reply: None,
                last_step: None,
                aborted: false,
                reply_emitted: false,
                can_reply: matches!(m, Message::User { .. } | Message::Assistant(_)),
            };
            run = None;
        }
        match m {
            Message::Assistant(a) => {
                // A reply doesn't join a shell command's turn.
                if matches!(turn_build, TurnBuild::Shell { .. }) {
                    turn_build.flush(
                        &host.cache,
                        t,
                        &mut out,
                        mi,
                        false,
                        detail,
                        script_diffs,
                        flatten_cm,
                        turn_diffs,
                        false,
                    );
                }
                open.can_reply = true;
                if matches!(turn_build, TurnBuild::Idle)
                    && let Some(hit) = turn_cache::prefix(
                        &host.cache,
                        t,
                        mi,
                        range.end,
                        detail,
                        script_diffs,
                        flatten_cm,
                        turn_diffs,
                        run.as_mut().filter(|_| turn_diffs).map(|r| &mut r.1),
                    )
                {
                    if let Some(ls) = hit.last_step {
                        open.last_step = MsgIx::new(ls);
                    }
                    if let Some(lr) = hit.last_reply {
                        open.reply = MsgIx::new(lr);
                    }
                    open.aborted = hit.aborted;
                    turn_build = TurnBuild::Assistant {
                        start: mi,
                        prefix_end: hit.cursor,
                        steps: Vec::new(),
                    };
                    let skip = hit.cursor - mi - 1;
                    if skip > 0 {
                        let _ = at.nth(skip - 1);
                    }
                    continue;
                }
                if let Some(r) = &mut run {
                    r.1.extend(a.changed().iter().cloned());
                }
                open.last_step = MsgIx::new(mi);
                let step_aborted = a.failure().is_some_and(|f| interrupted(&f.kind));
                if super::super::parts::last_reply_text(m).is_some() {
                    open.reply = MsgIx::new(mi);
                }
                open.aborted = step_aborted;
                turn_build.push(mi, Entry::Step(a));
                // Steps after an interrupted one (the run went on after a stop) sit under an
                // Interrupted divider: the user stopped the turn, so the timeline confirms it
                // whatever the setting (`timeline-next/projection.ts`'s `turnRows`).
                if step_aborted && matches!(messages.get(mi + 1), Some(Message::Assistant(_))) {
                    open.reply_emitted |= turn_build.flush(
                        &host.cache,
                        t,
                        &mut out,
                        mi + 1,
                        false,
                        detail,
                        script_diffs,
                        flatten_cm,
                        turn_diffs,
                        !open.reply_emitted,
                    );
                    out.push(RowSpec {
                        key: ["d-", a.id.as_str()].concat(),
                        content: RowContent::TurnDivider(Run::default()),
                        streaming: false,
                    });
                    open.reply = None;
                    open.aborted = false;
                }
            }
            // A run ends: surface any failed-idle error that no assistant step in this run
            // already reported (e.g. provider.no-route before creating an assistant message), and
            // with Changed files on, list the files it changed after its work.
            Message::Notice(n) if matches!(n.kind, model::NoticeKind::Idle(_)) => {
                let is_failed_idle = n.idle_error().is_some_and(|e| !interrupted(&e.kind));
                let has_idle_err = is_failed_idle && !last_run_step_has_error(&messages[..mi]);
                let diff = run.take().filter(|r| turn_diffs && !r.1.is_empty());
                if is_failed_idle || diff.is_some() {
                    open.reply_emitted |= turn_build.flush(
                        &host.cache,
                        t,
                        &mut out,
                        mi,
                        false,
                        detail,
                        script_diffs,
                        flatten_cm,
                        turn_diffs,
                        !open.reply_emitted,
                    );
                    if has_idle_err {
                        let reply_head = open.can_reply && !open.reply_emitted;
                        open.reply_emitted |= reply_head;
                        out.push(RowSpec {
                            key: ["e-", n.id.as_str()].concat(),
                            content: RowContent::Error { message: mi, pt: 24.0, reply_head },
                            streaming: false,
                        });
                    }
                    if let Some((from, files)) = diff {
                        out.push(RowSpec {
                            key: ["td-", n.id.as_str()].concat(),
                            content: RowContent::TurnDiff {
                                from: from.into_boxed_str(),
                                detail: Box::new(TurnDiffDetail {
                                    idle: mi as u32,
                                    pt: 16.0,
                                    files: files.into_iter().collect(),
                                }),
                            },
                            streaming: false,
                        });
                    }
                } else {
                    turn_build.push_if_open(Entry::Idle);
                }
            }
            Message::Notice(n) if echoes_user_shell_in(t, shown, n) => {
                turn_build.push_if_open(Entry::Skip);
            }
            Message::Notice(n)
                if turn_build.is_open() || crate::detail::notice_folds(n, detail) =>
            {
                match notice_placement(n, detail) {
                    _ if crate::detail::notice_folds(n, detail) => {
                        turn_build.push(mi, Entry::Notice(n));
                    }
                    Placement::Hidden => turn_build.push_if_open(Entry::Skip),
                    _ => {
                        open.reply_emitted |= turn_build.flush(
                            &host.cache,
                            t,
                            &mut out,
                            mi,
                            false,
                            detail,
                            script_diffs,
                            flatten_cm,
                            turn_diffs,
                            !open.reply_emitted,
                        );
                        let pt = if crate::turn_errors::is_divider(n) {
                            0.0
                        } else {
                            rhythm::NOTICE_PT
                        };
                        out.push(RowSpec {
                            key: ["n-", n.id.as_str()].concat(),
                            content: RowContent::Notice {
                                message: mi as u32,
                                alongside: None,
                                from: None,
                                run: Run::default(),
                                pt,
                            },
                            streaming: false,
                        });
                    }
                }
            }
            Message::Notice(n) => {
                if notice_placement(n, detail) == Placement::Separate {
                    let pt = if crate::turn_errors::is_divider(n) {
                        0.0
                    } else {
                        rhythm::NOTICE_PT
                    };
                    out.push(RowSpec {
                        key: ["n-", n.id.as_str()].concat(),
                        content: RowContent::Notice {
                            message: mi as u32,
                            alongside: None,
                            from: None,
                            run: Run::default(),
                            pt,
                        },
                        streaming: false,
                    });
                }
            }
            Message::User { id, .. } => {
                if track_run {
                    run.get_or_insert_with(|| (id.clone(), Default::default()));
                }
                let mut end = delivery::end(
                    turn_build.prefix_range(),
                    turn_build.steps(),
                    messages,
                    mi,
                    detail,
                );
                if let Some(fk) = fork_at && fk > mi && fk < end { end = fk; }
                let extra = if turn_build.is_open() {
                    entries_for(t, shown, &messages[mi..end], detail)
                } else {
                    Vec::new()
                };
                turn_build.flush_extended(
                    &host.cache,
                    t,
                    &mut out,
                    extra,
                    end,
                    false,
                    detail,
                    script_diffs,
                    flatten_cm,
                    turn_diffs,
                    !open.reply_emitted,
                );
                seal(host.sources_enabled, t, &mut out, &open, inp.hint_footer);
                let has_prior = out.has_prior();
                delivery::rows(
                    &mut out.pending,
                    has_prior,
                    messages,
                    mi..end,
                    older,
                    detail,
                    inp.pending.first().copied().filter(|_| !inp.runs_off() && fork_at != Some(shown)),
                );
                // The turn is its last prompt's: a steer joining a run of prompts opens its own.
                let turn = messages[mi..end].iter().rev().find_map(|m| match m {
                    Message::User { id, .. } => Some(id.as_str()),
                    _ => None,
                });
                open = Open {
                    turn: Box::from(turn.unwrap_or(id.as_str())),
                    first: u32::try_from(out.len()).unwrap_or(u32::MAX),
                    reply: None,
                    last_step: None,
                    aborted: false,
                    reply_emitted: false,
                    can_reply: true,
                };
                while at.next_if(|(i, _)| *i < end).is_some() {}
            }
            Message::Note { id, step, .. } => {
                turn_build.flush(
                    &host.cache,
                    t,
                    &mut out,
                    mi,
                    false,
                    detail,
                    script_diffs,
                    flatten_cm,
                    turn_diffs,
                    !open.reply_emitted,
                );
                seal(host.sources_enabled, t, &mut out, &open, inp.hint_footer);
                open = Open {
                    turn: Box::from(id.as_str()),
                    first: u32::try_from(out.len()).unwrap_or(u32::MAX),
                    reply: None,
                    last_step: None,
                    aborted: false,
                    reply_emitted: false,
                    can_reply: false,
                };
                let gap = if out.is_empty() && !base { 8.0 } else { 16.0 };
                out.shell_gaps.push((out.pending.len(), mi, gap));
                turn_build = TurnBuild::Shell {
                    start: mi,
                    steps: vec![Entry::Step(step)],
                };
            }
            Message::Compaction(c) => {
                open.reply_emitted |= turn_build.flush(
                    &host.cache,
                    t,
                    &mut out,
                    mi,
                    false,
                    detail,
                    script_diffs,
                    flatten_cm,
                    turn_diffs,
                    !open.reply_emitted,
                );
                for piece in crate::compaction::pieces(c) {
                    out.push(RowSpec {
                        key: piece.key(&c.id),
                        content: RowContent::Compaction {
                            message: mi as u32,
                            piece,
                            run: Run::default(),
                        },
                        streaming: false,
                    });
                }
            }
        }
    }
    if !last {
        // The next span's first prompt ends this span's turn, as it would mid-transcript.
        let end = if fork_at == Some(range.end) {
            range.end
        } else {
            let mut end = delivery::end(turn_build.prefix_range(), turn_build.steps(), messages, range.end, detail);
            if let Some(fk) = fork_at && fk > range.end && fk < end { end = fk; }
            end
        };
        let extra = if turn_build.is_open() {
            entries_for(t, shown, &messages[range.end..end], detail)
        } else {
            Vec::new()
        };
        turn_build.flush_extended(
            &host.cache,
            t,
            &mut out,
            extra,
            end,
            false,
            detail,
            script_diffs,
            flatten_cm,
            turn_diffs,
            !open.reply_emitted,
        );
        seal(host.sources_enabled, t, &mut out, &open, inp.hint_footer);
        return out.finish(t);
    }
    let had_open_turn = turn_build.is_open();
    let trailing_live =
        inp.turn_busy() && turn_build.has_live_step_since_idle(messages, inp.executing());
    turn_build.flush(
        &host.cache,
        t,
        &mut out,
        shown,
        trailing_live,
        detail,
        script_diffs,
        flatten_cm,
        turn_diffs,
        !open.reply_emitted,
    );
    // Background results and external inputs wait, each a notice of its own, in the
    // order the server admitted them (`visibleTimelineMessages`): above the run's tail, where
    // each lands as it is delivered, under the same key.
    let notices: Vec<RowSpec> = match host.inbox {
        Some(i) if inp.revert.is_none() => i
            .waiting_notices()
            .filter(|n| !echoes_user_shell_in(t, shown, n) && notice_placement(n, detail) != Placement::Hidden)
            .map(|n| {
                let kind = match &n.kind {
                    model::NoticeKind::Finished(f) if f.subagent => PendingKind::Subagent,
                    model::NoticeKind::External(_) => PendingKind::External,
                    _ => PendingKind::Report,
                };
                RowSpec {
                    key: turns::notice_row_key(n, detail),
                    content: RowContent::PendingNotice(Box::from(n.id.as_str()), kind, rhythm::NOTICE_PT),
                    streaming: false,
                }
            })
            .collect(),
        _ => Vec::new(),
    };
    let waits = !notices.is_empty();
    match inp.actions {
        Some(last_ix) => {
            let last = last_ix.get();
            let has_pending_work = !inp.pending.is_empty()
                || inp.queued.is_some()
                || inp.executing()
                || host.has_host_waiting;
            let assistant_settled = !has_pending_work
                && matches!(&messages[last], Message::Assistant(a) if {
                    let idle_after = messages[last + 1..].iter().any(|m| matches!(m, Message::Notice(n) if matches!(n.kind, model::NoticeKind::Idle(_))));
                    idle_after || !assistant_step_live(a, inp.executing())
                });
            let tail_busy = inp.busy() && inp.revert.is_none() && !assistant_settled;
            let at = out.tail_at(
                t,
                open.first as usize,
                open.reply.is_none() && open.last_step.is_none(),
                tail_busy,
            );
            let reports = notices.len();
            out.bump_shells(at, reports + 1);
            out.pending.splice(at..at, notices);
            let at = at + reports;
            let tail = out.tail_extra(t, at);
            let interrupted =
                !tail_busy && (inp.stopped() || crate::run_state::aborted(&t.messages[last]));
            // When an empty turn finishes, the gap folds away during the last
            // Working fade. Do not move its height back into the fading row.
            let prompt_lead =
                if open.reply.is_some() || rhythm::last_prompt_key(&out.pending[..at]).is_none() {
                    rhythm::PromptLead::None
                } else if tail_busy || interrupted {
                    rhythm::PromptLead::Present
                } else {
                    rhythm::PromptLead::Retiring
                };
            out.pending.insert(
                at,
                RowSpec {
                    key: ["tail-", &open.turn].concat(),
                    content: RowContent::TurnTail {
                        reply: open.reply.map(MsgIx::get_u32),
                        anchor: last_ix.get_u32(),
                        detail: Box::new(TurnTailDetail {
                            run: run_key(t, shown, &open.turn, fork_at).into_boxed_str(),
                            tail: if prompt_lead == rhythm::PromptLead::None {
                                tail
                            } else {
                                tail - rhythm::PROMPT_LEAD
                            },
                            prompt_lead,
                            busy: tail_busy,
                        }),
                    },
                    streaming: false,
                },
            );
            if let Some(RowSpec {
                content: RowContent::TurnDiff { detail, .. },
                ..
            }) = out.pending.get_mut(at + 1)
            {
                let sources = !tail_busy
                    && open
                        .reply
                        .is_some_and(|i| has_sources(host.sources_enabled, t, i.get()));
                let (copy_y, lane_h) = super::super::tail::geometry(
                    t,
                    open.reply.map(MsgIx::get),
                    sources && !interrupted,
                    interrupted,
                    tail,
                );
                let footer =
                    super::super::tail::lane_footer(copy_y, open.reply.is_some(), interrupted);
                detail.pt = (detail.pt - (lane_h - footer).max(0.0)).max(0.0);
            }
        }
        None => {
            seal(host.sources_enabled, t, &mut out, &open, inp.hint_footer);
            out.pending.extend(notices);
        }
    }
    if fork_at == Some(shown) {
        out.push(RowSpec { key: super::super::fork_origin::ROW_KEY.to_owned(), content: RowContent::ForkOrigin(Run::default()), streaming: false });
    }
    if let Some(id) = inp.queued {
        out.push(RowSpec {
            key: ["cmpq-", id].concat(),
            content: RowContent::CompactionQueued(Run::default()),
            streaming: false,
        });
    }
    let mut prev_has_text = match messages.last() {
        Some(Message::User { text, .. })
            if !had_open_turn && !inp.runs_off() && !waits && fork_at != Some(shown) =>
        {
            !text.is_blank()
        }
        _ => false,
    };
    let pending = &inp.pending;
    for (k, item) in pending.iter().enumerate() {
        let above = prev_has_text && prompts_join("x", item);
        let below = pending
            .get(k + 1)
            .is_some_and(|n| prompts_join(&item.text, n));
        let has_prior = out.has_prior();
        let top = prompt_images_in(&mut out.pending, &item.id, older || has_prior, above);
        if !item.text.trim().is_empty()
            || !model::user_comments(&item.id).is_empty()
            || !super::super::attachments::any(&item.id)
        {
            out.push(RowSpec {
                key: ["u-", item.id.as_str()].concat(),
                content: RowContent::Pending {
                    id: item.id.clone(),
                    above,
                    below,
                    top,
                },
                streaming: false,
            });
        }
        prev_has_text = !item.text.trim().is_empty();
    }
    if !pending.is_empty() {
        out.push(RowSpec {
            key: ["pending-footer-", t.session.as_str()].concat(),
            content: RowContent::PendingFooter,
            streaming: false,
        });
    }
    out.finish(t)
}

pub(super) fn assistant_step_live(a: &model::Assistant, executing: bool) -> bool {
    (!a.has_error() || a.retry().is_some())
        && !a
            .failure()
            .is_some_and(|f| crate::timeline::interrupted(&f.kind))
        && (a.completed.is_none() || executing)
}

/// Keep the tail key and position through the reply, interruption or final hint fade.
fn seal(
    sources_enabled: bool,
    t: &Transcript,
    out: &mut SpanBuilder,
    open: &Open,
    hint: Option<MsgIx>,
) {
    let fading =
        open.last_step.is_some() && hint.is_some_and(|i| t.messages[i.get()].id() == &*open.turn);
    if open.reply.is_none() && !open.aborted && !fading {
        return;
    }
    let at = out.tail_at(t, open.first as usize, open.reply.is_none() && open.last_step.is_none(), false);
    out.bump_shells(at, 1);
    let anchor = open.reply.or(open.last_step).map_or(0, MsgIx::get_u32);
    let sources = !open.aborted
        && open
            .reply
            .is_some_and(|i| has_sources(sources_enabled, t, i.get()));
    let extra = if open.reply.is_none() {
        out.tail_extra(t, at)
    } else {
        0.0
    };
    out.pending.insert(
        at,
        RowSpec {
            key: ["tail-", &open.turn].concat(),
            content: RowContent::TurnFooter {
                reply: open.reply.map(MsgIx::get_u32),
                anchor,
                interrupted: open.aborted,
                sources,
                extra,
            },
            streaming: false,
        },
    );
}

