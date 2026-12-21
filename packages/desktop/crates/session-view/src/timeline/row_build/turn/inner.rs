//! Non-generic per-arm orchestration, hashing, and memo-row wiring outlined from [`super`].

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::{ToolPayload, ToolStatus, Transcript};
use rune::{El, col};

use super::super::super::group_hash::plan::Dependencies;
use super::super::super::group_hash::{
    RowMemoContext, SubagentRowStamp, ToolsAuxStamp, TurnStamp, extra_after_for, steps_from_locs,
};
use super::super::super::row_height::{self, FLAG_FENCE, FLAG_MATH, FLAG_MERMAID, TextScan};
use super::super::super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::super::super::{GroupLocs, Projection, RowSpec, TurnRow, TurnRowKind};
use super::super::RowShell;
use super::super::stream_key::ReasoningPace;
use super::TurnSpan;
use super::hash;
use crate::detail::Category;
use crate::disclosure::{Disclosure, Disclosures};
use crate::palette::Pal;
use crate::style::ThoughtStreamMeta;
use crate::tools::script::ScriptOutputMeta;
use crate::turns::plan::GroupPlan;
use crate::turns::{self, Loc, Step};

pub(super) type GroupOpenAux = (Rc<Dependencies>, u64);
pub(super) type ScriptOutputs<'a> = HashMap<String, ScriptOutputMeta<&'a str>>;

pub(super) struct TurnCall<'a> {
    pub(super) spec: &'a RowSpec,
    pub(super) t: &'a Transcript,
    pub(super) proj: &'a Projection,
    pub(super) ctx: &'a TimelineRowCtx,
    pub(super) cx: RowMemoContext<'a>,
    pub(super) shell: Option<RowShell<'a>>,
    pub(super) cache: Option<CacheWrite>,
    pub(super) span: TurnSpan,
}

pub(super) struct StorePlain {
    pub(super) write: CacheWrite,
    pub(super) ver_hash: u64,
    pub(super) dep_end: usize,
    pub(super) math: bool,
}

pub(super) struct StoreCalls {
    pub(super) write: CacheWrite,
    pub(super) ver_hash: u64,
    pub(super) dep_end: usize,
    pub(super) script_file_ver: Option<u64>,
}

pub(super) struct ReasoningScanArgs<'a> {
    pub(super) mi: usize,
    pub(super) pi: usize,
    pub(super) msg: &'a str,
    pub(super) body: &'a str,
    pub(super) part_streaming: bool,
    pub(super) pace: ReasoningPace,
}

pub(super) struct ThoughtBuildArgs {
    pub(super) live: bool,
    pub(super) thinking: bool,
    pub(super) row_streaming: bool,
    pub(super) adaptive: bool,
    pub(super) release_floor: bool,
    pub(super) room: f32,
}

pub(super) struct CallsBuildArgs {
    pub(super) kind: turns::Calls,
    pub(super) live: bool,
    pub(super) after: bool,
}

pub(super) struct GroupFallbackArgs {
    pub(super) end: usize,
    pub(super) turn_live: bool,
    pub(super) flat_exec: bool,
    pub(super) block: usize,
}

