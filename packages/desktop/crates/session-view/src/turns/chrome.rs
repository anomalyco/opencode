//! Non-generic group header, tail-window, step-wrapper, and closing-check helpers
//! outlined from [`super`].

use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::{Discriminant, discriminant};

use opencode_kit::model::{Message, NoticeKind, Part, ToolStatus, Transcript};
use rune::{El, col, el, row};

use super::super::blocks::with_key;
use super::super::plan::{self, GroupPlan};
use super::super::{LocKind, Step, file_like};
use super::{GROUP_GAP, HEADER_PAD, STEP_INSET, StepMemoCtx, StepMemoHost, TRIGGER_INSET, is_work, lazy_cell};
use crate::disclosure::{Disclosure, Disclosures};
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{HOVER_FADE, arrow};
use crate::timeline::group_hash::{detail_part_hash, hash_notice_kind};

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

pub(super) struct StepBuildResult {
    el: El,
    closing: bool,
    placeholder: bool,
    settling: bool,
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
) -> Option<StepBuildResult> {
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
    Some(StepBuildResult {
        el: build_step(cx, &steps, step_fade),
        closing: closing_step(expanded, group_key, &steps, &items.output),
        placeholder,
        settling: settling_step(expanded, &steps),
    })
}

fn settling_step(expanded: &Disclosures, steps: &[Step]) -> bool {
    if !expanded.has_settling_file_diff() {
        return false;
    }
    steps.iter().any(|st| match st {
        Step::Change { msg, script, index, .. } => {
            with_key(format_args!("tool:{msg}-{script}-file-{index}"), |k| {
                expanded.any_settling_file_diff_parts(k, "/", "")
            })
        }
        _ => st.tool_ref().is_some_and(|t| {
            with_key(format_args!("tool:{}", t.id), |k| {
                expanded.any_settling_file_diff_parts(k, "/", "")
            })
        }),
    })
}

#[inline(never)]
pub(super) fn group_step_row_wrap(
    knobs: &rune_knobs::Knobs,
    gap: f32,
    built: El,
    (closing, placeholder, settling, reduced_motion): (bool, bool, bool, bool),
) -> El {
    // The gap is the row's own, so the list holds rows alone. Each step is the
    // innermost owner of the row it opens, so it feathers its own moving edge, and
    // one folding shut clips at once so its own height drop springs it.
    let feather = knobs.get(&crate::disclosure::FOLD_FEATHER);
    let spring = if settling { rune::Spring::NONE } else { crate::disclosure::fold(knobs) };
    let row = col()
        .w_full()
        .pt(gap)
        .child(col().key("content").w_full().child(built))
        .fold_glide(spring)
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
                    || expanded.any_shutting_parts(k, ":item-", "")
                    || expanded.any_shutting_parts(k, ":solo:", "")
            })
        }
        Some(Step::Notice(n)) => with_key(format_args!("ev-{}", n.id), |k| {
            is_shutting_in(expanded, k)
                || expanded.any_shutting_parts(k, ":item-", "")
                || expanded.any_shutting_parts(k, ":solo:", "")
        }),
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

type VisitTranscriptFn<'a> = dyn Fn(&mut dyn FnMut(&Transcript)) -> bool + 'a;
type BuildStepFn<'a> = dyn Fn(crate::tools::Ctx<'_>, &str, &[Step<'_>], f32, &GroupPlan) -> El + 'a;

pub(super) struct VirtualListArgs<'a> {
    pub(super) prep: super::OpenGroupPrep,
    pub(super) plan: &'a std::rc::Rc<GroupPlan>,
    pub(super) turn: std::ops::Range<usize>,
    pub(super) start_id: Option<&'a str>,
    pub(super) skip: usize,
    pub(super) end: usize,
    pub(super) count: usize,
    pub(super) top: f32,
    pub(super) script_diffs: bool,
}

pub(super) struct VirtualGroupRowArgs<'a> {
    pub(super) pal: &'a Pal,
    pub(super) step_memo: &'a dyn StepMemoHost,
    pub(super) group_marks: &'a std::rc::Rc<crate::recall::Marks>,
    pub(super) items: &'a GroupPlan,
    pub(super) span: &'a std::ops::Range<usize>,
    pub(super) start_id: Option<&'a str>,
    pub(super) session: &'a str,
    pub(super) group_key: &'a str,
    pub(super) skip: usize,
    pub(super) count: usize,
    pub(super) j: usize,
    pub(super) top: f32,
    pub(super) live: bool,
    pub(super) fade: f32,
    pub(super) script_diffs: bool,
}

