//! How a turn's folded activity group draws (`timeline-next/tools/context-group.tsx`):
//! its sticky header, virtualized step rows, disclosure rail, and step edge spacing.
//! Standalone block renderers live in [`super::blocks`].

#[path = "chrome.rs"]
mod chrome;

use std::collections::HashSet;
use std::rc::Rc;

use rune::{El, col};

use super::blocks::{
    GroupKind, StepItemHooks, WorkGroupPrep, classify_group, file_run_head_is_card,
    file_runs_owned, file_step_is_card, full_col, prefixed_file_key, prepare_work_group,
    step_foot_in, step_item_in, thoughts_in_row, with_apps_in, with_key,
};
use super::labels::{activity_words, used_words};
use super::plan::{GroupPlan, Heading};
use super::{Loc, Step, file_like, grouped_read, named_skill, source_call_id};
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
/// Above this many planned rows an open group mounts its steps via `virtual_rows_key_with`
/// (matching `tools::diff`'s `VIRTUAL = 64`). Smaller groups render as plain keyed children so
/// they do not register a nested virtual list on the outer timeline scroll viewport and block
/// `PoseOnly` scrolling.
const VIRTUAL_STEPS: usize = 64;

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
    extra_after: &HashSet<&str>,
) -> El {
    match classify_group(steps) {
        GroupKind::Thoughts => {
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
            return full_col(inner);
        }
        GroupKind::Work => {
            let WorkGroupPrep {
                work,
                rk,
                hk,
                dk,
                hint,
            } = prepare_work_group(key, steps);
            let open = s.expanded().contains(&dk);
            let disc = Rc::clone(&dk);
            let (rk2, hk2, dk2) = (Rc::clone(&rk), Rc::clone(&hk), Rc::clone(&dk));
            return event_row::view(
                s,
                p,
                session,
                &disc,
                &work,
                open,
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
        GroupKind::Normal => {}
    }
    if s.expanded().contains(key) || chrome::is_shutting_in(s.expanded(), key) {
        let plan = Rc::new(GroupPlan::new(
            s,
            session,
            steps,
            Rc::new(crate::timeline::GroupLocs::new(at.to_vec())),
            live,
            extra_after,
            &[],
        ));
        let start_id = s
            .with_transcript(session, |t| t.messages.get(turn.start).map(|m| m.id().to_owned()))
            .flatten();
        let row = draw_group(
            s,
            p,
            session,
            key,
            &plan.heading,
            Some(&plan),
            turn,
            start_id.as_deref(),
            live,
            fade,
        );
        return with_apps(s, p, session, row, steps);
    }
    let heading = Heading::new(
        steps,
        activity::activity_with(steps, s.full_codemode(session)),
    );
    let row = draw_group(s, p, session, key, &heading, None, turn, None, live, fade);
    with_apps(s, p, session, row, steps)
}

// Keep the frames beside the disclosure so folding the steps never unmounts a live app.
fn with_apps<S: TimelineHost>(s: &S, p: &Pal, session: &str, row: El, steps: &[Step]) -> El {
    with_apps_in(row, steps, &|c| {
        s.mcp_apps_enabled(session)
            .then(|| s.render_mcp_apps(p, session, c))
            .flatten()
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn planned_group<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    key: &str,
    plan: &Rc<GroupPlan>,
    messages: &[opencode_kit::model::Message],
    turn: std::ops::Range<usize>,
    live: bool,
    fade: f32,
) -> El {
    let apps = plan
        .deps
        .mcp_apps
        .then(|| {
            crate::timeline::group_hash::steps_from_locs(
                &plan.at,
                &messages[turn.clone()],
                s.full_codemode(session),
            )
        })
        .flatten();
    let start_id = messages.get(turn.start).map(opencode_kit::model::Message::id);
    let row = draw_group(
        s,
        p,
        session,
        key,
        &plan.heading,
        Some(plan),
        turn,
        start_id,
        live,
        fade,
    );
    match apps {
        Some(steps) => with_apps(s, p, session, row, &steps),
        None => row,
    }
}

#[inline(never)]
fn build_group_header(
    p: &Pal,
    key: &str,
    trigger: El,
    open: bool,
    shutting: bool,
    plan: Option<&Rc<GroupPlan>>,
    track_header: &dyn Fn(&str, f32, El) -> (El, El),
) -> (Option<El>, El) {
    if open || shutting {
        let files = plan.is_some_and(|p| p.files);
        let open_thought = plan.is_some_and(|p| p.open_thought);
        let sticky = crate::style::sticky_top();
        let trigger = chrome::apply_open_trigger_chrome(p, trigger, sticky, files, open_thought);
        let (anc, tracked) = with_key(format_args!("{key}/trigger"), |hk| {
            track_header(hk, sticky, trigger)
        });
        (Some(anc), tracked)
    } else {
        // Match the open header's backing before the first rows slide under it.
        // Starting transparent lets them show through the heading mid-fold.
        (None, trigger.fill(p.bg_base))
    }
}

#[inline(never)]
fn wrap_group_root(trigger_anchor: Option<El>, trigger: El) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .children(trigger_anchor)
        .child(trigger)
}

#[inline(never)]
fn finish_group_list(list: El, version: u64) -> El {
    list.virtual_rows_version(version)
        .virtual_overscan(0.5, 0.25)
}

struct OpenGroupStamps {
    media: Option<u64>,
    diagram: Option<(Option<u64>, Option<u64>, u64, u32)>,
    script_file: Option<u64>,
    text: Option<u64>,
}

struct OpenGroupPrep {
    sight: Option<(String, String, Rc<GroupPlan>)>,
    version: u64,
    session: String,
    group_key: String,
    group_marks: Rc<crate::recall::Marks>,
    list_base: El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn prepare_open_group(
    expanded: &crate::disclosure::Disclosures,
    knobs: &rune_knobs::Knobs,
    ends: &crate::jump::Ends,
    session: &str,
    key: &str,
    plan: &Rc<GroupPlan>,
    win: &chrome::GroupTailWindow,
    open: bool,
    script_diffs: bool,
    flatten: bool,
    stamps: OpenGroupStamps,
) -> OpenGroupPrep {
    let keys = &plan.keys[win.skip..win.end];
    let group_marks = ends.recall.marks(session);
    if open && win.rising_tail {
        // Save the rise's first planned key until `on_visible_rows_detail` replaces it with
        // the step actually visible below the sticky header.
        let rise = expanded.opening_tail_until(key).map_or(0, f64::to_bits);
        group_marks.set_tail_group(session, key, win.skip, rise, keys);
    }
    let session_owned = session.to_owned();
    let group_key = key.to_owned();
    let sight = (win.rising_tail && open)
        .then(|| (session_owned.clone(), group_key.clone(), Rc::clone(plan)));
    let flat = script_diffs && !flatten;
    let version = chrome::hash_group_rows_version(
        key,
        keys,
        flat,
        flatten,
        stamps.media,
        stamps.diagram,
        stamps.script_file,
        stamps.text,
    );
    let list_base = chrome::group_rows_list_base(knobs, win.settling_tail);
    OpenGroupPrep {
        sight,
        version,
        session: session_owned,
        group_key,
        group_marks,
        list_base,
    }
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
    start_id: Option<&str>,
    live: bool,
    fade: f32,
) -> El {
    let open = s.expanded().contains(key);
    let shutting = !open && chrome::is_shutting_in(s.expanded(), key);
    let animate = (live || super::label_settle::is_settling(s, key))
        && s.smooth_timeline()
        && !s.reduced_motion();
    let press_key = key.to_owned();
    let press_session = session.to_owned();
    let trigger = chrome::group_trigger_face(p, heading.text(), open, animate).on_press(
        move |s: &mut S, tx: &mut rune::Tx| {
            super::heights::press_group(s, tx, &press_session, &press_key);
        },
    );
    let (trigger_anchor, trigger) =
        build_group_header(p, key, trigger, open, shutting, plan, &|hk, sticky, el| {
            let spring =
                crate::disclosure::springing(s).then(|| crate::disclosure::fold(s.knobs()));
            s.ends()
                .recall
                .marks(session)
                .group_header(hk, sticky, el, p.bg_base, spring)
        });
    let words = match heading {
        Heading::Activity {
            activity,
            script_failed,
        } => activity_words(s, p, session, key, activity, live, *script_failed),
        Heading::Notice(n) => n.words(s, p),
        Heading::Used(l) => used_words(s, p, key, l, live),
    };
    let trigger = chrome::finish_group_trigger(p, trigger, words, open);
    let mut c = wrap_group_root(trigger_anchor, trigger);
    if let Some(plan) = plan.filter(|_| open || shutting) {
        let top = crate::style::sticky_top();
        let script_diffs = s.full_codemode(session);
        let win = chrome::compute_group_tail_window(s.expanded(), key, plan, open);
        let (skip, end) = (win.skip, win.end);
        let count = end - skip;
        // Keep `virtual_rows` only while rising a staged tail (which needs `on_visible_rows_detail`
        // and avoids mounting the withheld prefix mid-rise) or above `VIRTUAL_STEPS`. Small groups
        // switch to plain keyed children on `SettlingTail` too, so withheld rows materialize under
        // its `instant_changes()` + `keep_on_screen` commit rather than jumping on the next frame.
        let use_virtual = win.rising_tail || count > VIRTUAL_STEPS;
        let start_id = start_id.filter(|id| !id.is_empty());
        let list = if use_virtual {
            let flatten = s.flatten_code_mode();
            let stamps = OpenGroupStamps {
                diagram: plan.deps.diagram.then(|| {
                    (
                        s.diagrams().open_id(),
                        crate::diagram::shown_id(),
                        rune_kit::mermaid::web_ready_generation(),
                        crate::genui::diagram_width_for(s, Some(session)).to_bits(),
                    )
                }),
                media: plan.deps.media_stamp(s, session),
                script_file: plan.deps.fallback.then(|| s.script_file_version(session)),
                text: plan.deps.text_stamp(s, session),
            };
            let prep = prepare_open_group(
                s.expanded(),
                s.knobs(),
                s.ends(),
                session,
                key,
                plan,
                &win,
                open,
                script_diffs,
                flatten,
                stamps,
            );
            let (session, p, group_key, group_marks) =
                (prep.session, *p, prep.group_key, prep.group_marks);
            let start_id = start_id.map(str::to_owned);
            let (row_keys, span, items) = (Rc::clone(plan), turn, Rc::clone(plan));
            let list = finish_group_list(
                prep.list_base.virtual_rows_key_with(
                    count,
                    36.0,
                    move |_: &S, j, emit| emit(row_keys.keys[skip + j].as_str()),
                    move |s: &S, j| {
                        crate::style::set_sticky_top(top);
                        let _marks = crate::recall::enter(Rc::clone(&group_marks));
                        let gap = chrome::planned_step_gap(&items, skip, j);
                        let (built, closing, placeholder) = s
                            .with_transcript(&session, |t| {
                                let span =
                                    chrome::resolve_group_span(t, &span, start_id.as_deref())?;
                                chrome::build_planned_step_in_transcript(
                                    s.expanded(),
                                    &t.messages,
                                    &items,
                                    span,
                                    &session,
                                    &group_key,
                                    (skip, count, j),
                                    (top, live, fade, script_diffs),
                                    &|cx, steps, step_fade| {
                                        step_item(
                                            s,
                                            &p,
                                            cx,
                                            &group_key,
                                            &items.keys[skip + j],
                                            steps,
                                            live,
                                            step_fade,
                                            &items.after,
                                            &items.output,
                                        )
                                    },
                                )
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
                ),
                prep.version,
            );
            if let Some((sight_session, sight_group, sight_keys)) = prep.sight {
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
            }
        } else {
            let list_base = chrome::group_rows_list_base(s.knobs(), win.settling_tail);
            if count == 0 {
                list_base
            } else {
                crate::style::set_sticky_top(top);
                let _marks = crate::recall::enter(s.ends().recall.marks(session));
                let knobs = s.knobs();
                let expanded = s.expanded();
                let reduced_motion = s.reduced_motion();
                let rows: Vec<El> = s
                    .with_transcript(session, |t| {
                        let span = chrome::resolve_group_span(t, &turn, start_id)?;
                        let mut rows = Vec::with_capacity(count);
                        for j in 0..count {
                            let gap = chrome::planned_step_gap(plan, skip, j);
                            let row_key = plan.keys[skip + j].as_str();
                            let (built, closing, placeholder) =
                                chrome::build_planned_step_in_transcript(
                                    expanded,
                                    &t.messages,
                                    plan,
                                    span.clone(),
                                    session,
                                    key,
                                    (skip, count, j),
                                    (top, live, fade, script_diffs),
                                    &|cx, steps, step_fade| {
                                        step_item(
                                            s,
                                            p,
                                            cx,
                                            key,
                                            row_key,
                                            steps,
                                            live,
                                            step_fade,
                                            &plan.after,
                                            &plan.output,
                                        )
                                    },
                                )
                                .unwrap_or_else(|| (col(), false, false));
                            rows.push(
                                chrome::group_step_row_wrap(
                                    knobs,
                                    gap,
                                    built,
                                    closing,
                                    placeholder,
                                    reduced_motion,
                                )
                                .key(row_key),
                            );
                        }
                        Some(rows)
                    })
                    .flatten()
                    .unwrap_or_else(|| {
                        (0..count)
                            .map(|j| {
                                let gap = chrome::planned_step_gap(plan, skip, j);
                                chrome::group_step_row_wrap(
                                    knobs,
                                    gap,
                                    col(),
                                    false,
                                    false,
                                    reduced_motion,
                                )
                                .key(plan.keys[skip + j].as_str())
                            })
                            .collect()
                    });
                list_base.children(rows)
            }
        };
        let collapse = crate::disclosure::collapse_group::<S>(key.to_owned());
        let rail = if open && !win.rising_tail && !win.settling_tail {
            crate::style::growing_rail(p, win.rail_top, win.rail_bottom, collapse)
        } else {
            crate::style::nested_rail(p, win.rail_top, win.rail_bottom, collapse)
        };
        c = c.child(chrome::group_steps_shell(s.knobs(), list, rail, &win, open));
    }
    c
}

/// Keyed selector path to step `step` inside tool group `group` (`steps-box -> tail-clip -> steps -> rows`).
pub fn group_step_path(group: &str, step: &str) -> String {
    format!("{group}/steps-box/tail-clip/steps/rows/{step}")
}

/// A step that is work running on, in an opened group: a background shell reporting back
/// (`ContextGroup`'s `WorkRun`). Subagents never join a group.
pub(super) fn is_work(st: &Step) -> bool {
    matches!(st, Step::Notice(n) if events::notice_event(n).is_some())
}

/// Borrowed notice id for a work step (empty when `st` is not `Step::Notice`).
#[inline]
pub(super) fn work_notice_id<'a>(st: &'a Step<'_>) -> &'a str {
    match st {
        Step::Notice(n) => n.id.as_str(),
        _ => "",
    }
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
        return format!("{key}:events:work-{}", work_notice_id(first));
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
        st if is_work(st) => format!("work-{}", work_notice_id(st)),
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
    after_ids: &HashSet<&str>,
    output_after: &std::collections::HashMap<String, crate::tools::script::ScriptOutputMeta<&str>>,
) -> f32 {
    let cx = crate::tools::Ctx {
        session,
        live,
        sticky: 0.0,
    };
    step_foot_in(
        steps,
        !output_after.is_empty(),
        &|k| output_after.contains_key(k),
        &|id, c| crate::tools::shows_body_with(s, cx, c, after_ids.contains(id)),
    )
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
    after_ids: &HashSet<String>,
    output_after: &std::collections::HashMap<String, crate::tools::script::ScriptOutputMeta>,
) -> El {
    step_item_in(
        group,
        row_key,
        steps,
        cx.sticky,
        live,
        fade,
        after_ids,
        &StepItemHooks {
            work: &|evs, key, hold| {
                let open = s.expanded().contains(&key);
                event_row::grouped_view(
                    s,
                    p,
                    cx.session,
                    &key,
                    evs,
                    open,
                    crate::disclosure::set::<S>(key.clone(), false, hold.clone()),
                    crate::disclosure::collapse::<S>(key.clone(), false, hold),
                )
            },
            thought: &|rkey, sticky| {
                thoughts_in_row(s, p, steps, &[], live, false, fade, sticky, Some(rkey))
            },
            notice: &|n| crate::turn_errors::grouped_notice(s, p, n),
            text: &|k, b, step_fade| {
                crate::timeline::parts::markdown_view_find_in(
                    s, p, cx.session, k, b, step_fade, false, None, None,
                )
            },
            reads: &|calls| crate::tools::cached_reads(s, p, cx, calls, STEP_INSET),
            files: &|| file_runs_owned(s, p, cx, steps, output_after),
            skills: &|calls| {
                crate::tools::cached(s, p, cx, calls, || {
                    crate::tools::skill_group(s, p, cx, calls)
                })
            },
            tool: &|c, after_changes| crate::tools::view_in(s, p, cx, c, after_changes, STEP_INSET),
        },
    )
}
