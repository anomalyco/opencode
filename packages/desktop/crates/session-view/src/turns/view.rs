//! How a turn's folded activity group draws (`timeline-next/tools/context-group.tsx`):
//! its sticky header, virtualized step rows, disclosure rail, and step edge spacing.
//! Standalone block renderers live in [`super::blocks`].

#[path = "chrome.rs"]
mod chrome;

use std::rc::Rc;

use rune::{El, col};

use super::blocks::{
    file_run_foot_is_flush, file_run_head_is_card, file_runs_owned, file_step_is_card,
    prefixed_file_key, thoughts_in_row, with_key,
};
use super::labels::{activity_words, used_words};
use super::plan::{GroupPlan, Heading};
use super::{Loc, Step, call, file_like, grouped_read, named_skill, source_call_id};
use crate::TimelineHost;
use crate::activity::{event_row, events, label as activity};
use crate::palette::Pal;

/// Between an open group's label and its first step, and between items inside an open group:
/// 16 from text to text (`--tool-content-gap: var(--timeline-gap-s)`,
/// `context-tool-group-list { gap: var(--timeline-gap-s) }`, `timeline-next.css:416,426-427,475-486`,
/// `opencode#67760`).
const GROUP_GAP: f32 = crate::timeline::rhythm::S;
const STEP_INSET: f32 = 14.0;
/// A 28 pt trigger's empty vertical overhang on each side of its 16 pt line
/// (`timeline-next.css:402` uses `padding-block: 6px; margin-block: -6px`; Rune keeps the 28 pt
/// box and subtracts each row's overhang from the gap between rows).
pub(super) use crate::style::TRIGGER_INSET;
/// Solid room below an open group's 28 pt trigger to where its first item's visible content (and
/// any stuck file header) starts: `GROUP_GAP` less the trigger's 6 pt bottom overhang
/// (`timeline-next.css:487-494`, `16 + 6 + 20 = 42` total below `sticky_top`).
const HEADER_PAD: f32 = GROUP_GAP - TRIGGER_INSET;
/// Conservative minimum vertical stride of one planned row inside an open group: a 28 pt trigger
/// plus its 4 pt inter-row gap (`GROUP_GAP - 2 * TRIGGER_INSET`, 16 pt text-to-text). Used both
/// for the pinned-end tall-open tail glide and as the collapse sweep fallback.
pub(super) const ROW_MIN_H: f32 = 28.0 + (GROUP_GAP - 2.0 * TRIGGER_INSET);

