//! Non-generic per-arm orchestration, hashing, and memo-row wiring outlined from [`super`].

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::{ToolPayload, ToolStatus, Transcript};
use rune::El;

use super::super::super::group_hash::plan::Dependencies;
use super::super::super::group_hash::{
    SubagentRowStamp, ToolsAuxStamp, TurnStamp, extra_after_for, steps_from_locs,
};
use super::super::super::row_height::{self, FLAG_MATH, FLAG_MERMAID, TextScan};
use super::super::super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::super::super::{GroupLocs, RowSpec};
use super::super::RowShell;
use super::super::stream_key::ReasoningPace;
use super::TurnSpan;
use super::hash;
use crate::detail::Category;
use crate::disclosure::{Disclosure, Disclosures};
use crate::palette::Pal;
use crate::style::ThoughtStreamMeta;
use crate::turns::plan::GroupPlan;
use crate::turns::{self, Loc, Step};

#[inline]
fn disc_open(expanded: &Disclosures, key: &str, default: bool) -> bool {
    expanded.get(key).map_or(default, Disclosure::is_open)
}

#[inline]
fn disc_shutting(expanded: &Disclosures, key: &str) -> bool {
    matches!(expanded.get(key), Some(Disclosure::Shutting { .. }))
}

pub(super) struct GroupRowHooks<'a> {
    pub(super) resolve_plan: &'a dyn Fn(bool) -> Option<Rc<GroupPlan>>,
    pub(super) new_deps: &'a dyn Fn(&[Step<'_>]) -> Dependencies,
    pub(super) hold_math: &'a dyn Fn(),
    pub(super) deps_stamp: &'a dyn Fn(&Dependencies) -> u64,
    pub(super) slice_hash: &'a dyn Fn(bool, Range<usize>) -> u64,
    pub(super) tile_ver: &'a dyn Fn(Range<usize>) -> Option<u64>,
    pub(super) group_settling: &'a dyn Fn(Option<u64>) -> bool,
    pub(super) hdr_stamp: &'a dyn Fn(&str, bool) -> (u64, u64),
    pub(super) store_group: &'a dyn Fn(CacheWrite, u64, usize, Option<(Rc<Dependencies>, u64)>),
    pub(super) build_planned: &'a dyn Fn(&Rc<GroupPlan>, Range<usize>) -> El,
    pub(super) build_group: &'a dyn Fn(&[Step<'_>], Range<usize>, &HashSet<&str>) -> El,
    pub(super) build_fallback: &'a dyn Fn() -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn memo_group_row(
    spec: &RowSpec,
    p: &Pal,
    t: &Transcript,
    ctx: &TimelineRowCtx,
    turn_cx: TurnStamp<'_>,
    shell: Option<RowShell<'_>>,
    cache: Option<CacheWrite>,
    span: TurnSpan,
    (end, live, flat_exec, block): (usize, bool, bool, usize),
    after_changes: bool,
    group: &Rc<GroupLocs>,
    has_fold: bool,
    expanded: &Disclosures,
    hooks: &GroupRowHooks<'_>,
) -> Option<El> {
    let TurnSpan { start, pt, .. } = span;
    let fade = ctx.fade;
    let (detail, script_diffs) = (ctx.detail, ctx.script_diffs);
    let disclosure = spec.disclosure();
    let open = disc_open(
        expanded,
        &disclosure,
        disclosure.starts_with("r-") && detail.expanded(Category::Thinking),
    );
    let shutting = !open && disc_shutting(expanded, &disclosure);
    let after = flat_exec && after_changes;
    let range = group
        .first()
        .zip(group.last())
        .map_or(start..end, |(f, l)| {
            start + f.entry as usize..start + l.entry as usize + 1
        });
    let mounted = open || shutting;
    let plan = if mounted && !has_fold {
        (hooks.resolve_plan)(mounted)
    } else {
        None
    };
    // A thought-only or work-only group draws its own disclosure, not a virtual list.
    let special = if mounted && has_fold && !group.is_empty() {
        steps_from_locs(group, &t.messages[start..range.end], script_diffs)
    } else {
        None
    };
    if !mounted || plan.is_some() || special.is_some() {
        let deps = plan.as_ref().map(|pl| pl.deps.clone()).or_else(|| {
            special
                .as_ref()
                .map(|steps| Rc::new((hooks.new_deps)(steps)))
        });
        let open_aux = deps.map(|deps| {
            if deps.math {
                (hooks.hold_math)();
            }
            let stamp = (hooks.deps_stamp)(&deps);
            (deps, stamp)
        });
        let slice_hash = (hooks.slice_hash)(open || shutting, range.clone());
        let tile_ver = (!group.is_empty() && disclosure.contains(":events:"))
            .then(|| (hooks.tile_ver)(range.clone()))
            .flatten();
        let closed_hash = (!open && !shutting).then_some(slice_hash);
        if live && let Some(sh) = closed_hash {
            turns::note_live_slice(&spec.key, sh);
        }
        let label_settling = !live && (hooks.group_settling)(closed_hash);
        let settling_tail = open && expanded.is_settling_tail(&disclosure);
        let hdr_stamp = (hooks.hdr_stamp)(&disclosure, mounted);
        let ver_hash = hash::hash_group_ver(hash::GroupVerInputs {
            turn_cx,
            slice_hash,
            span_if_mounted: (open || shutting).then(|| {
                match t.messages.get(start).map(opencode_kit::model::Message::id).filter(|id| !id.is_empty()) {
                    Some(id) if !group.is_empty() => hash::MountedSpan::ById(id, range.end.saturating_sub(start)),
                    _ => hash::MountedSpan::ByRange(start, range.end),
                }
            }),
            empty_block: group.is_empty().then_some(block),
            digest: group.digest,
            hdr_stamp,
            flags: [
                live,
                label_settling,
                open,
                shutting,
                after,
                settling_tail,
                ctx.springing,
            ],
            tail_skip: expanded.opening_tail_skip(&disclosure),
            tail_until_bits: expanded.opening_tail_until(&disclosure).map(f64::to_bits),
            floats: [pt.to_bits(), fade.to_bits(), ctx.fold_bounce_bits],
            open_stamp: open_aux.as_ref().map(|(_, stamp)| *stamp),
            tile_ver,
        });
        if let Some(w) = cache
            && !live
            && !label_settling
            && !settling_tail
            && !group.is_empty()
            && !(ctx.tiles() && disclosure.contains(":events:"))
            && open_aux.as_ref().is_none_or(|(d, _)| !d.skip_stamp_cache())
        {
            (hooks.store_group)(w, ver_hash, range.end, open_aux);
        }
        return Some(spec.memo_row_hashed(p, shell, ver_hash, || {
            // A closed row only looks for its old heading on an actual memo miss.
            let plan = if !mounted && !has_fold {
                (hooks.resolve_plan)(mounted)
            } else {
                plan
            };
            if let Some(plan) = plan {
                return (hooks.build_planned)(&plan, start..range.end);
            }
            if !group.is_empty()
                && let Some(steps) = special
                    .or_else(|| steps_from_locs(group, &t.messages[start..range.end], script_diffs))
            {
                let extra_after = extra_after_for(&steps, after);
                return (hooks.build_group)(&steps, start..range.end, &extra_after);
            }
            (hooks.build_fallback)()
        }));
    }
    None
}

