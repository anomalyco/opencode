//! How a turn's blocks draw (`timeline-next/tools/context-group.tsx`, `assistant-content.tsx`):
//! an activity group, the one thought a group of thoughts alone reads as, an events row, a row
//! of thoughts, and calls on their own row.

use rune::{El, col, el, row};

use super::labels::{activity_words, used_words};
use super::{Calls, Loc, Step, call, file_like, file_tool, grouped_read, label, named_skill, script_change, source_call_id};
use crate::TimelineHost;
use crate::activity::{event_row, events, label as activity};
use crate::detail::Category;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{HOVER_FADE, ThoughtPart, arrow, reasoning_in_row};

/// Between an open group's label and its first step, and between items inside an open group:
/// 16 from text to text (`--tool-content-gap: var(--timeline-gap-s)`,
/// `context-tool-group-list { gap: var(--timeline-gap-s) }`, `timeline-next.css:416,426-427,475-486`,
/// `opencode#67760`).
const GROUP_GAP: f32 = crate::timeline::rhythm::S;
/// Between a script and its own file changes inside an open group: 16 (`--timeline-gap-s`).
const SCRIPT_CHANGE_GAP: f32 = crate::timeline::rhythm::S;
/// A 28 pt trigger's empty vertical overhang on each side of its 16 pt line
/// (`timeline-next.css:402` uses `padding-block: 6px; margin-block: -6px`; Rune keeps the 28 pt
/// box and subtracts each row's overhang from the gap between rows).
const TRIGGER_INSET: f32 = 6.0;
/// Solid room below an open group's 28 pt trigger to where its first item's visible content (and
/// any stuck file header) starts: `GROUP_GAP` less the trigger's 6 pt bottom overhang
/// (`timeline-next.css:487-494`, `16 + 6 + 20 = 42` total below `sticky_top`).
const HEADER_PAD: f32 = GROUP_GAP - TRIGGER_INSET;
/// Conservative minimum vertical stride of one planned row inside an open group: a 28 pt trigger
/// plus its 4 pt inter-row gap (`GROUP_GAP - 2 * TRIGGER_INSET`, 16 pt text-to-text). Used both
/// for the pinned-end tall-open tail glide and as the collapse sweep fallback.
const ROW_MIN_H: f32 = 28.0 + (GROUP_GAP - 2.0 * TRIGGER_INSET);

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
        let foot = thought_foot(s, steps);
        return thoughts_in_row(s, p, steps, live, false, fade, crate::style::sticky_top(), Some(key)).pb((TRIGGER_INSET - foot).max(0.0));
    }
    let work = activity::work_events(steps);
    let work_only = !work.is_empty() && steps.iter().all(is_work);
    if work_only {
        // Work alone folds by its events key, while its timeline row and scroll hold live on `key`.
        let disclosure = group_disclosure_key(key, steps);
        let hint = run_events(steps).iter().filter(|e| e.title.is_some()).count() as f32 * ROW_MIN_H;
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
    let open = s.expanded().contains(key);
    // Shutting, the steps stay mounted below a header that has already folded to 28 pt, and the
    // row's clip folds them away; the rail stops taking presses so a click mid-fold never
    // re-opens the group (#460).
    let shutting = !open && crate::disclosure::is_shutting(s, key);
    let named = activity::activity_with_work(steps, &work, s.full_codemode(session));
    let words_text = named.as_ref().map_or_else(|| label(steps).text(), activity::Activity::text);
    // Keep the trigger bounded by the timeline width so long multi-tool group labels truncate
    // instead of overflowing (`packages/session-ui/src/components/message-part.css:1431-1434`, `opencode#66821`).
    let mut trigger = row()
        .key("trigger")
        .role("button")
        .label(words_text)
        .expanded(open)
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .gap(4.0)
        .center_y()
        .animate_layout()
        .animated_changes()
        .motion(opencode_ui::roll::SLIDE)
        .radius(4.0)
        .focus_default(p)
        .hover_group_focus()
        // The arrow fades in under the pointer (`collapsible.css:26-29`).
        .hover_motion(HOVER_FADE, HOVER_FADE)
        .on_press_tx({
            let (hint, rows) = group_size_hint(steps);
            crate::disclosure::toggle_group_rows::<S>(key.to_owned(), hint, rows)
        });
    // A card of files or an expanded thought in the group holds headers that stick under this one
    // (Desktop's `--sticky-accordion-top`, `message-part.css:1330-1332`, `opencode#65246`).
    let files = steps.iter().any(|st| file_tool(st) || matches!(st, Step::Change { file, .. } if crate::tools::script::is_card(file)));
    let open_thought = (open || shutting) && has_open_thought(s, steps);
    if open || shutting {
        trigger = trigger.fill(p.bg_base).sticky_top(crate::style::sticky_top());
        trigger = if files || open_thought {
            // A solid strip under the label, which a stuck file or thought header meets; the soft
            // edge would wash over that header. Without files, stop at a nested thought trigger's
            // top edge (`TRIGGER_INSET` higher than a bordered card) so its focus ring clears.
            let pad_h = if files { HEADER_PAD } else { (HEADER_PAD - TRIGGER_INSET).max(0.0) };
            trigger.child(el().key("pad").pin(Some(0.0), Some(28.0), Some(0.0), None).h(pad_h).fill(p.bg_base))
        } else {
            // Steps scroll under it and soften into its fill rather than meeting a hard edge, and
            // shutting from there they slide away under it.
            trigger.stuck_shadow(rune::Shadow { y: 10.0, blur: 20.0, color: p.bg_base, ..Default::default() })
        };
    }
    trigger = match named {
        Some(a) => trigger.child(activity_words(s, p, session, key, &a, live)),
        None => trigger.child(used_words(s, p, key, &label(steps), live)),
    };
    // The arrow shows while the pointer is over the label, and always while open.
    let a = el().key("arrow").w(16.0).h(24.0).ml(2.0).center().child(arrow(p, open));
    trigger = trigger.child(if open || crate::style::hover_none() { a } else { a.group_opacity(0.0, 1.0) });
    let mut c = col().w_full().min_w(0.0).child(trigger);
    if open || shutting {
        // A file header in the steps sticks under the label and the gap under it.
        let top = crate::style::sticky_top();
        // The steps stack as growth rows on the fold's spring, so a step folding open or shut
        // in the middle slides the ones under it rather than moving them at once (t1484).
        // They're virtual rows: an open group of a thousand calls builds the ones in view, each
        // found again from the transcript by its place (`Loc`), never the whole turn's fold.
        let fold = crate::disclosure::fold(s.knobs());
        let edge = rune::StreamEdge { word_fade: 0.0, ..rune::edge::FEATHER };
        let all_items = plan(steps);
        let tail_skip = s.expanded().opening_tail_skip(key);
        let rising_tail = tail_skip.is_some();
        let skip = tail_skip.map_or(0, |n| n.min(all_items.len().saturating_sub(1)));
        let items = std::rc::Rc::new(if skip > 0 { all_items[skip..].to_vec() } else { all_items });
        let flat = s.full_codemode(session) && !s.flatten_code_mode();
        let placement = super::script_output_for_steps(steps, flat);
        let mut after_refs: std::collections::HashSet<&str> = placement.after_changes.clone();
        after_refs.extend(extra_after.iter().copied());
        let edges: Vec<(f32, f32)> = items
            .iter()
            .map(|&(i, n)| {
                let slice = &steps[i..i + n];
                (step_head(slice), step_foot(s, session, live, slice, &after_refs, &placement.output_after))
            })
            .collect();
        let first_head = edges.first().map_or(TRIGGER_INSET, |&(h, _)| h);
        let last_foot = edges.last().map_or(TRIGGER_INSET, |&(_, f)| f);
        let top_gap = (GROUP_GAP - TRIGGER_INSET - first_head).max(0.0);
        let row_gaps: std::rc::Rc<Vec<f32>> = std::rc::Rc::new(
            items
                .iter()
                .enumerate()
                .map(|(j, _)| {
                    if j == 0 {
                        return 0.0;
                    }
                    (GROUP_GAP - edges[j - 1].1 - edges[j].0).max(0.0)
                })
                .collect(),
        );
        let pb = (TRIGGER_INSET - last_foot).max(0.0);
        let rail_top = top_gap + first_head;
        let rail_bottom = pb + last_foot;
        let after_ids: std::rc::Rc<std::collections::HashSet<String>> = std::rc::Rc::new(
            after_refs.into_iter().map(str::to_owned).collect(),
        );
        let output_after: std::rc::Rc<std::collections::HashMap<String, (String, String)>> = std::rc::Rc::new(
            placement.output_after.into_iter().map(|(k, (sid, text))| (k, (sid.to_owned(), text))).collect(),
        );
        let keys: std::rc::Rc<Vec<String>> = std::rc::Rc::new(items.iter().map(|&(i, _)| item_key(steps, at, i)).collect());
        if skip > 0
            && let Some(first_key) = keys.first()
        {
            s.ends().recall.marks(session).set_tail_anchor(key, first_key);
        }
        let at: std::rc::Rc<[Loc]> = at.into();
        let flatten = s.flatten_code_mode();
        let has_md_media = steps.iter().any(|st| matches!(st, Step::Text { body } if body.contains("![")));
        let has_diagram = steps.iter().any(|st| matches!(st, Step::Text { body } | Step::Thought { body, .. } if body.contains("mermaid")));
        let media_ver = has_md_media.then(|| (s.media_store().markdown.version(), s.media_store().viewing.as_ref().map(|v| v.id.as_str())));
        let diagram_ver = has_diagram.then(crate::diagram::shown_id);
        let version = (key, &*keys, flat, flatten, media_ver, diagram_ver);
        let (count, session, p, group_key) = (items.len(), session.to_owned(), *p, key.to_owned());
        let (row_keys, span, step_keys) = (keys.clone(), turn, keys.clone());
        let list = col().key("rows").w_full().transition(rune::Transition::none()).growth(rune::GrowthSpec { spring: fold, edge })
            .virtual_rows(count, 36.0, move |_: &S, j| row_keys[j].clone().into(), move |s: &S, j| {
                // Rows build after the group's row returns, maybe beside another timeline's.
                crate::style::set_sticky_top(top);
                let (i, n) = items[j];
                let (built, closing) = s.with_transcript(&session, |t| {
                    let messages = t.messages.get(span.clone())?;
                    let steps: Vec<Step> = at.get(i..i + n)?.iter().map(|l| l.step(messages, flat)).collect::<Option<_>>()?;
                    let cx = crate::tools::Ctx { session: &session, live, sticky: top + 28.0 + HEADER_PAD };
                    let step_fade = if matches!(steps.first(), Some(Step::Text { .. })) {
                        let text_live = live
                            && j + 1 == count
                            && at.get(i).and_then(|l| match messages.get(l.entry as usize) {
                                Some(opencode_kit::model::Message::Assistant(a)) => Some((l.part as usize, a)),
                                _ => None,
                            }).is_some_and(|(pi, a)| a.completed.is_none() && pi + 1 == a.parts.len());
                        if text_live { fade } else { 0.0 }
                    } else {
                        fade
                    };
                    Some((step_item(s, &p, cx, &group_key, &step_keys[j], &steps, live, step_fade, &after_ids, &output_after), closing_step(s, &group_key, &steps, &output_after)))
                }).flatten().unwrap_or_else(|| (col(), false));
                // The gap is the row's own, so the list holds rows alone. Each step is the
                // innermost owner of the row it opens, so it feathers its own moving edge, and
                // one folding shut clips at once so its own height drop springs it.
                let feather = s.knobs().get(&crate::disclosure::FOLD_FEATHER);
                let row = col().w_full().pt(row_gaps[j]).child(built).fold_glide(crate::disclosure::fold(s.knobs())).fold_feather(feather);
                if closing { row.clip_soft(0.0) } else { row }
            })
            .virtual_rows_version(version)
            .virtual_overscan(0.5, 0.25);
        // The rail only collapses open groups: while shutting it stays a plain line, so a click
        // mid-fold never re-opens the group (`nested-rail.ts`, #460).
        let rail = if open {
            crate::style::nested_rail(&p, rail_top, rail_bottom, crate::disclosure::collapse_group::<S>(key.to_owned()))
        } else {
            let line = p.border.alpha(p.border.a * 0.5);
            el().key("rail").pin(Some(2.0), Some(rail_top), None, Some(rail_bottom)).w(1.0).fill(line)
        };
        let list = col().key("steps").w_full().pt(top_gap).pb(pb).pl(14.0).transition(rune::Transition::none()).child(rail).child(list);
        // While rising open at the pinned end, anchor the step list to the row's moving bottom so
        // items stay stationary in place while the rising header and clip uncover them from the
        // bottom up.
        let list = if rising_tail { list.ride_bottom(f32::NEG_INFINITY) } else { list };
        // Shutting, the steps stay laid out below a row that is only the header, and the row's
        // clip folds them away as its height springs down to it. The box keeps the steps' path
        // the same either way, so they never remount on a press.
        let held = col().key("steps-box").w_full().transition(rune::Transition::none());
        let held = if rising_tail {
            held.clip_fade_linear(0.0, s.knobs().get(&crate::disclosure::FOLD_FEATHER), 0.0, 0.0)
        } else {
            held
        };
        c = c.child(if open { held } else { held.h(0.0) }.child(list));
    }
    c
}