/// The folded row (`ContextGroup`): its label, and when open, every step in order, 14 in from a
/// line 2 in from its edge (`timeline-next.css`, nested content). Plain reads in a row share a
/// line, edits, writes and patches in a row share one card of files, named skills in a row share
/// one "Loaded" line, and shells reporting back in a row share one nested events row.
/// The label only records what happened: what is live is the status line's (`StatusLane`), so
/// it never shimmers. A group of thoughts alone is one thought row, without a group around it
/// (`context-group.tsx:166-176`), and thoughts one after another in an opened group are one too
/// (`ThoughtRun`); one of shell reports alone is the events row it is. The row folds open and
/// shut on the fold's spring (`disclosure::toggle_group`), the timeline holding as Desktop's
/// does, and while open the header sticks to the timeline's top until the group scrolls past.
/// `live`: the turn is still running, so a step still under way shimmers.
#[allow(clippy::too_many_arguments)]
pub fn group<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    key: &str,
    steps: &[Step],
    at: &[Loc],
    turn: std::ops::Range<usize>,
    live: bool,
    fade: f32,
    extra_after: &std::collections::HashSet<&str>,
) -> El {
    if steps.iter().all(|st| matches!(st, Step::Thought { .. })) {
        // Match the live thought row's outer padding slot, keeping the keyed header in place.
        let inner = thoughts_in_row(
            s,
            p,
            steps,
            &[],
            live,
            false,
            fade,
            crate::style::sticky_top(),
            Some(key),
        );
        return col().w_full().child(inner);
    }
    if steps.iter().all(is_work) {
        let work = activity::work_events(steps);
        // Work alone folds by its events key, while its timeline row and scroll hold live on `key`.
        let disclosure = group_disclosure_key(key, steps);
        let hint = run_events(steps)
            .iter()
            .filter(|e| e.title.is_some())
            .count() as f32
            * ROW_MIN_H;
        let (rk, hk, dk) = (key.to_owned(), format!("{key}/trigger"), disclosure.clone());
        let (rk2, hk2, dk2) = (rk.clone(), hk.clone(), disclosure.clone());
        return event_row::view(
            s,
            p,
            session,
            &disclosure,
            &work,
            s.expanded().contains(&disclosure),
            move |s: &mut S, tx: &mut rune::Tx| {
                crate::disclosure::press_fold(s, tx, &dk, &rk, &hk, hint);
            },
            move |s: &mut S, tx: &mut rune::Tx| {
                if s.expanded().contains(&dk2) && !crate::disclosure::is_shutting(s, &dk2) {
                    crate::disclosure::press_fold(s, tx, &dk2, &rk2, &hk2, 0.0);
                }
            },
        );
    }
    if s.expanded().contains(key) || crate::disclosure::is_shutting(s, key) {
        let plan = Rc::new(GroupPlan::new(
            s,
            session,
            steps,
            Rc::new(crate::timeline::GroupLocs::new(at.to_vec())),
            live,
            extra_after,
            &[],
        ));
        return planned_group(s, p, session, key, &plan, turn, live, fade);
    }
    let heading = Heading::new(
        steps,
        activity::activity_with(steps, s.full_codemode(session)),
    );
    draw_group(s, p, session, key, &heading, None, turn, live, fade)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn planned_group<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    key: &str,
    plan: &Rc<GroupPlan>,
    turn: std::ops::Range<usize>,
    live: bool,
    fade: f32,
) -> El {
    draw_group(
        s,
        p,
        session,
        key,
        &plan.heading,
        Some(plan),
        turn,
        live,
        fade,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_group<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    key: &str,
    heading: &Heading,
    plan: Option<&Rc<GroupPlan>>,
    turn: std::ops::Range<usize>,
    live: bool,
    fade: f32,
) -> El {
    let open = s.expanded().contains(key);
    let shutting = !open && crate::disclosure::is_shutting(s, key);
    let animate = (live || super::label_settle::is_settling(s, key))
        && s.smooth_timeline()
        && !s.reduced_motion();
    let press_key = key.to_owned();
    let press_session = session.to_owned();
    let mut trigger = chrome::group_trigger_face(p, heading.text(), open, animate).on_press(
        move |s: &mut S, tx: &mut rune::Tx| {
            super::heights::press_group(s, tx, &press_session, &press_key);
        },
    );
    let files = plan.is_some_and(|p| p.files);
    let open_thought = plan.is_some_and(|p| p.open_thought);
    let mut trigger_anchor = None;
    if open || shutting {
        let sticky = crate::style::sticky_top();
        trigger = chrome::apply_open_trigger_chrome(p, trigger, sticky, files, open_thought);
        let spring = crate::disclosure::springing(s).then(|| crate::disclosure::fold(s.knobs()));
        let (anc, tracked) = with_key(format_args!("{key}/trigger"), |hk| {
            s.ends()
                .recall
                .marks(session)
                .group_header(hk, sticky, trigger, p.bg_base, spring)
        });
        trigger_anchor = Some(anc);
        trigger = tracked;
    }
    let words = match heading {
        Heading::Activity(a) => activity_words(s, p, session, key, a, live),
        Heading::Used(l) => used_words(s, p, key, l, live),
    };
    trigger = chrome::finish_group_trigger(p, trigger, words, open);
    let mut c = col()
        .w_full()
        .min_w(0.0)
        .children(trigger_anchor)
        .child(trigger);
    if let Some(plan) = plan.filter(|_| open || shutting) {
        let top = crate::style::sticky_top();
        let fold = crate::disclosure::fold(s.knobs());
        let edge = rune::StreamEdge {
            word_fade: 0.0,
            ..rune::edge::FEATHER
        };
        let win = chrome::compute_group_tail_window(s.expanded(), key, plan, open);
        let (skip, end) = (win.skip, win.end);
        let keys = &plan.keys[skip..end];
        let script_diffs = s.full_codemode(session);
        let flat = script_diffs && !s.flatten_code_mode();
        if open && win.rising_tail {
            // Save the rise's first planned key until `on_visible_rows_detail` replaces it with
            // the step actually visible below the sticky header.
            let rise = s.expanded().opening_tail_until(key).map_or(0, f64::to_bits);
            s.ends()
                .recall
                .marks(session)
                .set_tail_group(session, key, skip, rise, keys);
        }
        let sight =
            (win.rising_tail && open).then(|| (session.to_owned(), key.to_owned(), plan.clone()));
        let flatten = s.flatten_code_mode();
        let media_ver = plan.deps.media_stamp(s, session);
        let diagram_ver = plan.deps.diagram.then(|| {
            (
                s.diagrams().open_id(),
                crate::diagram::shown_id(),
                rune_kit::mermaid::web_ready_generation(),
                crate::genui::diagram_width(s).to_bits(),
            )
        });
        let script_file_ver = plan.deps.fallback.then(|| s.script_file_version(session));
        let text_ver = plan.deps.text_stamp(s);
        let version = (
            key,
            keys,
            flat,
            flatten,
            media_ver,
            diagram_ver,
            script_file_ver,
            text_ver,
        );
        let (count, session, p, group_key) = (keys.len(), session.to_owned(), *p, key.to_owned());
        let (row_keys, span, items) = (plan.clone(), turn, plan.clone());
        let group_marks = s.ends().recall.marks(&session);
        let list = col()
            .key("rows")
            .w_full()
            .transition(rune::Transition::none())
            .whole_rows()
            .growth(rune::GrowthSpec { spring: fold, edge });
        let list = if win.settling_tail {
            list.instant_changes()
        } else {
            list
        };
        let list = list
            .virtual_rows(
                count,
                36.0,
                move |_: &S, j| row_keys.keys[skip + j].clone().into(),
                move |s: &S, j| {
                    crate::style::set_sticky_top(top);
                    let _marks = crate::recall::enter(std::rc::Rc::clone(&group_marks));
                    let index = skip + j;
                    let at = &items.at;
                    let (i, n) = items.runs[index];
                    let gap = if j == 0 {
                        0.0
                    } else {
                        (GROUP_GAP - items.edges[index - 1].1 - items.edges[index].0).max(0.0)
                    };
                    let (built, closing, placeholder) = s
                        .with_transcript(&session, |t| {
                            let messages = t.messages.get(span.clone())?;
                            let steps: Vec<Step> = at
                                .get(i..i + n)?
                                .iter()
                                .map(|l| l.step(messages, script_diffs))
                                .collect::<Option<_>>()?;
                            let cx = crate::tools::Ctx {
                                session: &session,
                                live,
                                sticky: top + 28.0 + HEADER_PAD,
                            };
                            let step_fade = if matches!(steps.first(), Some(Step::Text { .. })) {
                                let text_live = live
                                    && j + 1 == count
                                    && at
                                        .get(i)
                                        .and_then(|l| match messages.get(l.entry as usize) {
                                            Some(opencode_kit::model::Message::Assistant(a)) => {
                                                Some((l.part as usize, a))
                                            }
                                            _ => None,
                                        })
                                        .is_some_and(|(pi, a)| {
                                            a.completed.is_none() && pi + 1 == a.parts.len()
                                        });
                                if text_live { fade } else { 0.0 }
                            } else {
                                fade
                            };
                            let placeholder = steps
                                .first()
                                .and_then(Step::tool_ref)
                                .is_some_and(|tool| tool.summary().input.empty_input);
                            Some((
                                step_item(
                                    s,
                                    &p,
                                    cx,
                                    &group_key,
                                    &items.keys[index],
                                    &steps,
                                    live,
                                    step_fade,
                                    &items.after,
                                    &items.output,
                                ),
                                chrome::closing_step(
                                    s.expanded(),
                                    &group_key,
                                    &steps,
                                    &items.output,
                                ),
                                placeholder,
                            ))
                        })
                        .flatten()
                        .unwrap_or_else(|| (col(), false, false));
                    chrome::group_step_row_wrap(
                        s.knobs(),
                        gap,
                        built,
                        closing,
                        placeholder,
                        s.reduced_motion(),
                    )
                },
            )
            .virtual_rows_version(version)
            .virtual_overscan(0.5, 0.25);
        let list = if let Some((sight_session, sight_group, sight_keys)) = sight {
            list.on_visible_rows_detail(move |s: &mut S, visible: rune::VisibleRows| {
                s.ends().recall.marks(&sight_session).set_tail_visible(
                    &sight_session,
                    &sight_group,
                    &sight_keys.keys[skip..end],
                    &visible,
                );
                false
            })
        } else {
            list
        };
        let collapse = crate::disclosure::collapse_group::<S>(key.to_owned());
        let rail = if open && !win.rising_tail && !win.settling_tail {
            crate::style::growing_rail(&p, win.rail_top, win.rail_bottom, collapse)
        } else {
            crate::style::nested_rail(&p, win.rail_top, win.rail_bottom, collapse)
        };
        c = c.child(chrome::group_steps_shell(s.knobs(), list, rail, &win, open));
    }
    c
}

/// Keyed selector path to virtual step `step` inside tool group `group` (`steps-box -> tail-clip -> steps -> rows`).
pub fn group_step_path(group: &str, step: &str) -> String {
    format!("{group}/steps-box/tail-clip/steps/rows/{step}")
}

/// A step that is work running on, in an opened group: a background shell reporting back
/// (`ContextGroup`'s `WorkRun`). Subagents never join a group.
pub(super) fn is_work(st: &Step) -> bool {
    matches!(st, Step::Notice(n) if events::notice_event(n).is_some())
}

/// The disclosure a group folds by, which its row's clip watches (`timeline::wrap`): a group of
/// thoughts alone opens by its first thought's row (`r-{msg}-{index}`), work alone by the events
/// row it is (`{key}:events:{work}`), and anything else by the group's own key (`c-`).
pub fn group_disclosure_key(key: &str, steps: &[Step]) -> String {
    if let Some(Step::Thought { msg, index, .. }) = steps.first()
        && steps.iter().all(|st| matches!(st, Step::Thought { .. }))
    {
        return format!("r-{msg}-{index}");
    }
    if let Some(first) = steps.first().filter(|st| is_work(st))
        && steps.iter().all(is_work)
    {
        return format!("{key}:events:{}", work_key(first));
    }
    key.to_owned()
}

/// Length of the planned row run starting at `steps[i]`: consecutive work reports, thoughts,
/// plain reads (from the same source call), file edits, or named skills (from the same source
/// call) share one row.
fn next_run(steps: &[Step], i: usize) -> usize {
    let run = |f: fn(&Step) -> bool| steps[i..].iter().take_while(|st| f(st)).count();
    let src = source_call_id(&steps[i]);
    let same_src_run = |f: fn(&Step) -> bool| {
        steps[i..]
            .iter()
            .take_while(|st| f(st) && source_call_id(st) == src)
            .count()
    };
    match &steps[i] {
        st if is_work(st) => run(is_work),
        Step::Thought { .. } => run(|st| matches!(st, Step::Thought { .. })),
        st if grouped_read(st) => same_src_run(grouped_read),
        st if file_like(st) => run(file_like),
        st if named_skill(st) => same_src_run(named_skill),
        _ => 1,
    }
}

/// An open group's rows: each the step at its first index and how many steps it draws (plain
/// reads, file edits, named skills and work running on in a row share one).
pub(super) fn plan(steps: &[Step], prefix: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = prefix.to_vec();
    let mut i = prefix.last().map_or(0, |&(start, n)| start + n);
    while i < steps.len() {
        let n = next_run(steps, i);
        out.push((i, n));
        i += n;
    }
    out
}

/// The key of the group row whose first step is `steps[i]`, as [`step_item`] keys it: from
/// what the step is (an id, or its place in the transcript, `at`), never its place among the
/// group's steps, so a step joining the group above an open row never remounts the rows under it.
pub(super) fn item_key(steps: &[Step], at: &[Loc], i: usize) -> String {
    match &steps[i] {
        st if is_work(st) => work_key(st),
        Step::Thought { msg, index, .. } => format!("r-{msg}-{index}"),
        Step::Notice(n) => format!("notice-{}", n.id),
        Step::Text { .. } => match at.get(i) {
            Some(l) => format!("text-{}-{}", l.entry, l.part),
            None => format!("text-{i}"),
        },
        st if grouped_read(st) => format!("reads-{}", st.tool_ref().map_or("", |t| t.id)),
        st if file_like(st) => prefixed_file_key("files-", st),
        st if named_skill(st) => format!("skills-{}", st.tool_ref().map_or("", |t| t.id)),
        st if st.tool_ref().is_some() => format!("step-{}", st.tool_ref().map_or("", |t| t.id)),
        Step::Change { .. } => prefixed_file_key("files-", &steps[i]),
        _ => format!("step-{i}"),
    }
}

/// A run of work's key: its first report's.
pub(super) fn work_key(st: &Step) -> String {
    match st {
        Step::Notice(n) => format!("work-{}", n.id),
        _ => String::from("work-"),
    }
}

/// Events in a run of work (`ContextGroup`'s `items`): shells reporting back, in order.
pub(super) fn run_events(steps: &[Step]) -> Vec<events::Event> {
    steps.iter().filter_map(activity::step_event).collect()
}

/// How far inside its box an open group's row visually starts (`TRIGGER_INSET` for a 28 pt
/// trigger, `0.0` for a bordered file card, top half-leading for commentary prose).
pub(super) fn step_head(steps: &[Step]) -> f32 {
    let Some(first) = steps.first() else {
        return TRIGGER_INSET;
    };
    match first {
        st if is_work(st) => TRIGGER_INSET,
        Step::Thought { .. } => TRIGGER_INSET,
        Step::Notice(_) => 0.0,
        Step::Text { body } => crate::timeline::rhythm::prose_top_inset_prose(body),
        st if grouped_read(st) || named_skill(st) => TRIGGER_INSET,
        _ if file_like(first) => {
            if file_run_head_is_card(steps) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        st if st.tool_ref().is_some() => TRIGGER_INSET,
        Step::Change { .. } => {
            if file_step_is_card(first) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        _ => TRIGGER_INSET,
    }
}

/// How far inside its box an open group's row visually ends (`TRIGGER_INSET` for a 28 pt
/// trigger or thought row whose open prose trim lives inside `body_slot`; `0.0` for a card,
/// flat/open execute, or open tool body; bottom half-leading for commentary prose).
pub(super) fn step_foot<S: TimelineHost>(
    s: &S,
    session: &str,
    live: bool,
    steps: &[Step],
    after_ids: &std::collections::HashSet<&str>,
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> f32 {
    let Some(first) = steps.first() else {
        return TRIGGER_INSET;
    };
    match first {
        st if is_work(st) => TRIGGER_INSET,
        Step::Thought { .. } => TRIGGER_INSET,
        Step::Notice(_) => 0.0,
        Step::Text { body } => body.with_str(crate::timeline::rhythm::prose_bottom_trim),
        st if grouped_read(st) || named_skill(st) => TRIGGER_INSET,
        _ if file_like(first) => {
            if file_run_foot_is_flush(steps, output_after) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        st if st.tool_ref().is_some() => {
            let id = st.tool_ref().map_or("", |t| t.id);
            let cx = crate::tools::Ctx {
                session,
                live,
                sticky: 0.0,
            };
            if call(st)
                .is_some_and(|c| crate::tools::shows_body_with(s, cx, &c, after_ids.contains(id)))
            {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        Step::Change { .. } => {
            if file_run_foot_is_flush(steps, output_after) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        _ => TRIGGER_INSET,
    }
}

/// One open group's row, `steps` those it draws ([`plan`]).
#[allow(clippy::too_many_arguments)]
fn step_item<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: crate::tools::Ctx,
    group: &str,
    row_key: &str,
    steps: &[Step],
    live: bool,
    fade: f32,
    after_ids: &std::collections::HashSet<String>,
    output_after: &std::collections::HashMap<String, (String, String)>,
) -> El {
    let Some(first) = steps.first() else {
        return col();
    };
    match first {
        st if is_work(st) => {
            let key = format!("{group}:events:{}", work_key(st));
            let hold = format!("work-{key}");
            let open = s.expanded().contains(&key);
            col()
                .key(hold.clone())
                .w_full()
                .child(event_row::grouped_view(
                    s,
                    p,
                    cx.session,
                    &key,
                    &run_events(steps),
                    open,
                    crate::disclosure::set::<S>(key.clone(), false, hold.clone()),
                    crate::disclosure::collapse::<S>(key.clone(), false, hold),
                ))
        }
        // A 28 pt thought trigger has `TRIGGER_INSET` (6 pt) top overhang above its 16 pt line, so
        // subtracting it aligns the stuck trigger with its resting spot `GROUP_GAP` under the group
        // header with zero jump. Inside an open group, the nested row's key is its own `r-*` key.
        Step::Thought { msg, index, .. } => with_key(format_args!("r-{msg}-{index}"), |rkey| {
            thoughts_in_row(
                s,
                p,
                steps,
                &[],
                live,
                false,
                fade,
                (cx.sticky - TRIGGER_INSET).max(0.0),
                Some(rkey),
            )
        }),
        // No vertical padding on grouped notices (`timeline-next/row.tsx:1066`, `opencode#67760`).
        Step::Notice(n) => with_key(format_args!("notice-{}", n.id), |k| {
            col()
                .key(k)
                .w_full()
                .child(crate::turn_errors::grouped_notice(s, p, n))
        }),
        // Commentary is keyed by its place among the group's steps, as it has no id.
        Step::Text { body } => body.with_str(|b| {
            with_key(format_args!("{group}:{row_key}"), |k| {
                col()
                    .w_full()
                    .child(crate::timeline::parts::markdown_view_find_in(
                        s,
                        p,
                        cx.session,
                        k,
                        b,
                        if live { fade } else { 0.0 },
                        false,
                        None,
                        None,
                    ))
            })
        }),
        st if grouped_read(st) => {
            let calls: Vec<crate::tools::Call> = steps.iter().filter_map(call).collect();
            with_key(format_args!("reads-{}", calls[0].id), |k| {
                col()
                    .key(k)
                    .w_full()
                    .child(crate::tools::cached_reads(s, p, cx, &calls, STEP_INSET))
            })
        }
        st if file_like(st) => file_runs_owned(s, p, cx, steps, output_after),
        st if named_skill(st) => {
            let calls: Vec<crate::tools::Call> = steps.iter().filter_map(call).collect();
            with_key(format_args!("skills-{}", calls[0].id), |k| {
                col()
                    .key(k)
                    .w_full()
                    .child(crate::tools::cached(s, p, cx, &calls, || {
                        crate::tools::skill_group(s, p, cx, &calls)
                    }))
            })
        }
        st if st.tool_ref().is_some() => {
            let Some(t) = st.tool_ref() else { return col() };
            let c = crate::tools::Call::from_payload(t.id, t.name, t.status, t.payload);
            let after_changes = after_ids.contains(t.id);
            with_key(format_args!("step-{}", t.id), |k| {
                col().key(k).w_full().child(crate::tools::view_in(
                    s,
                    p,
                    cx,
                    &c,
                    after_changes,
                    STEP_INSET,
                ))
            })
        }
        Step::Change { .. } => file_runs_owned(s, p, cx, steps, output_after),
        _ => col(),
    }
}
