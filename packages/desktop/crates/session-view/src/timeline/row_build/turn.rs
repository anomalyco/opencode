//! Memoized and unmemoized row builders for assistant turn blocks (`RowContent::Turn`).

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{Message, Transcript};
use rune::{El, col};

use super::{RowShell, hold_math_if, stream_key};
use super::super::group_hash::{self, RowMemoContext, extra_after_for, steps_from_locs};
use super::super::row_height::{self, FLAG_MATH, FLAG_MERMAID};
use super::super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::super::{Projection, RowSpec, TurnRow, TurnRowKind, entries_in, footer_text};
use crate::TimelineHost;
use crate::detail::Category;
use crate::palette::Pal;
use crate::turns::{self, Block, Step};

#[derive(Clone, Copy)]
pub(super) struct TurnSpan {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) pt: f32,
}

fn with_calls_output_after<'a, R>(
    script_loc: Option<turns::Loc>,
    slice: &'a [Message],
    script_diffs: bool,
    steps: &[Step<'a>],
    f: impl FnOnce(&HashMap<String, (&str, String)>) -> R,
) -> R {
    let script_step = script_loc.and_then(|sl| sl.step(slice, script_diffs));
    let out_after = match &script_step {
        Some(st) => turns::output_after_from_script(st, steps),
        None => HashMap::new(),
    };
    f(&out_after)
}

fn step_at<'a>(t: &'a Transcript, start: usize, at: turns::Loc, script_diffs: bool) -> (usize, Option<Step<'a>>) {
    let mi = start + at.entry as usize;
    (mi, at.step(&t.messages[start..(mi + 1).min(t.messages.len())], script_diffs))
}

fn steps_through_last<'a>(t: &'a Transcript, start: usize, group: &[turns::Loc], script_diffs: bool) -> Option<(usize, Vec<Step<'a>>)> {
    let end = start + group.last()?.entry as usize + 1;
    steps_from_locs(group, &t.messages[start..end], script_diffs).map(|steps| (end, steps))
}