pub(super) struct EventsRowHooks<'a> {
    pub(super) tile_ver: &'a dyn Fn(Range<usize>) -> Option<u64>,
    pub(super) slice_hash: &'a dyn Fn(Range<usize>) -> u64,
    pub(super) store: &'a dyn Fn(CacheWrite, u64, usize),
    pub(super) build_empty: &'a dyn Fn() -> El,
    pub(super) build_events: &'a dyn Fn(&[Step<'_>]) -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn memo_events_row(
    spec: &RowSpec,
    p: &Pal,
    t: &Transcript,
    ctx: &TimelineRowCtx,
    turn_cx: TurnStamp<'_>,
    shell: Option<RowShell<'_>>,
    cache: Option<CacheWrite>,
    start: usize,
    pt: f32,
    live: bool,
    group: &[Loc],
    expanded: &Disclosures,
    hooks: &EventsRowHooks<'_>,
) -> Option<El> {
    let (first, last) = group.first().zip(group.last())?;
    let range = start + first.entry as usize..start + last.entry as usize + 1;
    let open = expanded.contains(&spec.key);
    let shutting = !open && disc_shutting(expanded, &spec.key);
    let tile_ver = (hooks.tile_ver)(range.clone());
    let slice_hash = (hooks.slice_hash)(range.clone());
    let ver_hash =
        hash::hash_events_ver(turn_cx, slice_hash, group, pt, [open, shutting], tile_ver);
    if let Some(w) = cache
        && !live
        && !ctx.tiles()
    {
        (hooks.store)(w, ver_hash, range.end);
    }
    Some(spec.memo_row_hashed(p, shell, ver_hash, || {
        let Some(steps) = steps_from_locs(group, &t.messages[start..range.end], ctx.script_diffs)
        else {
            return (hooks.build_empty)();
        };
        (hooks.build_events)(&steps)
    }))
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn memo_subagent_row(
    spec: &RowSpec,
    p: &Pal,
    t: &Transcript,
    turn_cx: TurnStamp<'_>,
    shell: Option<RowShell<'_>>,
    start: usize,
    pt: f32,
    at: Loc,
    script_diffs: bool,
    sub_ver: &dyn Fn(&Step<'_>) -> SubagentRowStamp,
    detail_of: &dyn Fn(usize) -> u64,
    build: &dyn Fn(&Step<'_>) -> El,
) -> Option<El> {
    let (mi, Some(step)) = hash::step_at(t, start, at, script_diffs) else {
        return None;
    };
    let ver = (turn_cx, detail_of(mi), at, sub_ver(&step), pt.to_bits());
    Some(spec.memo_row(p, shell, stamp_cache::TAG_SUBAGENT, ver, || build(&step)))
}

pub(super) struct QuestionRowHooks<'a> {
    pub(super) detail_of: &'a dyn Fn(usize) -> u64,
    pub(super) action_ver: &'a dyn Fn(&str) -> u64,
    pub(super) session_dir: &'a dyn Fn() -> Option<&'a str>,
    pub(super) copied: &'a dyn Fn() -> u64,
    pub(super) store: &'a dyn Fn(CacheWrite, u64, usize, &str),
    pub(super) build: &'a dyn Fn(&str, &ToolStatus, &ToolPayload) -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn memo_question_row(
    spec: &RowSpec,
    p: &Pal,
    t: &Transcript,
    turn_cx: TurnStamp<'_>,
    shell: Option<RowShell<'_>>,
    cache: Option<CacheWrite>,
    start: usize,
    pt: f32,
    live: bool,
    at: Loc,
    script_diffs: bool,
    expanded: &Disclosures,
    hooks: &QuestionRowHooks<'_>,
) -> Option<El> {
    let (
        mi,
        Some(Step::Tool {
            id,
            status,
            payload,
            ..
        }),
    ) = hash::step_at(t, start, at, script_diffs)
    else {
        return None;
    };
    let open_shutting = expanded.open_and_shutting_prefixed("question-", id, true);
    let ver_hash = hash::hash_question_ver(hash::QuestionVerInputs {
        turn_cx,
        detail_hash: (hooks.detail_of)(mi),
        at,
        open_shutting,
        tool_stamp: expanded.stamp_parts("tool:", id, ""),
        pt,
        action_ver: (hooks.action_ver)(id),
        session_dir: (hooks.session_dir)(),
        copied: (hooks.copied)(),
    });
    if let Some(w) = cache
        && !live
    {
        (hooks.store)(w, ver_hash, mi + 1, id);
    }
    Some(spec.memo_row_hashed(p, shell, ver_hash, || (hooks.build)(id, status, payload)))
}

pub(super) struct ThoughtRowHooks<'a> {
    pub(super) reasoning_scan:
        &'a dyn Fn(usize, usize, &str, &str, bool, ReasoningPace) -> (TextScan, ThoughtStreamMeta),
    pub(super) stream_room: &'a dyn Fn() -> f32,
    pub(super) hold_math: &'a dyn Fn(),
    pub(super) copied: &'a dyn Fn() -> u64,
    pub(super) diagram_open_id: &'a dyn Fn() -> Option<u64>,
    pub(super) store: &'a dyn Fn(CacheWrite, u64, usize, bool),
    pub(super) build: &'a dyn Fn(&[Step<'_>], &[ThoughtStreamMeta], bool, bool, bool, f32) -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn memo_thought_row(
    spec: &RowSpec,
    p: &Pal,
    t: &Transcript,
    ctx: &TimelineRowCtx,
    turn_cx: TurnStamp<'_>,
    shell: Option<RowShell<'_>>,
    cache: Option<CacheWrite>,
    start: usize,
    pt: f32,
    live: bool,
    thinking: bool,
    group: &[Loc],
    expanded: &Disclosures,
    hooks: &ThoughtRowHooks<'_>,
) -> Option<El> {
    let (first, last) = group.first().zip(group.last())?;
    let range = start + first.entry as usize..start + last.entry as usize + 1;
    let slice = &t.messages[start..range.end];
    let default_open = ctx.detail.expanded(Category::Thinking);
    let steps = steps_from_locs(group, slice, ctx.script_diffs)?;
    let Some(Step::Thought { msg, index, .. }) = steps.first() else {
        return None;
    };
    let (msg, index) = (*msg, *index);
    let (open, shutting, settled_open) = if expanded.none_touched() {
        (default_open, false, default_open)
    } else {
        crate::disclosure::with_thought_key(msg, index, |rkey| {
            let o = disc_open(expanded, rkey, default_open);
            (o, !o && disc_shutting(expanded, rkey), o && expanded.is_settled_open(rkey, default_open))
        })
    };
    let pace = ReasoningPace::from_disclosure(settled_open, shutting);
    let (mut has_math, mut has_mermaid) = (false, false);
    let mut stream_meta = Vec::new();
    let mut streaming_meta: Option<ThoughtStreamMeta> = None;
    let content_hash = if open || shutting {
        let mut h = DefaultHasher::new();
        1u8.hash(&mut h);
        for (i, (st, loc)) in steps.iter().zip(group.iter()).enumerate() {
            if let Step::Thought {
                msg,
                index,
                body,
                took_ms,
                started,
            } = st
            {
                let part_streaming = live && took_ms.is_none();
                if !part_streaming && body.is_settled() {
                    let m = body.may_have_math();
                    let d = body.may_have_mermaid();
                    has_math |= m;
                    has_mermaid |= d;
                    (
                        0u8,
                        msg,
                        index,
                        body.len(),
                        body.content_hash(),
                        m,
                        d,
                        took_ms,
                        started,
                    )
                        .hash(&mut h);
                } else {
                    let cow = body.as_cow();
                    let (scan, meta) = (hooks.reasoning_scan)(
                        start + loc.entry as usize,
                        loc.part as usize,
                        msg,
                        cow.as_ref(),
                        part_streaming,
                        pace,
                    );
                    has_math |= scan.has(FLAG_MATH);
                    has_mermaid |= scan.has(FLAG_MERMAID);
                    if part_streaming {
                        streaming_meta = Some(meta);
                    }
                    let shown_len = if shutting {
                        meta.paced.unwrap_or(body.len())
                    } else {
                        body.len()
                    };
                    (
                        1u8,
                        msg,
                        index,
                        scan.hash,
                        shown_len,
                        meta.paced,
                        meta.reveal.to_bits(),
                        meta.release_floor,
                        meta.trim.map(f32::to_bits),
                        took_ms,
                        started,
                    )
                        .hash(&mut h);
                    stream_meta.resize(i, ThoughtStreamMeta::default());
                    stream_meta.push(meta);
                }
            }
        }
        if has_math {
            (hooks.hold_math)();
        }
        h.finish()
    } else {
        hash::closed_thought_hash(&steps, msg, index, live, thinking)
    };
    let row_streaming = live && settled_open && !shutting && streaming_meta.is_some();
    let release_floor = streaming_meta.is_some_and(|m| m.release_floor);
    let adaptive = streaming_meta.is_some_and(|m| m.trim.is_some_and(|t| t > 0.0)) && !release_floor;
    let room = if row_streaming { (hooks.stream_room)() } else { 0.0 };
    let copied = (open || shutting).then(|| (hooks.copied)());
    let ver_hash = hash::hash_thought_ver(hash::ThoughtVerInputs {
        turn_cx,
        content_hash,
        group,
        flags: [live, thinking, open, shutting, row_streaming],
        pt,
        fade: ctx.fade,
        copied,
        math_ver: has_math.then(|| row_height::math_row_version_tracked(&spec.key)),
        mermaid_ver: has_mermaid.then(|| {
            (
                (hooks.diagram_open_id)(),
                rune_kit::mermaid::web_ready_generation(),
            )
        }),
        stream_ver: row_streaming.then_some((adaptive, release_floor, room.to_bits(), ctx.experiments_ver)),
    });
    if let Some(w) = cache
        && !live
    {
        (hooks.store)(w, ver_hash, range.end, has_math);
    }
    Some(spec.memo_row_hashed(p, shell, ver_hash, || {
        let build = || (hooks.build)(&steps, &stream_meta, row_streaming, adaptive, release_floor, room);
        if has_math {
            rune_kit::math::collect(&spec.key, build)
        } else {
            build()
        }
    }))
}

