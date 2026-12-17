//! Non-generic hashing and step-resolution helpers outlined from [`super::turn`].

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{Message, Transcript};

use super::super::super::entries_for;
use super::super::super::group_hash::{ToolsAuxStamp, TurnStamp, steps_from_locs};
use super::super::super::stamp_cache;
use crate::detail::Detail;
use crate::turns::{self, Block, Step};

pub(super) fn with_calls_output_after<'a, R>(
    script_loc: Option<turns::Loc>,
    slice: &'a [Message],
    script_diffs: bool,
    steps: &[Step<'a>],
    f: impl FnOnce(&HashMap<String, crate::tools::script::ScriptOutputMeta<&str>>) -> R,
) -> R {
    let script_step = script_loc.and_then(|sl| sl.step(slice, script_diffs));
    let out_after = match &script_step {
        Some(st) => turns::output_after_from_script(st, steps),
        None => HashMap::new(),
    };
    f(&out_after)
}

pub(super) fn step_at<'a>(
    t: &'a Transcript,
    start: usize,
    at: turns::Loc,
    script_diffs: bool,
) -> (usize, Option<Step<'a>>) {
    let mi = start + at.entry as usize;
    (
        mi,
        at.step(
            &t.messages[start..(mi + 1).min(t.messages.len())],
            script_diffs,
        ),
    )
}

pub(super) fn steps_through_last<'a>(
    t: &'a Transcript,
    start: usize,
    group: &[turns::Loc],
    script_diffs: bool,
) -> Option<(usize, Vec<Step<'a>>)> {
    let end = start + group.last()?.entry as usize + 1;
    steps_from_locs(group, &t.messages[start..end], script_diffs).map(|steps| (end, steps))
}

/// Prepend-stable identity for an open/shutting group's slice (falls back to raw range when empty).
#[derive(Clone, Copy, Hash)]
pub(super) enum MountedSpan<'a> {
    ById(&'a str, usize),
    ByRange(usize, usize),
}

pub(super) struct GroupVerInputs<'a, 'b> {
    pub(super) turn_cx: TurnStamp<'a>,
    pub(super) slice_hash: u64,
    pub(super) span_if_mounted: Option<MountedSpan<'b>>,
    pub(super) empty_block: Option<usize>,
    pub(super) digest: u64,
    pub(super) hdr_stamp: (u64, u64),
    pub(super) flags: [bool; 8],
    pub(super) tail_skip: Option<usize>,
    pub(super) tail_until_bits: Option<u64>,
    pub(super) floats: [u32; 3],
    pub(super) open_stamp: Option<u64>,
    pub(super) tile_ver: Option<u64>,
}

#[inline(never)]
pub(super) fn hash_group_ver(v: GroupVerInputs<'_, '_>) -> u64 {
    let ver = (
        v.turn_cx,
        v.slice_hash,
        (v.span_if_mounted, v.empty_block, v.digest, v.hdr_stamp),
        (v.flags, v.tail_skip, v.tail_until_bits),
        v.floats,
        (v.open_stamp, v.tile_ver),
    );
    stamp_cache::hash_content_ver(stamp_cache::TAG_GROUP, ver)
}

#[inline(never)]
pub(super) fn hash_events_ver(
    turn_cx: TurnStamp<'_>,
    slice_hash: u64,
    group: &[turns::Loc],
    pt: f32,
    flags: [bool; 2],
    tile_ver: Option<u64>,
) -> u64 {
    stamp_cache::hash_content_ver(
        stamp_cache::TAG_EVENTS,
        (turn_cx, slice_hash, group, pt.to_bits(), (flags, tile_ver)),
    )
}

pub(super) struct QuestionVerInputs<'a> {
    pub(super) turn_cx: TurnStamp<'a>,
    pub(super) detail_hash: u64,
    pub(super) at: turns::Loc,
    pub(super) open_shutting: (bool, bool),
    pub(super) tool_stamp: u64,
    pub(super) pt: f32,
    pub(super) action_ver: u64,
    pub(super) session_dir: Option<&'a str>,
    pub(super) copied: u64,
}