impl RowSpec {
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    pub(super) fn memo_turn_row<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        proj: &Projection,
        ctx: &TimelineRowCtx,
        cx: &RowMemoContext<'_>,
        shell: Option<RowShell<'_>>,
        cache: Option<CacheWrite>,
        span: TurnSpan,
        row: &TurnRow,
    ) -> Option<El> {
        let TurnSpan { start, end, pt } = span;
        let fade = ctx.fade;
        let block = row.block as usize;
        let (end, turn_live) = proj.turn_bounds(start, end, row.live);
        let live = turn_live && row.live;
        let (detail, script_diffs, flatten_cm) = (ctx.detail, ctx.script_diffs, ctx.flatten_cm);
        let flat_exec = script_diffs && !flatten_cm;
        let turn_cx = ctx.turn(cx.base);
        match &row.kind {
            TurnRowKind::Group { after_changes, group, fold } => {
                let disclosure = self.disclosure();
                let open = crate::disclosure::is_open(s, &disclosure, disclosure.starts_with("r-") && detail.expanded(Category::Thinking));
                let shutting = !open && crate::disclosure::is_shutting(s, &disclosure);
                let after = flat_exec && *after_changes;
                let range = group.first().zip(group.last()).map_or(start..end, |(f, l)| start + f.entry as usize..start + l.entry as usize + 1);
                let mounted = open || shutting;
                let resolve = || group_hash::plan::resolve(s, t, &self.key, start, group, live, after, mounted).map(|p| p.plan);
                let plan = if mounted && fold.is_none() { resolve() } else { None };
                // A thought-only or work-only group draws its own disclosure, not a virtual list.
                let special = if mounted && fold.is_some() && !group.is_empty() {
                    steps_from_locs(group, &t.messages[start..range.end], script_diffs)
                } else { None };
                if !mounted || plan.is_some() || special.is_some() {
                    let deps = plan.as_ref().map(|p| p.deps.clone()).or_else(|| {
                        special.as_ref().map(|steps| std::rc::Rc::new(group_hash::plan::Dependencies::new(s, &t.session, steps)))
                    });
                    let open_aux = deps.map(|deps| {
                        hold_math_if(s, deps.math);
                        let stamp = deps.stamp(s, &t.session, &self.key);
                        (deps, stamp)
                    });
                    let slice_hash = if open || shutting {
                        group_hash::detail_of(s, t, range.clone(), &detail, script_diffs, flatten_cm)
                    } else {
                        group_hash::of(s, t, range.clone(), !group.is_empty(), &detail, script_diffs, flatten_cm)
                    };
                    let tile_ver = (!group.is_empty() && disclosure.contains(":events:"))
                        .then(|| group_hash::events_tile_stamp(s, group, &t.messages[start..range.end], script_diffs))
                        .flatten();
                    let closed_hash = (!open && !shutting).then_some(slice_hash);
                    if live && let Some(sh) = closed_hash { turns::note_live_slice(&self.key, sh); }
                    let label_settling = !live && turns::group_settling(s, &self.key, closed_hash);
                    let settling_tail = open && s.expanded().is_settling_tail(&disclosure);
                    let hdr_stamp = s.ends().recall.marks(&t.session).group_header_stamp(&disclosure, mounted);
                    let ver = (
                        turn_cx,
                        slice_hash,
                        ((open || shutting).then_some((start, range.end)), group.is_empty().then_some(block), group.digest, hdr_stamp),
                        ([live, label_settling, open, shutting, after, settling_tail, ctx.springing], s.expanded().opening_tail_skip(&disclosure), s.expanded().opening_tail_until(&disclosure).map(f64::to_bits)),
                        [pt.to_bits(), fade.to_bits(), ctx.fold_bounce_bits],
                        (open_aux.as_ref().map(|(_, stamp)| stamp), tile_ver),
                    );
                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_GROUP, ver);
                    if let Some(w) = cache && !live && !label_settling && !settling_tail && !group.is_empty() && !(ctx.tiles() && disclosure.contains(":events:")) && open_aux.as_ref().is_none_or(|(d, _)| !d.skip_stamp_cache()) {
                        stamp_cache::store_group(s, t, self, proj, ctx, w, ver_hash, range.end, open_aux);
                    }
                    return Some(self.memo_row_hashed(p, shell, ver_hash, || {
                        // A closed row only looks for its old heading on an actual memo miss.
                        let plan = if !mounted && fold.is_none() { resolve() } else { plan };
                        if let Some(plan) = plan {
                            return self.wrap(s, turns::planned_group(s, p, &t.session, &self.key, &plan, start..range.end, live, fade).pt(pt));
                        }
                        if !group.is_empty()
                            && let Some(steps) = special.or_else(|| steps_from_locs(group, &t.messages[start..range.end], script_diffs))
                        {
                            let extra_after = extra_after_for(&steps, after);
                            return self.wrap(s, turns::group(s, p, &t.session, &self.key, &steps, group, start..range.end, live, fade, &extra_after).pt(pt));
                        }
                        let visible = &t.messages[..t.visible_len(s.session_revert(&t.session))];
                        let blocks = fold_span(s, t, visible, start..end, turn_live);
                        self.wrap_block(s, &t.session, &blocks, block, turn_live, flat_exec, turns::block_row(s, p, &t.session, &blocks, block, start..end, turn_live, fade, pt, flat_exec))
                    }));
                }
            }
            TurnRowKind::Events { group } => {
                if let Some((first, last)) = group.first().zip(group.last()) {
                    let range = start + first.entry as usize..start + last.entry as usize + 1;
                    let open = s.expanded().contains(&self.key);
                    let shutting = !open && crate::disclosure::is_shutting(s, &self.key);
                    let tile_ver = group_hash::events_tile_stamp(s, group, &t.messages[start..range.end], script_diffs);
                    let ver = (turn_cx, group_hash::of(s, t, range.clone(), true, &detail, script_diffs, flatten_cm), group.as_ref(), pt.to_bits(), ([open, shutting], tile_ver));
                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_EVENTS, ver);
                    if let Some(w) = cache && !live && !ctx.tiles() {
                        stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, range.end, false, false, None, Box::new([]));
                    }
                    return Some(self.memo_row_hashed(p, shell, ver_hash, || {
                        let Some(steps) = steps_from_locs(group, &t.messages[start..range.end], script_diffs) else { return self.wrap(s, col()) };
                        self.wrap(s, turns::events_row(s, p, &t.session, &self.key, &steps).pt(pt))
                    }));
                }
            }
            TurnRowKind::Subagent { loc: at } => {
                if let (mi, Some(step)) = step_at(t, start, *at, script_diffs) {
                    let sub_ver = group_hash::subagent_row_stamp(s, &t.session, &step);
                    let ver = (turn_cx, group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm), *at, sub_ver, pt.to_bits());
                    return Some(self.memo_row(p, shell, stamp_cache::TAG_SUBAGENT, ver, || {
                        self.wrap(s, turns::subagent_row(s, p, &t.session, &step, block).pt(pt))
                    }));
                }
            }
            TurnRowKind::Question { loc: at } => {
                if let (mi, Some(Step::Tool { id, status, payload, .. })) = step_at(t, start, *at, script_diffs) {
                    let expanded = s.expanded();
                    let (open, shutting) = expanded.open_and_shutting_prefixed("question-", id, true);
                    let ver = (turn_cx, group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm), *at, ([open, shutting], expanded.stamp_parts("tool:", id, "")), pt.to_bits(), (s.tool_row_action_version(id), s.session_directory(&t.session), crate::copied::stamp(s)));
                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_QUESTION, ver);
                    if let Some(w) = cache && !live {
                        stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, mi + 1, false, false, None, Box::from([Box::<str>::from(id)]));
                    }
                    return Some(self.memo_row_hashed(p, shell, ver_hash, || {
                        self.wrap_question(s, id, status, payload, crate::question_row::view(s, p, &t.session, id, status, payload).pt(pt))
                    }));
                }
            }
            TurnRowKind::Secret { loc: at } => {
                if let (_, Some(Step::Tool { id, status, payload, .. })) = step_at(t, start, *at, script_diffs) {
                    return Some(self.wrap(s, crate::tools::secret::view(s, p, &t.session, id, status, payload).pt(pt)));
                }
            }
            TurnRowKind::Thought { thinking, group } => {
                if let Some((first, last)) = group.first().zip(group.last()) {
                    let range = start + first.entry as usize..start + last.entry as usize + 1;
                    let slice = &t.messages[start..range.end];
                    let default_open = detail.expanded(Category::Thinking);
                    if let Some(steps) = steps_from_locs(group, slice, script_diffs)
                        && let Some(Step::Thought { msg, index, .. }) = steps.first()
                    {
                        let (msg, index) = (*msg, *index);
                        let (open, shutting) = if s.expanded().none_touched() {
                            (default_open, false)
                        } else {
                            let rkey = format!("r-{msg}-{index}");
                            let o = crate::disclosure::is_open(s, &rkey, default_open);
                            (o, !o && crate::disclosure::is_shutting(s, &rkey))
                        };
                        let (mut has_math, mut has_mermaid) = (false, false);
                        let mut stream_meta = Vec::new();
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
                                        (0u8, msg, index, body.len(), body.content_hash(), m, d, took_ms, started).hash(&mut h);
                                    } else {
                                        let cow = body.as_cow();
                                        let (scan, meta) = stream_key::reasoning_scan_and_meta(s, t, start + loc.entry as usize, loc.part as usize, msg, &self.key, cow.as_ref(), part_streaming);
                                        has_math |= scan.has(FLAG_MATH);
                                        has_mermaid |= scan.has(FLAG_MERMAID);
                                        (1u8, msg, index, scan.hash, body.len(), took_ms, started).hash(&mut h);
                                        stream_meta.resize(i, crate::style::ThoughtStreamMeta::default());
                                        stream_meta.push(meta);
                                    }
                                }
                            }
                            hold_math_if(s, has_math);
                            h.finish()
                        } else {
                            let eff_thinking = live && (*thinking || steps.iter().any(|st| matches!(st, Step::Thought { took_ms: None, .. })));
                            let took: Option<i64> = steps.iter().map(|st| match st { Step::Thought { took_ms, .. } => *took_ms, _ => None }).sum();
                            let secs = took.filter(|&ms| !eff_thinking && ms >= 1000).map(|ms| (ms as f64 / 1000.0).round() as i64);
                            let has_details = steps.iter().any(|st| matches!(st, Step::Thought { body, .. } if !body.is_blank()));
                            let raw_heading = steps.iter().rev().find_map(|st| match st { Step::Thought { body, .. } => body.heading(), _ => None });
                            let mut h = DefaultHasher::new();
                            (0u8, msg, index, eff_thinking, secs, has_details, raw_heading).hash(&mut h);
                            h.finish()
                        };
                        let copied = (open || shutting).then(|| crate::copied::stamp(s));
                        let async_ver = (has_math.then(|| row_height::math_row_version_tracked(&self.key)), has_mermaid.then(|| (s.diagrams().open_id(), rune_kit::mermaid::web_ready_generation())));
                        let ver = (turn_cx, content_hash, group.as_ref(), [live, *thinking, open, shutting], [pt.to_bits(), fade.to_bits()], copied, async_ver);
                        let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_THOUGHT, ver);
                        if let Some(w) = cache && !live {
                            stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, range.end, has_math, has_math, None, Box::new([]));
                        }
                        return Some(self.memo_row_hashed(p, shell, ver_hash, || {
                            let build = || self.wrap(s, turns::thought_row_with_stream(s, p, &steps, &stream_meta, live, *thinking, fade, pt));
                            if has_math { rune_kit::math::collect(&self.key, build) } else { build() }
                        }));
                    }
                }
            }
            TurnRowKind::Calls { kind: ckind, after_changes, script_loc, group } => {
                if let Some((first, last)) = group.first().zip(group.last()) {
                    let lo_entry = script_loc.map_or(first.entry, |sl| sl.entry.min(first.entry));
                    let hi_entry = script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
                    let range = start + lo_entry as usize..start + hi_entry as usize + 1;
                    let slice = &t.messages[start..range.end];
                    if let Some(steps) = steps_from_locs(group, slice, script_diffs) {
                        let after = flat_exec && *after_changes;
                        let eff_script = script_loc.filter(|_| flat_exec);
                        let aux = cx.tools_aux(s, &steps);
                        let tool_media_ver = s.transcript_media().then(|| crate::media::turn::tool_media_stamp(t, start, ctx.media_cfg));
                        let script_file_ver = (*ckind == turns::Calls::Files && crate::tools::script::has_open_fallback(s, &t.session, &steps)).then(|| s.script_file_version(&t.session));
                        let ver = (turn_cx, group_hash::detail_of(s, t, range.clone(), &detail, script_diffs, flatten_cm), (group.as_ref(), *ckind, after, eff_script), live, pt.to_bits(), aux, (tool_media_ver, script_file_ver));
                        let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_CALLS, ver);
                        if let Some(w) = cache && !live {
                            let dep_end = if s.transcript_media() { stamp_cache::turn_dep_end(t, start) } else { range.end };
                            stamp_cache::store_with_files(s, t, self, proj, ctx, w, ver_hash, dep_end, false, false, Some(s.shell_output_version()), script_file_ver, stamp_cache::collect_action_ids(&steps));
                        }
                        return Some(self.memo_row_hashed(p, shell, ver_hash, || {
                            with_calls_output_after(eff_script, slice, script_diffs, &steps, |out_after| {
                                self.wrap_calls(s, &t.session, *ckind, &steps, live, after, turns::calls_row(s, p, &t.session, *ckind, &steps, live, after, out_after, pt))
                            })
                        }));
                    }
                }
            }
            _ => {}
        }
        None
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    pub(super) fn build_turn_unmemoized<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        proj: &Projection,
        fade: f32,
        span: TurnSpan,
        row: &TurnRow,
    ) -> El {
        let TurnSpan { start, end, pt } = span;
        let block = row.block as usize;
        let (end, turn_live) = proj.turn_bounds(start, end, row.live);
        let live = turn_live && row.live;
        let detail = s.timeline_detail();
        let script_diffs = s.full_codemode(&t.session);
        let flatten_cm = s.flatten_code_mode();
        let flat_exec = script_diffs && !flatten_cm;
        match &row.kind {
            TurnRowKind::Group { after_changes, group, fold } => {
                let mounted = s.expanded().contains(&self.key) || crate::disclosure::is_shutting(s, &self.key);
                if fold.is_none() && let Some(last) = group.last()
                    && let Some(prepared) = group_hash::plan::resolve(s, t, &self.key, start, group, live, flat_exec && *after_changes, mounted)
                {
                    let span = start..start + last.entry as usize + 1;
                    return self.wrap(s, turns::planned_group(s, p, &t.session, &self.key, &prepared.plan, span, live, fade).pt(pt));
                }
                if let Some((grp_end, steps)) = steps_through_last(t, start, group, script_diffs) {
                    let extra_after = extra_after_for(&steps, flat_exec && *after_changes);
                    return self.wrap(
                        s,
                        turns::group(s, p, &t.session, &self.key, &steps, group, start..grp_end, live, fade, &extra_after).pt(pt),
                    );
                }
            }
            TurnRowKind::Events { group } => {
                if let Some((_, steps)) = steps_through_last(t, start, group, script_diffs) {
                    return self.wrap(s, turns::events_row(s, p, &t.session, &self.key, &steps).pt(pt));
                }
            }
            TurnRowKind::Subagent { loc: at } => {
                if let Some(step) = at.step(&t.messages[start..end], script_diffs) {
                    return self.wrap(s, turns::subagent_row(s, p, &t.session, &step, block).pt(pt));
                }
            }
            TurnRowKind::Question { loc: at } => {
                if let Some(Step::Tool { id, status, payload, .. }) = at.step(&t.messages[start..end], script_diffs) {
                    return self.wrap_question(s, id, status, payload, crate::question_row::view(s, p, &t.session, id, status, payload).pt(pt));
                }
            }
            TurnRowKind::Secret { loc: at } => {
                if let Some(Step::Tool { id, status, payload, .. }) = at.step(&t.messages[start..end], script_diffs) {
                    return self.wrap(s, crate::tools::secret::view(s, p, &t.session, id, status, payload).pt(pt));
                }
            }
            TurnRowKind::Thought { thinking, group } => {
                if let Some((_, steps)) = steps_through_last(t, start, group, script_diffs) {
                    let default_open = detail.expanded(Category::Thinking);
                    let needs_body = match steps.first() {
                        Some(Step::Thought { msg, index, .. }) => {
                            let rkey = format!("r-{msg}-{index}");
                            crate::disclosure::is_open(s, &rkey, default_open) || crate::disclosure::is_shutting(s, &rkey)
                        }
                        _ => false,
                    };
                    let stream_meta: Vec<_> = if needs_body {
                        steps
                            .iter()
                            .zip(group.iter())
                            .filter_map(|(st, loc)| match st {
                                Step::Thought { msg, body, took_ms, .. } => {
                                    let part_streaming = live && took_ms.is_none();
                                    if !part_streaming && body.is_settled() {
                                        return Some(crate::style::ThoughtStreamMeta::default());
                                    }
                                    let cow = body.as_cow();
                                    Some(stream_key::reasoning_scan_and_meta(s, t, start + loc.entry as usize, loc.part as usize, msg, &self.key, cow.as_ref(), part_streaming).1)
                                }
                                _ => None,
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    return self.wrap(s, turns::thought_row_with_stream(s, p, &steps, &stream_meta, live, *thinking, fade, pt));
                }
            }
            TurnRowKind::Calls { kind: ckind, after_changes, script_loc, group } => {
                if let Some(last) = group.last() {
                    let hi_entry = script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
                    let slice = &t.messages[start..start + hi_entry as usize + 1];
                    if let Some(steps) = steps_from_locs(group, slice, script_diffs) {
                        let after = flat_exec && *after_changes;
                        return with_calls_output_after(script_loc.filter(|_| flat_exec), slice, script_diffs, &steps, |out_after| {
                            self.wrap_calls(s, &t.session, *ckind, &steps, live, after, turns::calls_row(s, p, &t.session, *ckind, &steps, live, after, out_after, pt))
                        });
                    }
                }
            }
            TurnRowKind::Fallback { .. } => {}
        }
        let visible = &t.messages[..t.visible_len(s.session_revert(&t.session))];
        let blocks = fold_span(s, t, visible, start..end, turn_live);
        match blocks.get(block) {
            Some(Block::Text { body, live, msg, part, .. }) => {
                let mi = start + msg;
                body.with_str(|b| self.text_row(s, p, t, mi, *part, b, fade, *live, pt, footer_text(t, mi, *part), None))
            }
            _ => self.wrap_block(s, &t.session, &blocks, block, turn_live, flat_exec, turns::block_row(s, p, &t.session, &blocks, block, start..end, turn_live, fade, pt, flat_exec)),
        }
    }
}

fn fold_span<'a, S: TimelineHost>(
    s: &S, t: &'a Transcript, visible: &'a [Message], span: std::ops::Range<usize>, live: bool,
) -> Vec<Block<'a>> {
    let detail = s.timeline_detail();
    let entries = entries_in(visible, &t.messages[span.clone()], &detail);
    let phase = turns::Phase::of(&entries, live, span.end == visible.len() && s.is_session_stopped(&t.session));
    turns::fold_turn((&t.session, span.start), &entries, phase, &detail, s.full_codemode(&t.session), s.flatten_code_mode())
}
