//! Non-generic group header, tail-window, step-wrapper, and closing-check helpers
//! outlined from [`super`].

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{Message, Transcript};
use rune::{El, col, el, row};

use super::super::blocks::with_key;
use super::super::plan::GroupPlan;
use super::super::{Step, file_like};
use super::{GROUP_GAP, HEADER_PAD, STEP_INSET, TRIGGER_INSET, is_work};
use crate::disclosure::{Disclosure, Disclosures};
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{HOVER_FADE, arrow};

pub(super) fn is_shutting_in(expanded: &Disclosures, key: &str) -> bool {
    matches!(expanded.get(key), Some(Disclosure::Shutting { .. }))
}

#[inline(never)]
pub(super) fn group_trigger_face(p: &Pal, words_text: String, open: bool, animate: bool) -> El {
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
        // Keep the sticky `bg_base` backing square so scrolled diff borders and the 2 pt rail
        // cannot peek through rounded corners above `"pad"`, while keeping the concentric focus ring.
        .focus_default(p)
        .focus_ring_radius(4.0 + crate::focus::OFFSET + crate::focus::WIDTH)
        .hover_group_focus()
        // The arrow fades in under the pointer (`collapsible.css:26-29`).
        .hover_motion(HOVER_FADE, HOVER_FADE);
    if animate {
        trigger = trigger
            .animate_layout()
            .animated_changes()
            .motion(opencode_ui::roll::SLIDE);
    }
    trigger
}

#[inline(never)]
pub(super) fn apply_open_trigger_chrome(
    p: &Pal,
    trigger: El,
    sticky: f32,
    files: bool,
    open_thought: bool,
) -> El {
    let trigger = trigger.fill(p.bg_base).sticky_top(sticky);
    if files || open_thought {
        // A solid strip under the label, which a stuck file or thought header meets; the soft
        // edge would wash over that header. Without files, stop at a nested thought trigger's
        // top edge (`TRIGGER_INSET` higher than a bordered card) so its focus ring clears.
        let pad_h = if files {
            HEADER_PAD
        } else {
            (HEADER_PAD - TRIGGER_INSET).max(0.0)
        };
        trigger.child(
            el().key("pad")
                .pin(Some(0.0), Some(28.0), Some(0.0), None)
                .h(pad_h)
                .fill(p.bg_base),
        )
    } else {
        // Steps scroll under it and soften into its fill rather than meeting a hard edge, and
        // shutting from there they slide away under it.
        trigger.stuck_shadow(rune::Shadow {
            y: 10.0,
            blur: 20.0,
            color: p.bg_base,
            ..Default::default()
        })
    }
}

#[inline(never)]
pub(super) fn finish_group_trigger(p: &Pal, trigger: El, words: El, open: bool) -> El {
    // The arrow shows while the pointer is over the label, and always while open.
    let a = el()
        .key("arrow")
        .w(16.0)
        .h(24.0)
        .ml(2.0)
        .center()
        .child(arrow(p, open));
    trigger.child(words).child(a.group_opacity(
        if open || crate::style::hover_none() {
            1.0
        } else {
            0.0
        },
        1.0,
    ))
}

pub(super) struct GroupTailWindow {
    pub(super) skip: usize,
    pub(super) end: usize,
    pub(super) rising_tail: bool,
    pub(super) settling_tail: bool,
    pub(super) top_gap: f32,
    pub(super) pb: f32,
    pub(super) rail_top: f32,
    pub(super) rail_bottom: f32,
}