/// A step that is work running on, in an opened group: a background shell reporting back
/// (`ContextGroup`'s `WorkRun`). Subagents never join a group.
fn is_work(st: &Step) -> bool {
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
        steps[i..].iter().take_while(|st| f(st) && source_call_id(st) == src).count()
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

/// Conservative lower bound on an open group's body height and planned row count, computed
/// without allocating by walking the same runs as [`plan`].
fn group_size_hint(steps: &[Step]) -> (f32, usize) {
    let mut h = 0.0;
    let mut rows = 0;
    let mut i = 0;
    while i < steps.len() {
        let n = next_run(steps, i);
        rows += 1;
        if file_like(&steps[i]) {
            let changes = steps[i..i + n].iter().filter(|st| script_change(st)).count();
            h += (changes + usize::from(changes < n)) as f32 * ROW_MIN_H;
        } else {
            h += ROW_MIN_H;
        }
        i += n;
    }
    (h, rows)
}

/// An open group's rows: each the step at its first index and how many steps it draws (plain
/// reads, file edits, named skills and work running on in a row share one).
fn plan(steps: &[Step]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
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
fn item_key(steps: &[Step], at: &[Loc], i: usize) -> String {
    match &steps[i] {
        st if is_work(st) => work_key(st),
        Step::Thought { msg, index, .. } => format!("r-{msg}-{index}"),
        Step::Notice(n) => format!("notice-{}", n.id),
        Step::Text { .. } => match at.get(i) {
            Some(l) => format!("text-{}-{}", l.entry, l.part),
            None => format!("text-{i}"),
        },
        st if grouped_read(st) => format!("reads-{}", st.tool_ref().map_or("", |t| t.id)),
        st if file_like(st) => format!("files-{}", file_key(st)),
        st if named_skill(st) => format!("skills-{}", st.tool_ref().map_or("", |t| t.id)),
        st if st.tool_ref().is_some() => format!("step-{}", st.tool_ref().map_or("", |t| t.id)),
        Step::Change { .. } => format!("files-{}", file_key(&steps[i])),
        _ => format!("step-{i}"),
    }
}

/// A run of work's key: its first report's.
fn work_key(st: &Step) -> String {
    match st {
        Step::Notice(n) => format!("work-{}", n.id),
        _ => String::from("work-"),
    }
}

/// Events in a run of work (`ContextGroup`'s `items`): shells reporting back, in order.
fn run_events(steps: &[Step]) -> Vec<events::Event> {
    steps.iter().filter_map(activity::step_event).collect()
}

/// Whether a `file_like` step draws a bordered file card (0 pt overhang) rather than a 28 pt
/// pending trigger (6 pt overhang). Every script `Step::Change` (both diff accordions and 32 pt
/// bordered `counts_row` cards, `timeline-next.css:54-65`) is a bordered card.
fn file_step_is_card(st: &Step) -> bool {
    match st {
        Step::Change { .. } => true,
        st if st.tool_ref().is_some() => call(st).is_some_and(|c| crate::tools::file_draws_card(&c)),
        _ => false,
    }
}

/// Whether a run of `file_like` steps starts with a bordered card (0 pt top overhang).
pub fn file_run_head_is_card(steps: &[Step]) -> bool {
    let Some(first) = steps.first() else { return false };
    if script_change(first) {
        file_step_is_card(first)
    } else {
        steps.iter().take_while(|st| !script_change(st)).any(file_step_is_card)
    }
}

/// Whether a run of `file_like` steps ends with a bordered card or a flat `Output` row (0 pt
/// trigger bottom overhang).
fn file_run_foot_is_flush(steps: &[Step], output_after: &std::collections::HashMap<String, (&str, String)>) -> bool {
    let Some(last) = steps.last() else { return false };
    if let Step::Change { msg, script, index, .. } = last
        && output_after.get(&crate::tools::script::change_id(msg, script, *index)).is_some_and(|(_, t)| !t.is_empty())
    {
        return true;
    }
    if script_change(last) {
        file_step_is_card(last)
    } else {
        steps.iter().rev().take_while(|st| !script_change(st)).any(file_step_is_card)
    }
}

/// Whether a thought run is expanded with non-empty text (and thus shows its body and pins its
/// sticky header).
fn thought_is_open<S: TimelineHost>(s: &S, steps: &[Step]) -> bool {
    let Some(Step::Thought { msg, index, .. }) = steps.first() else { return false };
    let has_details = steps.iter().any(|st| matches!(st, Step::Thought { body, .. } if !body.trim().is_empty()));
    let key = format!("r-{msg}-{index}");
    // Shutting, it still holds its open padding until the fold lands, so nothing under it jumps
    // 400 ms before it moves.
    has_details && (crate::disclosure::is_open(s, &key, s.timeline_detail().expanded(Category::Thinking)) || crate::disclosure::is_shutting(s, &key))
}

/// Whether any run of thoughts in `steps` is expanded with non-empty text.
fn has_open_thought<S: TimelineHost>(s: &S, steps: &[Step]) -> bool {
    let mut i = 0;
    while i < steps.len() {
        if matches!(steps[i], Step::Thought { .. }) {
            let n = steps[i..].iter().take_while(|st| matches!(st, Step::Thought { .. })).count();
            if thought_is_open(s, &steps[i..i + n]) {
                return true;
            }
            i += n;
        } else {
            i += 1;
        }
    }
    false
}

/// Visual bottom overhang of a thought row (`TRIGGER_INSET` while shut, prose bottom half-leading
/// while open).
fn thought_foot<S: TimelineHost>(s: &S, steps: &[Step]) -> f32 {
    let Some(Step::Thought { msg, index, .. }) = steps.first() else { return TRIGGER_INSET };
    let has_details = steps.iter().any(|st| matches!(st, Step::Thought { body, .. } if !body.trim().is_empty()));
    let key = format!("r-{msg}-{index}");
    let open = has_details && crate::disclosure::is_open(s, &key, s.timeline_detail().expanded(Category::Thinking));
    if open { crate::timeline::rhythm::prose_insets().1 } else { TRIGGER_INSET }
}

/// How far inside its box an open group's row visually starts (`TRIGGER_INSET` for a 28 pt
/// trigger, `0.0` for a bordered file card, top half-leading for commentary prose).
fn step_head(steps: &[Step]) -> f32 {
    let Some(first) = steps.first() else { return TRIGGER_INSET };
    match first {
        st if is_work(st) => TRIGGER_INSET,
        Step::Thought { .. } => TRIGGER_INSET,
        Step::Notice(_) => 0.0,
        Step::Text { body } => crate::timeline::rhythm::prose_top_inset(body),
        st if grouped_read(st) || named_skill(st) => TRIGGER_INSET,
        _ if file_like(first) => if file_run_head_is_card(steps) { 0.0 } else { TRIGGER_INSET },
        st if st.tool_ref().is_some() => TRIGGER_INSET,
        Step::Change { .. } => if file_step_is_card(first) { 0.0 } else { TRIGGER_INSET },
        _ => TRIGGER_INSET,
    }
}

/// How far inside its box an open group's row visually ends (`TRIGGER_INSET` for a closed 28 pt
/// trigger; `0.0` for a card, flat/open execute, or open tool body; bottom half-leading for open
/// thought or commentary prose).
fn step_foot<S: TimelineHost>(
    s: &S,
    session: &str,
    live: bool,
    steps: &[Step],
    after_ids: &std::collections::HashSet<&str>,
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> f32 {
    let Some(first) = steps.first() else { return TRIGGER_INSET };
    match first {
        st if is_work(st) => TRIGGER_INSET,
        Step::Thought { .. } => thought_foot(s, steps),
        Step::Notice(_) => 0.0,
        Step::Text { body } => crate::timeline::rhythm::prose_bottom_trim(body),
        st if grouped_read(st) || named_skill(st) => TRIGGER_INSET,
        _ if file_like(first) => if file_run_foot_is_flush(steps, output_after) { 0.0 } else { TRIGGER_INSET },
        st if st.tool_ref().is_some() => {
            let id = st.tool_ref().map_or("", |t| t.id);
            let cx = crate::tools::Ctx { session, live, sticky: 0.0 };
            if call(st).is_some_and(|c| crate::tools::shows_body_with(s, cx, &c, after_ids.contains(id))) { 0.0 } else { TRIGGER_INSET }
        }
        Step::Change { .. } => if file_run_foot_is_flush(steps, output_after) { 0.0 } else { TRIGGER_INSET },
        _ => TRIGGER_INSET,
    }
}

/// Visual bottom overhang of a standalone `Block::Calls` row (`rhythm` expects `TRIGGER_INSET`).
fn calls_foot<S: TimelineHost>(
    s: &S,
    session: &str,
    live: bool,
    kind: Calls,
    steps: &[Step],
    after_changes: bool,
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> f32 {
    match kind {
        Calls::Reads => TRIGGER_INSET,
        Calls::Files => if file_run_foot_is_flush(steps, output_after) { 0.0 } else { TRIGGER_INSET },
        Calls::One => {
            let Some(first) = steps.first() else { return TRIGGER_INSET };
            let has_images = first.tool_ref().is_some_and(|t| !t.files.is_empty());
            if has_images {
                return 0.0;
            }
            let cx = crate::tools::Ctx { session, live, sticky: 0.0 };
            if call(first).is_some_and(|c| crate::tools::shows_body_with(s, cx, &c, after_changes)) { 0.0 } else { TRIGGER_INSET }
        }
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
    let Some(first) = steps.first() else { return col() };
    match first {
        st if is_work(st) => {
            let key = format!("{group}:events:{}", work_key(st));
            let hold = format!("work-{key}");
            let open = s.expanded().contains(&key);
            col().key(hold.clone()).w_full().child(event_row::view(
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
        Step::Thought { msg, index, .. } => {
            let rkey = format!("r-{msg}-{index}");
            thoughts_in_row(s, p, steps, live, false, fade, (cx.sticky - TRIGGER_INSET).max(0.0), Some(&rkey))
        }
        // No vertical padding on grouped notices (`timeline-next/row.tsx:1066`, `opencode#67760`).
        Step::Notice(n) => col().key(format!("notice-{}", n.id)).w_full().child(crate::turn_errors::notice(s, p, n, crate::compaction::Run::default())),
        // Commentary is keyed by its place among the group's steps, as it has no id.
        Step::Text { body } => col().w_full().child(crate::timeline::markdown_view_find(
            s,
            p,
            &format!("{group}:{row_key}"),
            body,
            if live { fade } else { 0.0 },
            false,
            None,
            None,
        )),
        st if grouped_read(st) => {
            let calls: Vec<crate::tools::Call> = steps.iter().filter_map(call).collect();
            col().key(format!("reads-{}", calls[0].id)).w_full().child(crate::tools::cached(s, p, cx, &calls, || crate::tools::read_group(s, p, cx, &calls)))
        }
        st if file_like(st) => file_runs_owned(s, p, cx, steps, output_after),
        st if named_skill(st) => {
            let calls: Vec<crate::tools::Call> = steps.iter().filter_map(call).collect();
            col().key(format!("skills-{}", calls[0].id)).w_full().child(crate::tools::cached(s, p, cx, &calls, || crate::tools::skill_group(s, p, cx, &calls)))
        }
        st if st.tool_ref().is_some() => {
            let Some(t) = st.tool_ref() else { return col() };
            let c = crate::tools::Call { id: t.id, name: t.name, status: t.status, input: t.input, metadata: t.metadata };
            let after_changes = after_ids.contains(t.id);
            col().key(format!("step-{}", t.id)).w_full().child(crate::tools::view_with(s, p, cx, &c, after_changes))
        }
        Step::Change { .. } => file_runs_owned(s, p, cx, steps, output_after),
        _ => col(),
    }
}

/// Whether `steps` is folding shut: thought (`r-`), work (`:events:`), tool, `/output`, or `-error`.
fn closing_step<S: TimelineHost>(s: &S, group: &str, steps: &[Step], output_after: &std::collections::HashMap<String, (String, String)>) -> bool {
    let tool = |id: &str| {
        let b = crate::tools::key(id);
        crate::disclosure::is_shutting(s, &b) || crate::disclosure::is_shutting(s, &format!("{b}/output")) || crate::disclosure::is_shutting(s, &format!("{b}-error"))
    };
    match steps.first() {
        Some(Step::Thought { msg, index, .. }) => crate::disclosure::is_shutting(s, &format!("r-{msg}-{index}")),
        Some(st) if is_work(st) => crate::disclosure::is_shutting(s, &format!("{group}:events:{}", work_key(st))),
        Some(st) if file_like(st) || matches!(st, Step::Change { .. }) => steps.iter().any(|st| match st {
            Step::Change { msg, script, index, .. } => output_after.get(&crate::tools::script::change_id(msg, script, *index)).is_some_and(|(e, _)| tool(e)),
            _ => st.tool_ref().is_some_and(|t| tool(t.id) || output_after.get(t.id).is_some_and(|(e, _)| tool(e))),
        }),
        Some(st) => st.tool_ref().is_some_and(|t| tool(t.id)),
        None => false,
    }
}

/// Whether the model hasn't finished one of the thoughts in `steps`.
fn unfinished(steps: &[Step]) -> bool {
    steps.iter().any(|st| matches!(st, Step::Thought { took_ms: None, .. }))
}

/// Thoughts one after another (`ThoughtRow`, anomalyco/opencode#66349): "Thought" and how long
/// they took together, opening to each in turn; one thought is the same row. Untouched, it opens
/// wherever Timeline detail expands thinking, live and settled alike. It reads Thinking while the
/// model is writing one of them (`live`, the turn runs), or while the row stands at the end of a
/// running turn (`thinking`: `TimelineRow.Thinking`). Its first thought's key holds it open or
/// shut (`row.tsx`: `group.refs[0].partID`), in a group and on its own row alike.
pub fn thoughts<S: TimelineHost>(s: &S, p: &Pal, steps: &[Step], live: bool, thinking: bool, fade: f32) -> El {
    thoughts_in_row(s, p, steps, live, thinking, fade, crate::style::sticky_top(), None)
}

#[allow(clippy::too_many_arguments)]
fn thoughts_in_row<S: TimelineHost>(s: &S, p: &Pal, steps: &[Step], live: bool, thinking: bool, fade: f32, sticky: f32, row_key: Option<&str>) -> El {
    let Some(Step::Thought { msg, index, .. }) = steps.first() else { return col() };
    let key = format!("r-{msg}-{index}");
    let thinking = thinking || (live && unfinished(steps));
    let parts: Vec<ThoughtPart> = steps
        .iter()
        .filter_map(|st| match st {
            Step::Thought { body, took_ms, .. } => Some(ThoughtPart { body, streaming: live && took_ms.is_none() }),
            _ => None,
        })
        .collect();
    // What they took together, added up before it's rounded (`thought.tsx:24-31`); sub-second
    // runs (`< 1000 ms`) omit a `"0s"` subtitle.
    let took: Option<i64> = steps
        .iter()
        .map(|st| match st {
            Step::Thought { took_ms, .. } => *took_ms,
            _ => None,
        })
        .sum();
    let secs = took.filter(|&ms| !thinking && ms >= 1000).map(|ms| (ms as f64 / 1000.0).round() as i64);
    let open = crate::disclosure::is_open(s, &key, s.timeline_detail().expanded(Category::Thinking));
    reasoning_in_row::<S>(s, p, &key, row_key, &parts, secs, thinking, open, fade, sticky).key(key)
}

/// An events row on its own (`TimelineEventRow`), keyed `key`: subagents and background shells
/// launched together, or reporting back one after another.
pub fn events<S: TimelineHost>(s: &S, p: &Pal, session: &str, key: &str, steps: &[Step]) -> El {
    let open = s.expanded().contains(key);
    let list: Vec<events::Event> = steps.iter().filter_map(activity::step_event).collect();
    let hint = list.iter().filter(|e| e.title.is_some()).count() as f32 * ROW_MIN_H;
    event_row::view(
        s,
        p,
        session,
        key,
        &list,
        open,
        crate::disclosure::toggle_group_with::<S>(key.to_owned(), hint),
        crate::disclosure::collapse_group::<S>(key.to_owned()),
    )
}

/// Renders a non-text [`super::Block`] at `block` inside `blocks` with cross-block script output
/// placement (`opencode#66509`).
#[allow(clippy::too_many_arguments)]
pub fn block_row<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    blocks: &[super::Block<'_>],
    block: usize,
    turn: std::ops::Range<usize>,
    live: bool,
    fade: f32,
    pt: f32,
    flat: bool,
) -> El {
    let placement = super::script_output_for_blocks(blocks, flat);
    match blocks.get(block) {
        Some(super::Block::Group { key, steps, at }) => group(s, p, session, key, steps, at, turn, live, fade, &placement.after_changes).pt(pt),
        Some(super::Block::Events { key, steps, .. }) => events(s, p, session, key, steps).pt(pt),
        Some(super::Block::Subagent { step, .. }) => subagent(s, p, session, step).pt(pt),
        Some(super::Block::Question { id, status, input, metadata, .. }) => crate::question_row::view(s, p, session, id, status, input, metadata).pt(pt),
        Some(super::Block::Thought { steps, live: thinking, .. }) => thought_row(s, p, steps, live, *thinking, fade, pt),
        Some(super::Block::Calls { kind, steps, .. }) => {
            let after = *kind == Calls::One
                && steps.first().and_then(Step::tool_ref).is_some_and(|t| placement.after_changes.contains(t.id));
            calls_row(s, p, session, *kind, steps, live, after, &placement.output_after, pt)
        }
        _ => col(),
    }
}

/// Standalone thought block with its bottom overhang trim applied (`Block::Thought`).
pub fn thought_row<S: TimelineHost>(s: &S, p: &Pal, steps: &[Step], live: bool, thinking: bool, fade: f32, pt: f32) -> El {
    let foot = thought_foot(s, steps);
    thoughts(s, p, steps, live, live && thinking, fade).pt(pt).pb((TRIGGER_INSET - foot).max(0.0))
}

/// Standalone calls block with its bottom overhang trim applied (`Block::Calls`).
#[allow(clippy::too_many_arguments)]
pub fn calls_row<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    kind: Calls,
    steps: &[Step],
    live: bool,
    after_changes: bool,
    output_after: &std::collections::HashMap<String, (&str, String)>,
    pt: f32,
) -> El {
    let foot = calls_foot(s, session, live, kind, steps, after_changes, output_after);
    calls(s, p, session, kind, steps, live, after_changes, output_after).pt(pt).pb((TRIGGER_INSET - foot).max(0.0))
}

/// Calls on their own row (`AssistantContent`, `SessionReadToolGroup`, `FileGroup`), drawn as
/// they draw in a group: one call, plain reads sharing a line, or edits sharing a file card.
#[allow(clippy::too_many_arguments)]
pub fn calls<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    kind: Calls,
    steps: &[Step],
    live: bool,
    after_changes: bool,
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> El {
    let cx = crate::tools::Ctx { session, live, sticky: crate::style::sticky_top() };
    if kind == Calls::Files {
        return file_runs(s, p, cx, steps, output_after);
    }
    let calls: Vec<crate::tools::Call> = steps.iter().filter_map(call).collect();
    let Some(first) = calls.first() else { return col() };
    match kind {
        Calls::Reads => col().key(format!("reads-{}", first.id)).w_full().child(crate::tools::cached(s, p, cx, &calls, || crate::tools::read_group(s, p, cx, &calls))),
        Calls::Files => col(),
        Calls::One => {
            let files = steps[0].tool_ref().map_or(&[][..], |t| t.files);
            col().key(format!("step-{}", first.id)).w_full().child(crate::tools::view_with(s, p, cx, first, after_changes))
                .children(crate::images::gallery(s, p, &format!("step-images-{}", first.id), files, false, 0.0, None).map(|g| g.pt(SCRIPT_CHANGE_GAP)))
        }
    }
}

/// A subagent's event on its row (`timeline-subagent`): nothing while its call is still being
/// written.
pub fn subagent<S: TimelineHost>(s: &S, p: &Pal, session: &str, step: &Step) -> El {
    activity::step_event(step).map_or_else(col, |e| event_row::subagent(s, p, session, &e))
}

/// What keys a row of files: its first call's id, or its first change's.
fn file_key(st: &Step) -> String {
    match st {
        Step::Change { msg, script, index, .. } => crate::tools::script::change_id(msg, script, *index),
        st if st.tool_ref().is_some() => st.tool_ref().map_or_else(String::new, |t| t.id.to_owned()),
        _ => String::new(),
    }
}

/// Edits and a script's changes in one row, as runs in the order they happened
/// (`session-ui/src/tools/file-runs.ts`'s `fileRuns`, `FileChangeRuns`): calls one after another
/// share one card of files, and each script's changes follow as its own cards
/// ([`crate::tools::script::changes`]).
fn file_runs_owned<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: crate::tools::Ctx,
    steps: &[Step],
    output_after: &std::collections::HashMap<String, (String, String)>,
) -> El {
    let borrowed: std::collections::HashMap<String, (&str, String)> =
        output_after.iter().map(|(k, (sid, txt))| (k.clone(), (sid.as_str(), txt.clone()))).collect();
    file_runs(s, p, cx, steps, &borrowed)
}

fn file_runs<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: crate::tools::Ctx,
    steps: &[Step],
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> El {
    let Some(first) = steps.first() else { return col() };
    let mut out = col().key(format!("files-{}", file_key(first))).w_full().gap(crate::tools::script::CARD_GAP);
    let mut i = 0;
    while i < steps.len() {
        let changes = script_change(&steps[i]);
        let n = steps[i..].iter().take_while(|st| script_change(st) == changes).count();
        let run = &steps[i..i + n];
        out = out.child(if changes {
            let list: Vec<(&str, &str, usize, &serde_json::Value)> = run.iter().filter_map(|st| match st {
                Step::Change { msg, script, index, file } => Some((*msg, *script, *index, *file)),
                _ => None,
            }).collect();
            crate::tools::script::changes(s, p, cx, &list, output_after).key(format!("run-{}", file_key(&run[0])))
        } else {
            let calls: Vec<crate::tools::Call> = run.iter().filter_map(call).collect();
            col().key(format!("run-{}", file_key(&run[0]))).w_full().child(crate::tools::cached(s, p, cx, &calls, || crate::tools::file_group(s, p, cx, &calls)))
        });
        i += n;
    }
    out
}