pub(super) struct DrawGroupArgs<'a> {
    pub(super) session: &'a str,
    pub(super) key: &'a str,
    pub(super) heading: &'a super::Heading,
    pub(super) plan: Option<&'a std::rc::Rc<GroupPlan>>,
    pub(super) turn: std::ops::Range<usize>,
    pub(super) start_id: Option<&'a str>,
    pub(super) live: bool,
    pub(super) fade: f32,
}

pub(super) struct DrawGroupHooks<'a> {
    pub(super) step_memo: &'a dyn StepMemoHost,
    pub(super) expanded: &'a dyn Fn() -> &'a Disclosures,
    pub(super) knobs: &'a dyn Fn() -> &'a rune_knobs::Knobs,
    pub(super) ends: &'a dyn Fn() -> &'a crate::jump::Ends,
    pub(super) is_settling: &'a dyn Fn() -> bool,
    pub(super) smooth_timeline: &'a dyn Fn() -> bool,
    pub(super) reduced_motion: &'a dyn Fn() -> bool,
    pub(super) springing: &'a dyn Fn() -> bool,
    pub(super) full_codemode: &'a dyn Fn() -> bool,
    pub(super) flatten_code_mode: &'a dyn Fn() -> bool,
    pub(super) diagram_open_id: &'a dyn Fn() -> Option<u64>,
    pub(super) diagram_width: &'a dyn Fn() -> f32,
    pub(super) media_stamp: &'a dyn Fn(&GroupPlan) -> Option<u64>,
    pub(super) script_file_version: &'a dyn Fn() -> u64,
    pub(super) text_stamp: &'a dyn Fn(&GroupPlan) -> Option<u64>,
    pub(super) attach_trigger_press: &'a dyn Fn(El) -> El,
    pub(super) build_words: &'a dyn Fn() -> El,
    pub(super) build_virtual_list: &'a dyn Fn(VirtualListArgs<'_>) -> El,
    pub(super) visit_transcript: &'a VisitTranscriptFn<'a>,
    pub(super) build_step: &'a BuildStepFn<'a>,
    pub(super) build_rail: &'a dyn Fn(bool, f32, f32) -> El,
}

fn hash_tool_id(ctx: &StepMemoCtx<'_>, items: &GroupPlan, flags: u16, id: &str, h: &mut DefaultHasher) -> bool {
    let touched = !ctx.expanded.none_touched();
    if touched && ctx.expanded.any_shutting_parts("tool:", id, "") { return false; }
    (ctx.host.action_version(id), ctx.host.copied_stamp_containing(id), if touched { ctx.expanded.stamp_parts("tool:", id, "") } else { 0u64 }).hash(h);
    if flags & plan::RUN_FILE_DIFF != 0 {
        let has_gaps = touched && lazy_cell(&ctx.diff_gaps, || ctx.expanded.stamp_parts(crate::disclosure::DIFF_GAP_PREFIX, ctx.session, ":tool:") != 0);
        (if has_gaps { with_key(format_args!("{}{}:tool:{id}", crate::disclosure::DIFF_GAP_PREFIX, ctx.session), |gk| ctx.expanded.stamp(gk)) } else { 0u64 }).hash(h);
    }
    if flags & plan::RUN_OUTPUT_AFTER != 0 {
        items.after.contains(id).hash(h);
        match items.output.get(id) {
            Some(m) if touched && ctx.expanded.any_shutting_parts("tool:", &m.script_id, "") => return false,
            Some(m) => (true, &m.script_id, discriminant(&m.status), m.clean_lines, m.raw_len, ctx.host.copied_stamp_containing(&m.script_id), if touched { ctx.expanded.stamp_parts("tool:", &m.script_id, "") } else { 0u64 }).hash(h),
            None => false.hash(h),
        }
    }
    true
}
fn hash_parent_script(ctx: &StepMemoCtx<'_>, id: &str, touched: bool, h: &mut DefaultHasher) -> bool {
    if touched && ctx.expanded.any_shutting_parts("tool:", id, "") { return false; }
    (ctx.host.action_version(id), ctx.host.copied_stamp_containing(id), if touched { ctx.expanded.stamp_parts("tool:", id, "") } else { 0u64 }).hash(h);
    true
}
fn hash_codemode_call(ctx: &StepMemoCtx<'_>, id: &str, name: &str, script_error: bool, source_id: Option<&str>, h: &mut DefaultHasher) {
    if ctx.full_codemode && !ctx.flatten && name == "execute" {
        (1u8, ctx.host.shown_calls(id)).hash(h);
    } else if (ctx.flatten || script_error) && let Some(sid) = source_id {
        (2u8, ctx.host.can_view_code(ctx.session, sid)).hash(h);
    } else {
        0u8.hash(h);
    }
}
fn hash_shell(ctx: &StepMemoCtx<'_>, call: &crate::tools::Call<'_>, h: &mut DefaultHasher) {
    match crate::tools::shell_follow(call, |_| false) {
        Some((sid, _)) => (true, ctx.host.shell_version(), ctx.host.shell_output_len(sid), ctx.host.finished_shell(ctx.session, sid)).hash(h),
        None => false.hash(h),
    }
}