#[inline(never)]
pub(super) fn compute_group_tail_window(
    expanded: &Disclosures,
    key: &str,
    plan: &GroupPlan,
    open: bool,
) -> GroupTailWindow {
    let len = plan.keys.len();
    let (skip, stop, rising_tail) = match expanded.opening_tail_range(key) {
        Some((skip, end)) if skip > 0 => {
            let start = skip.min(len);
            (start, end.min(len).max(start), true)
        }
        _ => (0, len, false),
    };
    let settling_end = (open && !rising_tail)
        .then(|| expanded.settling_tail_end(key))
        .flatten();
    let settling_tail = settling_end.is_some();
    let end = settling_end.map_or(stop, |e| e.min(len));
    let edges = &plan.edges[skip..end];
    let first_head = edges.first().map_or(TRIGGER_INSET, |&(h, _)| h);
    let last_foot = edges.last().map_or(TRIGGER_INSET, |&(_, f)| f);
    let top_gap = (GROUP_GAP - TRIGGER_INSET - first_head).max(0.0);
    let pb = (TRIGGER_INSET - last_foot).max(0.0);
    let rail_top = top_gap + first_head;
    let rail_bottom = pb + last_foot;
    GroupTailWindow {
        skip,
        end,
        rising_tail,
        settling_tail,
        top_gap,
        pb,
        rail_top,
        rail_bottom,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn hash_group_rows_version(
    key: &str,
    keys: &[String],
    flat: bool,
    flatten: bool,
    media_ver: Option<u64>,
    diagram_ver: Option<(Option<u64>, Option<u64>, u64, u32)>,
    script_file_ver: Option<u64>,
    text_ver: Option<u64>,
) -> u64 {
    let mut h = DefaultHasher::new();
    (
        key,
        keys,
        flat,
        flatten,
        media_ver,
        diagram_ver,
        script_file_ver,
        text_ver,
    )
        .hash(&mut h);
    h.finish()
}

#[inline(never)]
pub(super) fn group_rows_list_base(knobs: &rune_knobs::Knobs, settling_tail: bool) -> El {
    let fold = crate::disclosure::fold(knobs);
    let edge = rune::StreamEdge {
        word_fade: 0.0,
        ..rune::edge::FEATHER
    };
    let list = col()
        .key("rows")
        .w_full()
        .transition(rune::Transition::none())
        .whole_rows()
        .growth(rune::GrowthSpec { spring: fold, edge });
    if settling_tail {
        list.instant_changes()
    } else {
        list
    }
}

/// Resolves `span` against `t`, relocating `span.start` via `start_id` when older messages were
/// prepended after the group was planned.
#[inline(never)]
pub(super) fn resolve_group_span(
    t: &Transcript,
    span: &std::ops::Range<usize>,
    start_id: Option<&str>,
) -> Option<std::ops::Range<usize>> {
    match start_id {
        Some(id) if t.messages.get(span.start).map(Message::id) != Some(id) => {
            let start = t
                .hot_index_of(id)
                .filter(|&i| i >= span.start)
                .or_else(|| (span.start..t.messages.len()).find(|&i| t.messages[i].id() == id))
                .or_else(|| t.hot_index_of(id))?;
            Some(start..start.checked_add(span.len())?)
        }
        _ => Some(span.clone()),
    }
}

#[inline(never)]
pub(super) fn planned_step_gap(items: &GroupPlan, skip: usize, j: usize) -> f32 {
    if j == 0 {
        0.0
    } else {
        let index = skip + j;
        (GROUP_GAP - items.edges[index - 1].1 - items.edges[index].0).max(0.0)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn build_planned_step_in_transcript(
    expanded: &Disclosures,
    all_messages: &[Message],
    items: &GroupPlan,
    span: std::ops::Range<usize>,
    session: &str,
    group_key: &str,
    (skip, count, j): (usize, usize, usize),
    (top, live, fade, script_diffs): (f32, bool, f32, bool),
    build_step: &dyn Fn(crate::tools::Ctx<'_>, &[Step<'_>], f32) -> El,
) -> Option<(El, bool, bool)> {
    let index = skip + j;
    let at = &items.at;
    let (i, n) = items.runs[index];
    let messages = all_messages.get(span)?;
    let steps: Vec<Step> = at
        .get(i..i + n)?
        .iter()
        .map(|l| l.step(messages, script_diffs))
        .collect::<Option<_>>()?;
    let cx = crate::tools::Ctx {
        session,
        live,
        sticky: top + 28.0 + HEADER_PAD,
    };
    let step_fade = if matches!(steps.first(), Some(Step::Text { .. })) {
        let text_live = live
            && j + 1 == count
            && at
                .get(i)
                .and_then(|l| match messages.get(l.entry as usize) {
                    Some(Message::Assistant(a)) => Some((l.part as usize, a)),
                    _ => None,
                })
                .is_some_and(|(pi, a)| a.completed.is_none() && pi + 1 == a.parts.len());
        if text_live { fade } else { 0.0 }
    } else {
        fade
    };
    let placeholder = steps
        .first()
        .and_then(Step::tool_ref)
        .is_some_and(|tool| tool.summary().input.empty_input);
    Some((
        build_step(cx, &steps, step_fade),
        closing_step(expanded, group_key, &steps, &items.output),
        placeholder,
    ))
}

#[inline(never)]
pub(super) fn group_step_row_wrap(
    knobs: &rune_knobs::Knobs,
    gap: f32,
    built: El,
    closing: bool,
    placeholder: bool,
    reduced_motion: bool,
) -> El {
    // The gap is the row's own, so the list holds rows alone. Each step is the
    // innermost owner of the row it opens, so it feathers its own moving edge, and
    // one folding shut clips at once so its own height drop springs it.
    let feather = knobs.get(&crate::disclosure::FOLD_FEATHER);
    let row = col()
        .w_full()
        .pt(gap)
        .child(col().key("content").w_full().child(built))
        .fold_glide(crate::disclosure::fold(knobs))
        .fold_feather(feather);
    let row = if placeholder && !reduced_motion {
        row.transition(rune::Transition::asymmetric(
            rune::Transition::identity(),
            rune::Transition::opacity(),
        ))
        .transition_opacity_motion(
            crate::style::INSTANT,
            rune::Curve::tween(crate::working::STATUS_EXIT, rune::Easing::EXIT),
        )
    } else {
        row
    };
    if closing { row.clip_soft(0.0) } else { row }
}

#[inline(never)]
pub(super) fn group_steps_shell(
    knobs: &rune_knobs::Knobs,
    list: El,
    rail: El,
    win: &GroupTailWindow,
    open: bool,
) -> El {
    let rail = if open { rail } else { rail.inert() };
    let list = col()
        .key("steps")
        .w_full()
        .pt(win.top_gap)
        .pb(win.pb)
        .pl(STEP_INSET)
        .transition(rune::Transition::none())
        .child(rail)
        .child(list);
    // While rising open at the pinned end (or reversing shut from a partial rise), anchor
    // the step list to the row's moving bottom so items stay stationary while the header and
    // top feather uncover or re-cover them.
    const TAIL_SHUT_MASK_H: f32 = 4096.0;
    let list = if win.rising_tail || win.settling_tail {
        let list = list.ride_bottom(f32::NEG_INFINITY);
        if open {
            list
        } else {
            list.pin(Some(0.0), None, Some(0.0), Some(TAIL_SHUT_MASK_H))
        }
    } else {
        list
    };
    // Shutting, the steps stay laid out below a row that is only the header, and the row's
    // clip folds them away as its height springs down to it. Keeping `steps-box -> tail-clip ->
    // steps` constant across every phase avoids remounting virtual rows on mid-rise reversals.
    let feather = knobs.get(&crate::disclosure::FOLD_FEATHER);
    let clip = col()
        .key("tail-clip")
        .w_full()
        .transition(rune::Transition::none());
    let clip = match (open, win.rising_tail) {
        (true, true) => clip.clip_fade_linear(0.0, feather, 0.0, 0.0),
        (true, false) | (false, false) => clip,
        (false, true) => clip
            .pin(Some(0.0), Some(0.0), Some(0.0), None)
            .h(TAIL_SHUT_MASK_H)
            .clip_fade_linear(0.0, feather, 0.0, 0.0),
    };
    let held = col()
        .key("steps-box")
        .w_full()
        .transition(rune::Transition::none());
    let held = if open { held } else { held.h(0.0) };
    held.child(clip.child(list))
}

/// Whether `steps` is folding shut: thought (`r-`), work (`:events:`), tool, `/output`, or `-error`.
#[inline(never)]
pub(super) fn closing_step(
    expanded: &Disclosures,
    group: &str,
    steps: &[Step],
    output_after: &std::collections::HashMap<String, crate::tools::script::ScriptOutputMeta>,
) -> bool {
    if expanded.none_touched() {
        return false;
    }
    let tool = |id: &str| {
        with_key(format_args!("tool:{id}"), |k| is_shutting_in(expanded, k))
            || with_key(format_args!("tool:{id}/output"), |k| {
                is_shutting_in(expanded, k)
            })
            || with_key(format_args!("tool:{id}-error"), |k| {
                is_shutting_in(expanded, k)
            })
    };
    match steps.first() {
        Some(Step::Thought { msg, index, .. }) => with_key(format_args!("r-{msg}-{index}"), |k| {
            is_shutting_in(expanded, k)
        }),
        Some(st) if is_work(st) => {
            let nid = match st {
                Step::Notice(n) => n.id.as_str(),
                _ => "",
            };
            with_key(format_args!("{group}:events:work-{nid}"), |k| {
                is_shutting_in(expanded, k)
            })
        }
        Some(Step::Notice(n)) => {
            with_key(format_args!("ev-{}", n.id), |k| is_shutting_in(expanded, k))
        }
        Some(st) if file_like(st) || matches!(st, Step::Change { .. }) => {
            steps.iter().any(|st| match st {
                Step::Change {
                    msg, script, index, ..
                } => {
                    !output_after.is_empty()
                        && with_key(format_args!("{msg}-{script}-file-{index}"), |k| {
                            output_after.get(k).is_some_and(|m| tool(&m.script_id))
                        })
                }
                _ => st.tool_ref().is_some_and(|t| {
                    tool(t.id) || output_after.get(t.id).is_some_and(|m| tool(&m.script_id))
                }),
            })
        }
        Some(st) => st.tool_ref().is_some_and(|t| tool(t.id)),
        None => false,
    }
}