#[inline(never)]
pub(super) fn hash_question_ver(v: QuestionVerInputs<'_>) -> u64 {
    let ver = (
        v.turn_cx,
        v.detail_hash,
        v.at,
        ([v.open_shutting.0, v.open_shutting.1], v.tool_stamp),
        v.pt.to_bits(),
        (v.action_ver, v.session_dir, v.copied),
    );
    stamp_cache::hash_content_ver(stamp_cache::TAG_QUESTION, ver)
}

#[inline(never)]
pub(super) fn closed_thought_hash(
    steps: &[Step<'_>],
    msg: &str,
    index: usize,
    live: bool,
    thinking: bool,
) -> u64 {
    let eff_thinking = live
        && (thinking
            || steps
                .iter()
                .any(|st| matches!(st, Step::Thought { took_ms: None, .. })));
    let took: Option<i64> = steps
        .iter()
        .map(|st| match st {
            Step::Thought { took_ms, .. } => *took_ms,
            _ => None,
        })
        .sum();
    let secs = took
        .filter(|&ms| !eff_thinking && ms >= 1000)
        .map(|ms| (ms as f64 / 1000.0).round() as i64);
    let has_details = steps
        .iter()
        .any(|st| matches!(st, Step::Thought { body, .. } if !body.is_blank()));
    let raw_heading = steps.iter().rev().find_map(|st| match st {
        Step::Thought { body, .. } => body.heading(),
        _ => None,
    });
    let mut h = DefaultHasher::new();
    (
        0u8,
        msg,
        index,
        eff_thinking,
        secs,
        has_details,
        raw_heading,
    )
        .hash(&mut h);
    h.finish()
}

pub(super) struct ThoughtVerInputs<'a> {
    pub(super) turn_cx: TurnStamp<'a>,
    pub(super) content_hash: u64,
    pub(super) group: &'a [turns::Loc],
    pub(super) flags: [bool; 6],
    pub(super) pt: f32,
    pub(super) fade: f32,
    pub(super) copied: Option<u64>,
    pub(super) code_blocks_ver: Option<u64>,
    pub(super) math_ver: Option<u64>,
    pub(super) mermaid_ver: Option<(Option<u64>, u64)>,
    pub(super) stream_ver: Option<(bool, bool, u32, (bool, u32, u32))>,
}

#[inline(never)]
pub(super) fn hash_thought_ver(v: ThoughtVerInputs<'_>) -> u64 {
    let ver = (
        v.turn_cx,
        v.content_hash,
        v.group,
        v.flags,
        [v.pt.to_bits(), v.fade.to_bits()],
        (v.copied, v.code_blocks_ver),
        (v.math_ver, v.mermaid_ver, v.stream_ver),
    );
    stamp_cache::hash_content_ver(stamp_cache::TAG_THOUGHT, ver)
}

pub(super) struct CallsVerInputs<'a> {
    pub(super) turn_cx: TurnStamp<'a>,
    pub(super) detail_hash: u64,
    pub(super) group: &'a [turns::Loc],
    pub(super) ckind: turns::Calls,
    pub(super) after: bool,
    pub(super) eff_script: Option<turns::Loc>,
    pub(super) live: bool,
    pub(super) pt: f32,
    pub(super) aux: ToolsAuxStamp<'a>,
    pub(super) tool_media_ver: Option<u64>,
    pub(super) script_file_ver: Option<u64>,
}

#[inline(never)]
pub(super) fn hash_calls_ver(v: CallsVerInputs<'_>) -> u64 {
    let ver = (
        v.turn_cx,
        v.detail_hash,
        (v.group, v.ckind, v.after, v.eff_script),
        v.live,
        v.pt.to_bits(),
        v.aux,
        (v.tool_media_ver, v.script_file_ver),
    );
    stamp_cache::hash_content_ver(stamp_cache::TAG_CALLS, ver)
}

#[inline(never)]
pub(super) fn fold_span_inner<'a>(
    t: &'a Transcript,
    visible: &'a [Message],
    span: std::ops::Range<usize>,
    detail: &Detail,
    flags: [bool; 4],
) -> Vec<Block<'a>> {
    let [live, stopped, full_codemode, flatten_code_mode] = flags;
    let entries = entries_for(t, visible.len(), &t.messages[span.clone()], detail);
    let phase = turns::Phase::of(&entries, live, span.end == visible.len() && stopped);
    turns::fold_turn(
        (&t.session, span.start),
        &entries,
        phase,
        detail,
        full_codemode,
        flatten_code_mode,
    )
}