fn step_ver(ctx: &StepMemoCtx<'_>, messages: &[Message], items: &GroupPlan, (skip, count, j): (usize, usize, usize), gap: f32) -> Option<u64> {
    let index = skip + j;
    let flags = *items.run_flags.get(index)?;
    if crate::timeline::EAGER_ROWS.get() || flags & plan::RUN_SKIP_MEMO != 0 { return None; }
    let &(i, n) = items.runs.get(index)?;
    let (locs, row_key, is_last) = (items.at.get(i..i + n)?, items.keys.get(index)?.as_str(), j + 1 == count);
    let (touched, (_, live, _, script_diffs)) = (!ctx.expanded.none_touched(), ctx.geom);
    let mut h = DefaultHasher::new();
    (ctx.env_hash, index, j == 0, flags & plan::RUN_TEXT != 0 && is_last, row_key, gap.to_bits(), flags).hash(&mut h);
    let mut thought_open = false;
    for (off, &loc) in locs.iter().enumerate() {
        let m = messages.get(loc.entry as usize)?;
        (loc, m.id()).hash(&mut h);
        if loc.kind == LocKind::Notice {
            let Message::Notice(notice) = m else { return None };
            if matches!(notice.kind, NoticeKind::Job { script: Some(_), .. }) || crate::activity::events::notice_event(notice).is_some()
                || (touched && ctx.expanded.any_shutting_parts("ev-", &notice.id, "")) { return None; }
            notice.id.hash(&mut h);
            hash_notice_kind(&notice.kind, &mut h);
            continue;
        }
        let (a, is_note) = match m {
            Message::Assistant(a) => (a, false),
            Message::Note { text, failed, step, .. } => { (text, failed).hash(&mut h); (&**step, true) }
            _ => return None,
        };
        let pi = loc.part as usize;
        (&a.id, is_note, a.part_gen(pi)).hash(&mut h);
        let part = a.parts.get(pi)?;
        match (part, loc.kind) {
            (Part::Text { .. }, _) if off == 0 && live && is_last && !is_note && a.completed.is_none() && pi + 1 == a.parts.len() => return None,
            (Part::Text { text }, _) => (2u8, text).hash(&mut h),
            (Part::Reasoning { started, completed, .. }, LocKind::Thought(_)) if live && (completed.is_none() || *started <= 0) => return None,
            (Part::Reasoning { text, started, completed }, LocKind::Thought(tn)) => {
                (1u8, text, *started, *completed).hash(&mut h);
                if off == 0 {
                    let (shut, disc, open) = if !touched { (false, None::<Discriminant<Disclosure>>, ctx.detail_thinking) } else {
                        with_key(format_args!("r-{}-{tn}", a.id), |rk| {
                            let st = ctx.expanded.get(rk);
                            (matches!(st, Some(Disclosure::Shutting { .. })), st.as_ref().map(discriminant), st.as_ref().map_or(ctx.detail_thinking, Disclosure::open))
                        })
                    };
                    if shut { return None; }
                    disc.hash(&mut h);
                    thought_open = open;
                }
            }
            (Part::Tool(t), kind) => {
                let sum = t.payload.summary();
                if (live || is_note || sum.shell_message) && matches!(t.status, ToolStatus::Pending | ToolStatus::Running) { return None; }
                let flat_call = match kind {
                    LocKind::FlattenedCall(idx) => Some(sum.execute().and_then(|e| e.collapsed.as_deref()).and_then(|c| c.get(idx as usize)).filter(|c| !matches!(c.status.tool_status(), ToolStatus::Pending | ToolStatus::Running))?),
                    _ => None,
                };
                detail_part_hash(part).hash(&mut h);
                if !live && (sum.shell_message || flat_call.is_some()) { crate::knobs::working_shimmer_knobs(ctx.knobs).hash(&mut h); }
                let parent_src: Option<&str> = (!t.id.is_empty()).then_some(t.id.as_ref());
                let ok = match kind {
                    LocKind::Direct => {
                        let ok = hash_tool_id(ctx, items, flags, &t.id, &mut h);
                        if ok { hash_codemode_call(ctx, &t.id, t.name.as_str(), t.name.as_str() == "execute" && sum.script_error(), sum.source_call_id(), &mut h); }
                        ok
                    }
                    LocKind::FlattenedCall(idx) => {
                        let tool = flat_call.map_or("", |c| c.tool.as_ref());
                        let script_err = !ctx.full_codemode && !ctx.flatten && tool == "execute"
                            && loc.step(messages, script_diffs).is_some_and(|st| st.tool_ref().is_some_and(|tr| tr.summary().script_error()));
                        with_key(format_args!("{}:call:{idx}", t.id), |id| {
                            if !hash_tool_id(ctx, items, flags, id, &mut h) { return false; }
                            hash_codemode_call(ctx, id, tool, script_err, parent_src, &mut h);
                            true
                        })
                    }
                    LocKind::FlattenedError => with_key(format_args!("{}:error", t.id), |id| {
                        if !hash_tool_id(ctx, items, flags, id, &mut h) { return false; }
                        hash_codemode_call(ctx, id, "execute", true, parent_src, &mut h);
                        true
                    }),
                    LocKind::Change(idx) => with_key(format_args!("{}-{}-file-{idx}", a.id, t.id), |id| {
                        if !hash_tool_id(ctx, items, flags, id, &mut h) || !hash_parent_script(ctx, &t.id, touched, &mut h) { return false; }
                        hash_codemode_call(ctx, id, "patch", false, sum.source_call_id(), &mut h);
                        true
                    }),
                    _ => false,
                };
                if !ok { return None; }
                if flags & plan::RUN_SHELL != 0 {
                    match kind {
                        LocKind::Direct if sum.shell_id().is_some() => hash_shell(ctx, &crate::tools::Call::from_payload(&t.id, &t.name, &t.status, &t.payload), &mut h),
                        LocKind::Change(_) if sum.shell_id().is_some() => hash_shell(ctx, &crate::tools::Call::from_payload(&t.id, "patch", &ToolStatus::Completed, &t.payload), &mut h),
                        LocKind::FlattenedCall(_) | LocKind::FlattenedError => {
                            if let Some(st) = loc.step(messages, script_diffs) && let Some(tr) = st.tool_ref().filter(|tr| tr.summary().shell_id().is_some()) {
                                hash_shell(ctx, &crate::tools::Call::from_payload(tr.id, tr.name, tr.status, tr.payload), &mut h);
                            } else {
                                false.hash(&mut h);
                            }
                        }
                        _ => false.hash(&mut h),
                    }
                }
            }
            _ => return None,
        }
    }
    let body_active = flags & plan::RUN_THOUGHT == 0 || thought_open;
    if flags & plan::RUN_TOOL != 0 { ctx.host.copied_session_stamp(ctx.session).hash(&mut h); }
    // All markdown/thought runs hash wrap, code-blocks, and copied stamps unconditionally so
    // 4-space-indented `Block::Code` (without fences) stays fresh without decompressing `ColdStr`.
    if flags & plan::RUN_THOUGHT != 0 && thought_open { (ctx.host.copied_stamp(), ctx.host.link_stamps(ctx.session).1, ctx.host.wrap_and_blocks(ctx.group_key)).hash(&mut h); }
    if flags & plan::RUN_TEXT != 0 {
        let (sf, wb) = with_key(format_args!("{}:{row_key}", ctx.group_key), |k| (ctx.host.find_row_version(k), ctx.host.wrap_and_blocks(k)));
        (ctx.host.find_row_version(ctx.group_key), sf, ctx.host.copied_stamp(), ctx.host.link_stamps(ctx.session).1, wb).hash(&mut h);
    }
    if flags & plan::RUN_TEXT_AUX != 0 { (lazy_cell(&ctx.text, || ctx.host.text_stamp(items, ctx.session)), ctx.host.link_stamps(ctx.session).0).hash(&mut h); }
    if flags & plan::RUN_MEDIA != 0 { lazy_cell(&ctx.media, || ctx.host.media_stamp(items, ctx.session)).hash(&mut h); }
    if flags & plan::RUN_DIAGRAM != 0 && items.deps.diagram && body_active { lazy_cell(&ctx.diagram, || { let (oid, w) = ctx.host.diagram_info(ctx.session); (oid, crate::diagram::shown_id(), w) }).hash(&mut h); }
    if flags & plan::RUN_MATH != 0 && items.deps.math && body_active { crate::timeline::math_version_tracked().hash(&mut h); }
    if flags & plan::RUN_SCRIPT_FB != 0 && items.deps.fallback { ctx.host.script_file_version(ctx.session).hash(&mut h); }
    if flags & plan::RUN_MCP_WIDTH != 0 { lazy_cell(&ctx.col_min, || ctx.host.column_min_bits(ctx.session, crate::style::content_w())).hash(&mut h); }
    Some(h.finish())
}