pub(super) struct CallsRowHooks<'a> {
    pub(super) aux: &'a dyn Fn(&[Step<'_>]) -> ToolsAuxStamp<'a>,
    pub(super) has_open_fallback: &'a dyn Fn(&[Step<'_>]) -> bool,
    pub(super) script_file_ver: &'a dyn Fn() -> u64,
    pub(super) detail_of: &'a dyn Fn(Range<usize>) -> u64,
    pub(super) store: &'a dyn Fn(CacheWrite, u64, usize, Option<u64>, &[Step<'_>]),
    pub(super) build: &'a dyn Fn(
        &[Step<'_>],
        bool,
        &HashMap<String, crate::tools::script::ScriptOutputMeta<&str>>,
    ) -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn memo_calls_row(
    spec: &RowSpec,
    p: &Pal,
    t: &Transcript,
    ctx: &TimelineRowCtx,
    turn_cx: TurnStamp<'_>,
    shell: Option<RowShell<'_>>,
    cache: Option<CacheWrite>,
    start: usize,
    pt: f32,
    (live, flat_exec, transcript_media): (bool, bool, bool),
    ckind: turns::Calls,
    after_changes: bool,
    script_loc: Option<Loc>,
    group: &[Loc],
    hooks: &CallsRowHooks<'_>,
) -> Option<El> {
    let (first, last) = group.first().zip(group.last())?;
    let lo_entry = script_loc.map_or(first.entry, |sl| sl.entry.min(first.entry));
    let hi_entry = script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
    let range = start + lo_entry as usize..start + hi_entry as usize + 1;
    let slice = &t.messages[start..range.end];
    let steps = steps_from_locs(group, slice, ctx.script_diffs)?;
    let after = flat_exec && after_changes;
    let eff_script = script_loc.filter(|_| flat_exec);
    let aux = (hooks.aux)(&steps);
    let tool_media_ver =
        transcript_media.then(|| crate::media::turn::tool_media_stamp(t, start, ctx.media_cfg));
    let script_file_ver = (ckind == turns::Calls::Files && (hooks.has_open_fallback)(&steps))
        .then(|| (hooks.script_file_ver)());
    let ver_hash = hash::hash_calls_ver(hash::CallsVerInputs {
        turn_cx,
        detail_hash: (hooks.detail_of)(range.clone()),
        group,
        ckind,
        after,
        eff_script,
        live,
        pt,
        aux,
        tool_media_ver,
        script_file_ver,
    });
    if let Some(w) = cache
        && !live
    {
        let dep_end = if transcript_media {
            stamp_cache::turn_dep_end(t, start)
        } else {
            range.end
        };
        (hooks.store)(w, ver_hash, dep_end, script_file_ver, &steps);
    }
    Some(spec.memo_row_hashed(p, shell, ver_hash, || {
        hash::with_calls_output_after(eff_script, slice, ctx.script_diffs, &steps, |out_after| {
            (hooks.build)(&steps, after, out_after)
        })
    }))
}