pub(super) trait TurnRowOps: 'static {
    fn expanded(&self) -> &Disclosures;
    fn transcript_media(&self) -> bool;
    fn resolve_plan(&self, c: &TurnCall<'_>, group: &Rc<GroupLocs>, flags: [bool; 3]) -> Option<Rc<GroupPlan>>;
    fn new_deps(&self, session: &str, steps: &[Step<'_>]) -> Dependencies;
    fn hold_math(&self);
    fn deps_stamp(&self, deps: &Dependencies, session: &str, key: &str) -> u64;
    fn slice_hash(&self, c: &TurnCall<'_>, detailed: bool, has_group: bool, range: Range<usize>) -> u64;
    fn tile_ver(&self, c: &TurnCall<'_>, row_key: &str, open: bool, group: &[Loc], range_end: usize) -> Option<u64>;
    fn group_settling(&self, key: &str, closed_hash: Option<u64>) -> bool;
    fn hdr_stamp(&self, session: &str, disclosure: &str, mounted: bool) -> (u64, u64);
    fn store_group(&self, c: &TurnCall<'_>, write: CacheWrite, ver_hash: u64, dep_end: usize, aux: Option<GroupOpenAux>);
    fn build_planned(&self, c: &TurnCall<'_>, p: &Pal, plan: &Rc<GroupPlan>, range: Range<usize>, live: bool) -> El;
    fn build_group(&self, c: &TurnCall<'_>, p: &Pal, steps: &[Step<'_>], group: &[Loc], range: Range<usize>, extra: (&HashSet<&str>, bool)) -> El;
    fn build_fallback(&self, c: &TurnCall<'_>, p: &Pal, g: GroupFallbackArgs) -> El;
    fn wrap(&self, spec: &RowSpec, el: El) -> El;
    fn build_events(&self, c: &TurnCall<'_>, p: &Pal, steps: &[Step<'_>]) -> El;
    fn subagent_row_stamp(&self, session: &str, step: &Step<'_>) -> SubagentRowStamp;
    fn is_subagent_running(&self, c: &TurnCall<'_>, step: &Step<'_>, sub: &SubagentRowStamp) -> bool;
    fn build_subagent(&self, c: &TurnCall<'_>, p: &Pal, step: &Step<'_>, block: usize) -> El;
    fn tool_row_action_version(&self, id: &str) -> u64;
    fn session_directory(&self, session: &str) -> Option<&str>;
    fn copied_stamp(&self) -> u64;
    fn code_blocks_version(&self) -> u64;
    fn store_plain(&self, c: &TurnCall<'_>, a: StorePlain, action_id: Option<&str>);
    fn build_question(&self, c: &TurnCall<'_>, p: &Pal, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El;
    fn build_secret(&self, c: &TurnCall<'_>, p: &Pal, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El;
    fn reasoning_scan(&self, c: &TurnCall<'_>, a: &ReasoningScanArgs<'_>) -> (TextScan, ThoughtStreamMeta);
    fn diagram_open_id(&self) -> Option<u64>;
    fn build_thought(&self, c: &TurnCall<'_>, p: &Pal, steps: &[Step<'_>], meta: &[ThoughtStreamMeta], a: ThoughtBuildArgs) -> El;
    fn tools_aux(&self, cx: RowMemoContext<'_>, steps: &[Step<'_>]) -> ToolsAuxStamp<'_>;
    fn has_open_fallback(&self, session: &str, steps: &[Step<'_>]) -> bool;
    fn script_file_version(&self, session: &str) -> u64;
    fn store_calls(&self, c: &TurnCall<'_>, a: StoreCalls, steps: &[Step<'_>]);
    fn build_calls(&self, c: &TurnCall<'_>, p: &Pal, steps: &[Step<'_>], a: CallsBuildArgs, out_after: &ScriptOutputs<'_>) -> El;
}

const _: Option<&dyn TurnRowOps> = None;

struct GroupMeta<'a> {
    end: usize,
    turn_live: bool,
    live: bool,
    flat_exec: bool,
    block: usize,
    after_changes: bool,
    group: &'a Rc<GroupLocs>,
    has_fold: bool,
}

struct CallsMeta<'a> {
    live: bool,
    flat_exec: bool,
    ckind: turns::Calls,
    after_changes: bool,
    script_loc: Option<Loc>,
    group: &'a [Loc],
}

#[inline]
fn disc_open(expanded: &Disclosures, key: &str, default: bool) -> bool {
    expanded.get(key).map_or(default, Disclosure::is_open)
}

#[inline]
fn disc_shutting(expanded: &Disclosures, key: &str) -> bool {
    matches!(expanded.get(key), Some(Disclosure::Shutting { .. }))
}

#[inline(never)]
pub(super) fn memo_turn_row(
    s: &dyn TurnRowOps,
    p: &Pal,
    c: &TurnCall<'_>,
    row: &TurnRow,
) -> Option<El> {
    let TurnSpan { start, end, .. } = c.span;
    let block = row.block as usize;
    let (end, turn_live) = c.proj.turn_bounds(start, end, row.live);
    let live = turn_live && row.live;
    let flat_exec = c.ctx.script_diffs && !c.ctx.flatten_cm;
    let turn_cx = c.ctx.turn(c.cx.base);
    match &row.kind {
        TurnRowKind::Group { after_changes, group, fold } => memo_group_row(
            s,
            p,
            c,
            turn_cx,
            GroupMeta {
                end,
                turn_live,
                live,
                flat_exec,
                block,
                after_changes: *after_changes,
                group,
                has_fold: fold.is_some(),
            },
        ),
        TurnRowKind::Events { group } => memo_events_row(s, p, c, turn_cx, live, group),
        TurnRowKind::Subagent { loc: at } => {
            memo_subagent_row(s, p, c, turn_cx, *at, (block, turn_live))
        }
        TurnRowKind::Question { loc: at } => memo_question_row(s, p, c, turn_cx, live, *at),
        TurnRowKind::Secret { loc: at } => {
            if let (_, Some(Step::Tool { id, status, payload, .. })) =
                hash::step_at(c.t, start, *at, c.ctx.script_diffs)
            {
                return Some(s.build_secret(c, p, id, status, payload));
            }
            None
        }
        TurnRowKind::Thought { thinking, group } => {
            memo_thought_row(s, p, c, turn_cx, (live, *thinking), group)
        }
        TurnRowKind::Calls { kind: ckind, after_changes, script_loc, group } => memo_calls_row(
            s,
            p,
            c,
            turn_cx,
            CallsMeta {
                live,
                flat_exec,
                ckind: *ckind,
                after_changes: *after_changes,
                script_loc: *script_loc,
                group,
            },
        ),
        _ => None,
    }
}

fn memo_group_row(
    s: &dyn TurnRowOps,
    p: &Pal,
    c: &TurnCall<'_>,
    turn_cx: TurnStamp<'_>,
    g: GroupMeta<'_>,
) -> Option<El> {
    let TurnSpan { start, pt, .. } = c.span;
    let fade = c.ctx.fade;
    let (detail, script_diffs) = (c.ctx.detail, c.ctx.script_diffs);
    let expanded = s.expanded();
    let disclosure = c.spec.disclosure();
    let open = disc_open(
        expanded,
        &disclosure,
        disclosure.starts_with("r-") && detail.expanded(Category::Thinking),
    );
    let shutting = !open && disc_shutting(expanded, &disclosure);
    let after = g.flat_exec && g.after_changes;
    let range = g
        .group
        .first()
        .zip(g.group.last())
        .map_or(start..g.end, |(f, l)| {
            start + f.entry as usize..start + l.entry as usize + 1
        });
    let mounted = open || shutting;
    let plan = if mounted && !g.has_fold {
        s.resolve_plan(c, g.group, [g.live, after, mounted])
    } else {
        None
    };
    // A thought-only or work-only group draws its own disclosure, not a virtual list.
    let special = if mounted && g.has_fold && !g.group.is_empty() {
        steps_from_locs(g.group, &c.t.messages[start..range.end], script_diffs)
    } else {
        None
    };
    if !mounted || plan.is_some() || special.is_some() {
        let deps = plan.as_ref().map(|pl| pl.deps.clone()).or_else(|| {
            special
                .as_ref()
                .map(|steps| Rc::new(s.new_deps(&c.t.session, steps)))
        });
        let open_aux = deps.map(|deps| {
            if deps.math {
                s.hold_math();
            }
            let stamp = s.deps_stamp(&deps, &c.t.session, &c.spec.key);
            (deps, stamp)
        });
        let slice_hash = s.slice_hash(c, open || shutting, !g.group.is_empty(), range.clone());
        let tile_ver = (!g.group.is_empty() && disclosure.contains(":events:"))
            .then(|| s.tile_ver(c, &disclosure, mounted, g.group, range.end))
            .flatten();
        let closed_hash = (!open && !shutting).then_some(slice_hash);
        if g.live && let Some(sh) = closed_hash {
            turns::note_live_slice(&c.spec.key, sh);
        }
        let label_settling = !g.live && s.group_settling(&c.spec.key, closed_hash);
        let settling_tail = open && expanded.is_settling_tail(&disclosure);
        let hdr_stamp = s.hdr_stamp(&c.t.session, &disclosure, mounted);
        let ver_hash = hash::hash_group_ver(hash::GroupVerInputs {
            turn_cx,
            slice_hash,
            span_if_mounted: (open || shutting).then(|| {
                match c
                    .t
                    .messages
                    .get(start)
                    .map(opencode_kit::model::Message::id)
                    .filter(|id| !id.is_empty())
                {
                    Some(id) if !g.group.is_empty() => {
                        hash::MountedSpan::ById(id, range.end.saturating_sub(start))
                    }
                    _ => hash::MountedSpan::ByRange(start, range.end),
                }
            }),
            empty_block: g.group.is_empty().then_some(g.block),
            digest: g.group.digest,
            hdr_stamp,
            flags: [
                g.live,
                label_settling,
                open,
                shutting,
                after,
                settling_tail,
                c.ctx.springing,
                mounted && c.ctx.assistive && cfg!(not(target_arch = "wasm32")),
            ],
            tail_skip: expanded.opening_tail_skip(&disclosure),
            tail_until_bits: expanded.opening_tail_until(&disclosure).map(f64::to_bits),
            floats: [pt.to_bits(), fade.to_bits(), c.ctx.fold_bounce_bits],
            open_stamp: open_aux.as_ref().map(|(_, stamp)| *stamp),
            tile_ver,
        });
        if let Some(w) = c.cache
            && !g.live
            && !label_settling
            && !settling_tail
            && !g.group.is_empty()
            && !disclosure.contains(":events:")
            && open_aux.as_ref().is_none_or(|(d, _)| !d.skip_stamp_cache())
        {
            s.store_group(c, w, ver_hash, range.end, open_aux);
        }
        return Some(c.spec.memo_row_hashed(p, c.shell, ver_hash, || {
            // A closed row only looks for its old heading on an actual memo miss.
            let plan = if !mounted && !g.has_fold {
                s.resolve_plan(c, g.group, [g.live, after, mounted])
            } else {
                plan
            };
            if let Some(plan) = plan {
                return s.build_planned(c, p, &plan, start..range.end, g.live);
            }
            if !g.group.is_empty()
                && let Some(steps) = special.or_else(|| {
                    steps_from_locs(g.group, &c.t.messages[start..range.end], script_diffs)
                })
            {
                let extra_after = extra_after_for(&steps, after);
                return s.build_group(c, p, &steps, g.group, start..range.end, (&extra_after, g.live));
            }
            s.build_fallback(
                c,
                p,
                GroupFallbackArgs {
                    end: g.end,
                    turn_live: g.turn_live,
                    flat_exec: g.flat_exec,
                    block: g.block,
                },
            )
        }));
    }
    None
}

fn memo_events_row(
    s: &dyn TurnRowOps,
    p: &Pal,
    c: &TurnCall<'_>,
    turn_cx: TurnStamp<'_>,
    live: bool,
    group: &[Loc],
) -> Option<El> {
    let TurnSpan { start, pt, .. } = c.span;
    let (first, last) = group.first().zip(group.last())?;
    let range = start + first.entry as usize..start + last.entry as usize + 1;
    let expanded = s.expanded();
    let open = expanded.contains(&c.spec.key);
    let shutting = !open && disc_shutting(expanded, &c.spec.key);
    let sub_stamp = expanded.stamp_parts(&c.spec.key, ":", "");
    let tile_ver = s.tile_ver(c, &c.spec.key, open || shutting, group, range.end);
    let slice_hash = s.slice_hash(c, false, true, range.clone());
    let ver_hash =
        hash::hash_events_ver(turn_cx, slice_hash, group, pt, [open, shutting], tile_ver);
    if let Some(write) = c.cache
        && !live
        && !c.ctx.tiles()
        && !open
        && !shutting
        && sub_stamp == 0
        && !expanded.any_shutting_parts(&c.spec.key, ":item-", "")
        && !expanded.any_shutting_parts(&c.spec.key, ":solo:", "")
        && !c.t.messages.get(start..range.end).is_none_or(|m| {
            super::super::super::group_hash::has_started_shell(m, group, c.ctx.script_diffs)
        })
    {
        s.store_plain(c, StorePlain { write, ver_hash, dep_end: range.end, math: false }, None);
    }
    Some(c.spec.memo_row_hashed(p, c.shell, ver_hash, || {
        let Some(steps) =
            steps_from_locs(group, &c.t.messages[start..range.end], c.ctx.script_diffs)
        else {
            return s.wrap(c.spec, col());
        };
        s.build_events(c, p, &steps)
    }))
}

fn memo_subagent_row(
    s: &dyn TurnRowOps,
    p: &Pal,
    c: &TurnCall<'_>,
    turn_cx: TurnStamp<'_>,
    at: Loc,
    (block, turn_live): (usize, bool),
) -> Option<El> {
    let TurnSpan { start, pt, .. } = c.span;
    let (mi, Some(step)) = hash::step_at(c.t, start, at, c.ctx.script_diffs) else {
        return None;
    };
    let detail_h = s.slice_hash(c, true, false, mi..mi + 1);
    let sub = s.subagent_row_stamp(&c.t.session, &step);
    let can_store = c.cache.is_some() && !turn_live && !s.is_subagent_running(c, &step, &sub);
    let ver = (turn_cx, detail_h, at, sub, pt.to_bits());
    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_SUBAGENT, ver);
    let el = c.spec.memo_row_hashed(p, c.shell, ver_hash, || s.build_subagent(c, p, &step, block));
    if can_store && let Some(write) = c.cache {
        s.store_plain(c, StorePlain { write, ver_hash, dep_end: mi + 1, math: false }, None);
    }
    Some(el)
}

fn memo_question_row(
    s: &dyn TurnRowOps,
    p: &Pal,
    c: &TurnCall<'_>,
    turn_cx: TurnStamp<'_>,
    live: bool,
    at: Loc,
) -> Option<El> {
    let TurnSpan { start, pt, .. } = c.span;
    let (mi, Some(Step::Tool { id, status, payload, .. })) =
        hash::step_at(c.t, start, at, c.ctx.script_diffs)
    else {
        return None;
    };
    let expanded = s.expanded();
    let open_shutting = expanded.open_and_shutting_prefixed("question-", id, true);
    let ver_hash = hash::hash_question_ver(hash::QuestionVerInputs {
        turn_cx,
        detail_hash: s.slice_hash(c, true, false, mi..mi + 1),
        at,
        open_shutting,
        tool_stamp: expanded.stamp_parts("tool:", id, ""),
        pt,
        action_ver: s.tool_row_action_version(id),
        session_dir: s.session_directory(&c.t.session),
        copied: s.copied_stamp(),
    });
    if let Some(write) = c.cache
        && !live
    {
        s.store_plain(c, StorePlain { write, ver_hash, dep_end: mi + 1, math: false }, Some(id));
    }
    Some(c.spec.memo_row_hashed(p, c.shell, ver_hash, || {
        s.build_question(c, p, id, status, payload)
    }))
}

fn memo_thought_row(
    s: &dyn TurnRowOps,
    p: &Pal,
    c: &TurnCall<'_>,
    turn_cx: TurnStamp<'_>,
    (live, thinking): (bool, bool),
    group: &[Loc],
) -> Option<El> {
    let TurnSpan { start, pt, .. } = c.span;
    let (first, last) = group.first().zip(group.last())?;
    let range = start + first.entry as usize..start + last.entry as usize + 1;
    let slice = &c.t.messages[start..range.end];
    let default_open = c.ctx.detail.expanded(Category::Thinking);
    let steps = steps_from_locs(group, slice, c.ctx.script_diffs)?;
    let Some(Step::Thought { msg, index, .. }) = steps.first() else {
        return None;
    };
    let (msg, index) = (*msg, *index);
    let expanded = s.expanded();
    let (open, shutting, settled_open) = if expanded.none_touched() {
        (default_open, false, default_open)
    } else {
        crate::disclosure::with_thought_key(msg, index, |rkey| {
            let o = disc_open(expanded, rkey, default_open);
            (
                o,
                !o && disc_shutting(expanded, rkey),
                o && expanded.is_settled_open(rkey, default_open),
            )
        })
    };
    let pace = ReasoningPace::from_disclosure(settled_open, shutting);
    let (mut has_math, mut has_mermaid, mut has_fence) = (false, false, false);
    let mut stream_meta = Vec::new();
    let mut streaming_meta: Option<ThoughtStreamMeta> = None;
    let content_hash = if open || shutting {
        let mut h = DefaultHasher::new();
        1u8.hash(&mut h);
        for (i, (st, loc)) in steps.iter().zip(group.iter()).enumerate() {
            if let Step::Thought { msg, index, body, took_ms, started } = st {
                let part_streaming = live && took_ms.is_none();
                if !part_streaming && body.is_settled() {
                    let m = body.may_have_math();
                    let d = body.may_have_mermaid();
                    has_math |= m;
                    has_mermaid |= d;
                    has_fence |= body.may_have_fence();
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
                    let (scan, meta) = s.reasoning_scan(
                        c,
                        &ReasoningScanArgs {
                            mi: start + loc.entry as usize,
                            pi: loc.part as usize,
                            msg,
                            body: cow.as_ref(),
                            part_streaming,
                            pace,
                        },
                    );
                    has_math |= scan.has(FLAG_MATH);
                    has_mermaid |= scan.has(FLAG_MERMAID);
                    has_fence |= scan.has(FLAG_FENCE);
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
            s.hold_math();
        }
        h.finish()
    } else {
        hash::closed_thought_hash(&steps, msg, index, live, thinking)
    };
    let row_streaming = live && settled_open && !shutting && streaming_meta.is_some();
    let release_floor = streaming_meta.is_some_and(|m| m.release_floor);
    let adaptive =
        streaming_meta.is_some_and(|m| m.trim.is_some_and(|t| t > 0.0)) && !release_floor;
    let room = if row_streaming {
        c.spec.stream_room(c.proj)
    } else {
        0.0
    };
    let copied = (open || shutting).then(|| s.copied_stamp());
    let ver_hash = hash::hash_thought_ver(hash::ThoughtVerInputs {
        turn_cx,
        content_hash,
        group,
        flags: [
            live,
            thinking,
            open,
            shutting,
            row_streaming,
            (open || shutting) && c.ctx.assistive && cfg!(not(target_arch = "wasm32")),
        ],
        pt,
        fade: c.ctx.fade,
        copied,
        code_blocks_ver: has_fence.then(|| s.code_blocks_version()),
        math_ver: has_math.then(|| row_height::math_row_version_tracked(&c.spec.key)),
        mermaid_ver: has_mermaid.then(|| {
            (
                s.diagram_open_id(),
                rune_kit::mermaid::web_ready_generation(),
            )
        }),
        stream_ver: row_streaming
            .then_some((adaptive, release_floor, room.to_bits(), c.ctx.experiments_ver)),
    });
    if let Some(write) = c.cache
        && !live
    {
        s.store_plain(c, StorePlain { write, ver_hash, dep_end: range.end, math: has_math }, None);
    }
    Some(c.spec.memo_row_hashed(p, c.shell, ver_hash, || {
        let build = || {
            s.build_thought(
                c,
                p,
                &steps,
                &stream_meta,
                ThoughtBuildArgs {
                    live,
                    thinking,
                    row_streaming,
                    adaptive,
                    release_floor,
                    room,
                },
            )
        };
        if has_math {
            rune_kit::math::collect(&c.spec.key, build)
        } else {
            build()
        }
    }))
}

fn memo_calls_row(
    s: &dyn TurnRowOps,
    p: &Pal,
    c: &TurnCall<'_>,
    turn_cx: TurnStamp<'_>,
    m: CallsMeta<'_>,
) -> Option<El> {
    let TurnSpan { start, pt, .. } = c.span;
    let transcript_media = s.transcript_media();
    let (first, last) = m.group.first().zip(m.group.last())?;
    let lo_entry = m.script_loc.map_or(first.entry, |sl| sl.entry.min(first.entry));
    let hi_entry = m.script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
    let range = start + lo_entry as usize..start + hi_entry as usize + 1;
    let slice = &c.t.messages[start..range.end];
    let steps = steps_from_locs(m.group, slice, c.ctx.script_diffs)?;
    let after = m.flat_exec && m.after_changes;
    let eff_script = m.script_loc.filter(|_| m.flat_exec);
    let aux = s.tools_aux(c.cx, &steps);
    let tool_media_ver =
        transcript_media.then(|| crate::media::turn::tool_media_stamp(c.t, start, c.ctx.media_cfg));
    let script_file_ver = (m.ckind == turns::Calls::Files && s.has_open_fallback(&c.t.session, &steps))
        .then(|| s.script_file_version(&c.t.session));
    let ver_hash = hash::hash_calls_ver(hash::CallsVerInputs {
        turn_cx,
        detail_hash: s.slice_hash(c, true, false, range.clone()),
        group: m.group,
        ckind: m.ckind,
        after,
        eff_script,
        live: m.live,
        pt,
        aux,
        tool_media_ver,
        script_file_ver,
    });
    if let Some(write) = c.cache
        && !m.live
        && !steps.iter().filter_map(Step::tool_ref).any(|t| {
            matches!(t.name, "shell" | "bash")
                && crate::tools::shell_follow(
                    &crate::tools::Call::from_payload(t.id, t.name, t.status, t.payload),
                    |_| false,
                )
                .is_some()
        })
    {
        let dep_end = if transcript_media {
            stamp_cache::turn_dep_end(c.t, start)
        } else {
            range.end
        };
        s.store_calls(c, StoreCalls { write, ver_hash, dep_end, script_file_ver }, &steps);
    }
    Some(c.spec.memo_row_hashed(p, c.shell, ver_hash, || {
        hash::with_calls_output_after(eff_script, slice, c.ctx.script_diffs, &steps, |out_after| {
            s.build_calls(
                c,
                p,
                &steps,
                CallsBuildArgs { kind: m.ckind, live: m.live, after },
                out_after,
            )
        })
    }))
}