fn render_planned_step(ctx: &StepMemoCtx<'_>, messages: &[Message], items: &GroupPlan, span: std::ops::Range<usize>, (skip, count, j, keyed): (usize, usize, usize, bool), build_step: &dyn Fn(crate::tools::Ctx<'_>, &[Step<'_>], f32) -> El) -> El {
    let (gap, row_key) = (planned_step_gap(items, skip, j), items.keys[skip + j].as_str());
    let build = || {
        let res = build_planned_step_in_transcript(ctx.expanded, messages, items, span.clone(), ctx.session, ctx.group_key, (skip, count, j), ctx.geom, build_step)
            .unwrap_or_else(|| StepBuildResult { el: col(), closing: false, placeholder: false, settling: false });
        group_step_row_wrap(ctx.knobs, gap, res.el, (res.closing, res.placeholder, res.settling, ctx.reduced_motion))
    };
    // `rune::memo` assigns `row_key` as the root key, preserving `group_step_path` verbatim.
    match messages.get(span.clone()).and_then(|slice| step_ver(ctx, slice, items, (skip, count, j), gap)) {
        Some(ver) => rune::memo(row_key, ver, build),
        None if keyed => build().key(row_key),
        None => build(),
    }
}
#[inline(never)]
pub(super) fn build_virtual_group_row(a: VirtualGroupRowArgs<'_>, visit_transcript: &VisitTranscriptFn<'_>, build_step: &dyn Fn(crate::tools::Ctx<'_>, &[Step<'_>], f32) -> El) -> El {
    crate::style::set_sticky_top(a.top);
    let _marks = crate::recall::enter(std::rc::Rc::clone(a.group_marks));
    let _viewable_pass = crate::tools::enter_viewable_pass();
    let ctx = StepMemoCtx::new(a.step_memo, a.pal, (a.session, a.group_key, std::rc::Rc::as_ptr(a.group_marks) as usize), (a.top, a.live, a.fade, a.script_diffs));
    let mut found = None;
    let has_t = visit_transcript(&mut |t| { if let Some(span) = resolve_group_span(t, a.span, a.start_id) { found = Some(render_planned_step(&ctx, &t.messages, a.items, span, (a.skip, a.count, a.j, false), build_step)); } });
    found.filter(|_| has_t).unwrap_or_else(|| group_step_row_wrap(ctx.knobs, planned_step_gap(a.items, a.skip, a.j), col(), (false, false, false, ctx.reduced_motion)))
}

#[inline(never)]
pub(super) fn draw_group_inner(p: &Pal, a: DrawGroupArgs<'_>, h: &DrawGroupHooks<'_>) -> El {
    let DrawGroupArgs { session, key, heading, plan, turn, start_id, live, fade } = a;
    let open = (h.expanded)().contains(key);
    let shutting = !open && is_shutting_in((h.expanded)(), key);
    let animate = (live || (h.is_settling)()) && (h.smooth_timeline)() && !(h.reduced_motion)();
    let trigger = (h.attach_trigger_press)(group_trigger_face(p, heading.text(), open, animate));
    let (trigger_anchor, trigger) = super::build_group_header(p, key, trigger, open, shutting, plan, &|hk, sticky, el| {
        let spring = (h.springing)().then(|| crate::disclosure::fold((h.knobs)()));
        (h.ends)().recall.marks(session).group_header(hk, sticky, el, p.bg_base, spring)
    });
    let trigger = finish_group_trigger(p, trigger, (h.build_words)(), open);
    let mut c = super::wrap_group_root(trigger_anchor, trigger);
    if let Some(plan) = plan.filter(|_| open || shutting) {
        let top = crate::style::sticky_top();
        let script_diffs = (h.full_codemode)();
        let win = compute_group_tail_window((h.expanded)(), key, plan, open);
        let (skip, end) = (win.skip, win.end);
        let count = end - skip;
        let use_virtual = win.rising_tail || count > super::VIRTUAL_STEPS;
        let start_id = start_id.filter(|id| !id.is_empty());
        let list = if use_virtual {
            let flatten = (h.flatten_code_mode)();
            let stamps = super::OpenGroupStamps {
                diagram: plan.deps.diagram.then(|| (
                    (h.diagram_open_id)(),
                    crate::diagram::shown_id(),
                    rune_kit::mermaid::web_ready_generation(),
                    (h.diagram_width)().to_bits(),
                )),
                media: (h.media_stamp)(plan),
                script_file: plan.deps.fallback.then(h.script_file_version),
                text: (h.text_stamp)(plan),
            };
            let prep = super::prepare_open_group((h.expanded)(), (h.knobs)(), (h.ends)(), session, key, plan, &win, open, script_diffs, flatten, stamps);
            (h.build_virtual_list)(VirtualListArgs { prep, plan, turn, start_id, skip, end, count, top, script_diffs })
        } else {
            let list_base = group_rows_list_base((h.knobs)(), win.settling_tail);
            if count == 0 {
                list_base
            } else {
                crate::style::set_sticky_top(top);
                let marks = (h.ends)().recall.marks(session);
                let ctx = StepMemoCtx::new(h.step_memo, p, (session, key, std::rc::Rc::as_ptr(&marks) as usize), (top, live, fade, script_diffs));
                let _marks = crate::recall::enter(marks);
                let _viewable_pass = crate::tools::enter_viewable_pass();
                let mut built_rows: Option<Vec<El>> = None;
                let has_t = (h.visit_transcript)(&mut |t| {
                    let Some(span) = resolve_group_span(t, &turn, start_id) else { return };
                    built_rows = Some((0..count).map(|j| {
                        let row_key = plan.keys[skip + j].as_str();
                        render_planned_step(&ctx, &t.messages, plan, span.clone(), (skip, count, j, true), &|cx, steps, step_fade| (h.build_step)(cx, row_key, steps, step_fade, plan))
                    }).collect());
                });
                let rows: Vec<El> = built_rows.filter(|_| has_t).unwrap_or_else(|| {
                    (0..count).map(|j| group_step_row_wrap(ctx.knobs, planned_step_gap(plan, skip, j), col(), (false, false, false, ctx.reduced_motion)).key(plan.keys[skip + j].as_str())).collect()
                });
                list_base.children(rows)
            }
        };
        let rail = (h.build_rail)(open && !win.rising_tail && !win.settling_tail, win.rail_top, win.rail_bottom);
        c = c.child(group_steps_shell((h.knobs)(), list, rail, &win, open));
    }
    c
}
