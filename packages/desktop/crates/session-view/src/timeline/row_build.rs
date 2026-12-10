//! Per-row memoized element builders for [`RowSpec::build`].
//!
//! Every `RowContent::Turn` variant (`Group`, `Events`, `Subagent`, `Question`, `Thought`, `Calls`)
//! reconstructs its own `Step`s directly from `loc` / `group: Rc<Vec<Loc>>` over its narrow message
//! span, eliminating whole-turn `turns::fold_with_flags` on row build, and keys its `rune::memo` on
//! its own slice rather than the growing turn's `*end`.

mod pending;
mod stream_key;

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use opencode_kit::model::{self, Message, Part, Transcript};
use rune::{El, col, text};

use super::group_hash::{
    self, RowMemoContext, calls_busy, extra_after_for, has_mermaid_fence, steps_from_locs,
    steps_have_mermaid_fence, steps_may_have_math,
};
use super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::row_height::{
    FLAG_FENCE, FLAG_IMG, FLAG_LINK, FLAG_MATH, FLAG_MERMAID, FLAG_SES, FLAG_TICK, FLAG_UI,
    FLAG_VIDEO, TextScan, text_scan, text_scan_prefix,
};
use super::{
    EAGER_ROWS, Projection, ROW_BUILDS, RowContent, RowSpec, TurnRowKind, attachments,
    entries_in, footer_text, parts, prompt_dir, reply_hover, rhythm, settled_tail, turn_tail,
};
use crate::TimelineHost;
use crate::detail::Category;
use crate::palette::Pal;
use crate::run_state::{LiveActivity, TurnTailState};
use crate::style::UI;
use crate::turns::{self, Block, Step};

/// Virtual-row root modifiers applied inside `rune::memo` so placeholders stay unmodified.
#[derive(Clone, Copy)]
pub(super) struct RowShell<'a> {
    pub(super) highlighted: bool,
    pub(super) marks: &'a crate::recall::Marks,
    pub(super) shaped: bool,
    pub(super) mark_id: u64,
    pub(super) focus_key: &'a str,
}

impl RowSpec {
    /// An inter-turn gap's drawn height: its own space plus the seam divider beside it.
    pub(super) fn gap_height<S: TimelineHost>(s: &S, height: f32, divider: Option<crate::compaction::Beside>) -> f32 {
        (height + divider.map_or(0.0, |beside| crate::compaction::side(s, beside))).max(0.0).round()
    }

    fn gap_el<S: TimelineHost>(s: &S, height: f32, divider: Option<crate::compaction::Beside>) -> El {
        rune::el().w_full().h(Self::gap_height(s, height, divider)).inert().a11y_hidden().no_scroll_anchor().fold_glide(opencode_ui::roll::SLIDE).fold_feather(0.0)
    }

    pub(super) fn apply_shell(&self, p: &Pal, shell: Option<RowShell<'_>>, el: El) -> El {
        let Some(sh) = shell else { return el };
        let el = if sh.highlighted { el.fill(p.accent.alpha(0.12)).radius(8.0) } else { el };
        sh.marks.attach_row(&self.key, el, sh.shaped).focus_return(sh.focus_key.to_owned())
    }

    /// Memoizes a row at its own root key (`self.key`) with highlight, `marks.attach_row`, and
    /// `focus_return` applied *inside* the closure so the returned placeholder stays unmodified for
    /// Rune's `same_root_el` flattened-node reuse while preserving exact `{row_key}/{child}` paths.
    fn memo_row(&self, p: &Pal, shell: Option<RowShell<'_>>, tag: u8, ver: impl Hash, build: impl FnOnce() -> El) -> El {
        let ver_hash = stamp_cache::hash_content_ver(tag, ver);
        self.memo_row_hashed(p, shell, ver_hash, build)
    }

    fn memo_row_hashed(&self, p: &Pal, shell: Option<RowShell<'_>>, ver_hash: u64, build: impl FnOnce() -> El) -> El {
        let combined = stamp_cache::combine_shell_ver(ver_hash, shell);
        rune::memo(self.key.as_str(), combined, || {
            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
            self.apply_shell(p, shell, build())
        })
    }

    /// A reply's text part (part `part` of message `mi`), its words held back for Grow, then
    /// show (`line_reveal`). The text a turn's footer copies shares its tail's hover
    /// (`reply_hover`), the tail being a row of its own under it.
    #[allow(clippy::too_many_arguments)]
    fn text_row<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, mi: usize, part: usize, body: &str, fade: f32, live: bool, pt: f32, footer: bool, scan: Option<TextScan>) -> El {
        let (message, prompt, full_len) = (t.messages[mi].id(), prompt_dir(t, mi), body.len());
        let paced = s.line_hold().paced(&t.session, message, part);
        let body = paced.filter(|&n| body.is_char_boundary(n)).map_or(body, |n| &body[..n]);
        let streaming = live || paced.is_some();
        let proof = streaming.then(|| t.text_append_proof(mi, part)).flatten();
        let body_scan = text_scan_prefix(scan, (body.len() < full_len).then_some(proof).flatten(), body, full_len);
        let stream_key = stream_key::for_text_part(s, &t.session, message, part, &self.key, body.len(), full_len, streaming, proof);
        let reveal = if streaming { fade } else { 0.0 };
        let trim_bottom = rhythm::prose_bottom_trim(body);
        let media_skip = if !streaming && s.transcript_media() && body_scan.map_or_else(|| body.contains('`'), |sc| sc.has(FLAG_TICK))
            && crate::media::Config::read(true, s.knobs()).dedupe == crate::media::Dedupe::Tools {
            crate::media::turn::turn_tool_media(&t.messages[crate::media::turn::turn_range(t, mi)], s.timeline_detail())
        } else { Vec::new() };
        let (md_el, max_w, pl) = super::markdown_view_top(s, p, &self.key, body, reveal, streaming, Some(message), prompt, body_scan, &media_skip, stream_key);
        let md_el = if trim_bottom > 0.0 { md_el.mb(-trim_bottom) } else { md_el };
        let row = self.wrap_at(s, max_w, pl, col().w_full().pt(if body.trim().is_empty() { 0.0 } else { pt }).child(md_el));
        match reply_hover(t, mi, part, live, footer) {
            Some(group) => row.hover_group_shared(group).hover_motion(crate::style::INSTANT, crate::style::INSTANT),
            None => row,
        }
    }

    pub fn build<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, latest_copy: Option<usize>) -> El {
        let ctx = TimelineRowCtx::new(s, p, &t.session, Some(t), crate::style::sticky_top(), 0, fade, latest_copy);
        self.build_with(s, p, t, proj, &ctx, None, None)
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    pub(super) fn build_with<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        proj: &Projection,
        ctx: &TimelineRowCtx,
        shell: Option<RowShell<'_>>,
        cache: Option<CacheWrite>,
    ) -> El {
        let eager = EAGER_ROWS.get();
        if let RowContent::Gap { height, divider } = &self.content {
            let h_bits = Self::gap_height(s, *height, *divider).to_bits();
            if !eager {
                return rune::memo(self.key.as_str(), (h_bits, ctx.reduced_motion), || {
                    ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                    Self::gap_el(s, *height, *divider)
                });
            }
            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
            return Self::gap_el(s, *height, *divider);
        }
        let k = s.knobs();
        let fade = ctx.fade;
        let find_ver = cache.map_or_else(|| s.find_row_version(&self.key), |c| c.find_ver);
        let cx = RowMemoContext { base: ctx.base(&t.session, find_ver, self.streaming) };
        if !eager {
            match &self.content {
                RowContent::TurnText { message, part, live, pt } => {
                    if let Message::Assistant(a) = &t.messages[*message]
                        && let Some(Part::Text { text: body }) = a.parts.get(*part)
                    {
                        let scan = text_scan(a.part_gen(*part), t.text_append_proof(*message, *part), body, *live);
                        let may_ui = scan.has(FLAG_UI)
                            || (*live && scan.has(FLAG_FENCE) && !body.ends_with('\n') && {
                                let tail = body.rfind('\n').map_or(0, |i| i + 1);
                                crate::genui::may_have_ui(&body[tail..], true)
                            });
                        let ui_on = may_ui && s.code_block_lang("ui");
                        let dw = if ui_on { crate::genui::width(s).to_bits() } else if scan.has(FLAG_MERMAID) { crate::genui::diagram_width(s).to_bits() } else { 0 };
                        let hold = s.line_hold();
                        let paced = (!hold.is_empty()).then(|| hold.paced(&t.session, &a.id, *part)).flatten();
                        let line = (ctx.experiments_ver, paced);
                        let has_fence = scan.has(FLAG_FENCE);
                        let copied = has_fence.then(|| crate::copied::stamp(s));
                        let wrap = has_fence.then(|| (ctx.wrap_code, group_hash::code_wrap_stamp(s.code_wrap_overrides(), &self.key)));
                        let has_math = scan.has(FLAG_MATH);
                        if has_math && let Some(m) = s.math_client() {
                            m.hold();
                        }
                        let math_gen = has_math.then(|| rune_kit::math::version(&self.key));
                        let footer = ctx.last_text_part == Some((*message, *part));
                        let pictures = (scan.has(FLAG_IMG) || scan.has(FLAG_LINK)).then(|| {
                            let m = s.media_store();
                            let directory = s.active_session_id().and_then(|id| s.session_directory(id));
                            (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str()), directory)
                        });
                        let own = parts::has_reply_hover(t, *message, *part, *live, footer).then(|| t.messages[*message].id());
                        let chips = scan.has(FLAG_SES).then(|| crate::session_chips::version(s, body));
                        let code = (!*live && scan.has(FLAG_TICK)).then(|| s.code_links_version());
                        let videos = (!*live && scan.has(FLAG_VIDEO)).then(|| {
                            (
                                s.media_store().videos.version(),
                                s.active_session_id().and_then(|id| s.session_directory(id)),
                            )
                        });
                        let inline_media = (!*live && s.transcript_media() && scan.has(FLAG_TICK))
                            .then(|| crate::media::turn::text_media_stamp(s, t, *message, ctx.media_cfg, ctx.detail));
                        let reveal = if *live || line.1.is_some() { fade } else { 0.0 };
                        let ver = (
                            cx.base,
                            (scan.hash, body.len()),
                            [*live, ui_on],
                            [pt.to_bits(), reveal.to_bits()],
                            dw,
                            scan.has(FLAG_FENCE).then(|| s.diagrams().hidden_in(body)).flatten(),
                            line,
                            (copied, wrap, math_gen, pictures, chips, own, (code, videos, inline_media)),
                        );
                        let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_TURN_TEXT, ver);
                        if let Some(w) = cache && !*live && !scan.has(FLAG_UI) && !scan.has(FLAG_MERMAID) && !scan.has(FLAG_SES) {
                            stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, stamp_cache::turn_dep_end(t, *message), has_math, has_math, None, Box::new([]));
                        }
                        return self.memo_row_hashed(p, shell, ver_hash, || {
                            if has_math {
                                rune_kit::math::collect(&self.key, || self.text_row(s, p, t, *message, *part, body, reveal, *live, *pt, footer, Some(scan)))
                            } else {
                                self.text_row(s, p, t, *message, *part, body, reveal, *live, *pt, footer, Some(scan))
                            }
                        });
                    }
                }
                RowContent::Turn { start, end, pt, detail: row } => {
                    let block = row.block as usize;
                    let (end, live) = proj.turn_bounds(*start, *end, row.live);
                    let shimmers = row.shimmers && live;
                    let (detail, script_diffs, flatten_cm) = (ctx.detail, ctx.script_diffs, ctx.flatten_cm);
                    let flat_exec = script_diffs && !flatten_cm;
                    let turn_cx = ctx.turn(cx.base);
                    match &row.kind {
                        TurnRowKind::Group { after_changes, group, .. } if !shimmers => {
                            let disclosure = self.disclosure();
                            let open = crate::disclosure::is_open(s, &disclosure, disclosure.starts_with("r-") && detail.expanded(Category::Thinking));
                            let shutting = !open && crate::disclosure::is_shutting(s, &disclosure);
                            let after = flat_exec && *after_changes;
                            let range = group
                                .first()
                                .zip(group.last())
                                .map_or(*start..end, |(first, last)| {
                                    *start + first.entry as usize..*start + last.entry as usize + 1
                                });
                            let mut can_memo = true;
                            let mut cached_steps = None;
                            let mut group_has_math = false;
                            let open_aux = if open || shutting {
                                match (!group.is_empty()).then(|| steps_from_locs(group, &t.messages[*start..range.end], script_diffs)).flatten() {
                                    Some(steps) => {
                                        let has_math = steps_may_have_math(&steps);
                                        group_has_math = has_math;
                                        if has_math && let Some(m) = s.math_client() {
                                            m.hold();
                                        }
                                        if calls_busy(&steps, live) {
                                            can_memo = false;
                                            None
                                        } else {
                                            let async_ver = (
                                                has_math.then(super::row_height::math_version_tracked),
                                                steps_have_mermaid_fence(&steps).then(|| s.diagrams().open_id()),
                                            );
                                            let aux = (cx.tools_aux(s, Some(&self.key), &steps), async_ver);
                                            cached_steps = Some(steps);
                                            Some(aux)
                                        }
                                    }
                                    None => {
                                        can_memo = false;
                                        None
                                    }
                                }
                            } else {
                                None
                            };
                            if can_memo {
                                let slice_hash = if open || shutting {
                                    group_hash::detail_of(s, t, range.clone(), &detail, script_diffs, flatten_cm)
                                } else {
                                    group_hash::of(s, t, range.clone(), !group.is_empty(), &detail, script_diffs, flatten_cm)
                                };
                                let tile_ver = (!group.is_empty() && disclosure.contains(":events:"))
                                    .then(|| group_hash::events_tile_stamp(s, group, &t.messages[*start..range.end], script_diffs))
                                    .flatten();
                                let ver = (
                                    turn_cx,
                                    slice_hash,
                                    (open || shutting).then_some((*start, range.end)),
                                    (group.is_empty().then_some(block), group.as_ref()),
                                    ([live, open, shutting, after], s.expanded().opening_tail_skip(&disclosure)),
                                    [pt.to_bits(), fade.to_bits()],
                                    (open_aux, tile_ver),
                                );
                                let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_GROUP, ver);
                                if let Some(w) = cache && !live && !group.is_empty() && !(ctx.tiles() && disclosure.contains(":events:")) {
                                    let ids = cached_steps.as_deref().map_or_else(|| Box::new([]) as Box<[Box<str>]>, stamp_cache::collect_action_ids);
                                    let shell_ver = (open || shutting).then(|| s.shell_output_version());
                                    stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, range.end, group_has_math, false, shell_ver, ids);
                                }
                                return self.memo_row_hashed(p, shell, ver_hash, || {
                                    if !group.is_empty()
                                        && let Some(steps) = cached_steps.or_else(|| steps_from_locs(group, &t.messages[*start..range.end], script_diffs))
                                    {
                                        let extra_after = extra_after_for(&steps, after);
                                        return self.wrap(s, turns::group(s, p, &t.session, &self.key, &steps, group, *start..range.end, live, fade, &extra_after).pt(*pt));
                                    }
                                    let visible = &t.messages[..t.visible_len(s.session_revert(&t.session))];
                                    let blocks = turns::fold_with_flags((&t.session, *start), &entries_in(visible, &t.messages[*start..end], &detail), live, &detail, script_diffs, flatten_cm);
                                    self.wrap_block(s, &t.session, &blocks, block, live, flat_exec, turns::block_row(s, p, &t.session, &blocks, block, *start..end, live, fade, *pt, flat_exec))
                                });
                            }
                        }
                        TurnRowKind::Events { group } => {
                            if let Some((first, last)) = group.first().zip(group.last()) {
                                let range = *start + first.entry as usize..*start + last.entry as usize + 1;
                                let open = s.expanded().contains(&self.key);
                                let shutting = !open && crate::disclosure::is_shutting(s, &self.key);
                                let tile_ver = group_hash::events_tile_stamp(s, group, &t.messages[*start..range.end], script_diffs);
                                let ver = (
                                    turn_cx,
                                    group_hash::of(s, t, range.clone(), true, &detail, script_diffs, flatten_cm),
                                    group.as_ref(),
                                    pt.to_bits(),
                                    ([open, shutting], tile_ver),
                                );
                                let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_EVENTS, ver);
                                if let Some(w) = cache && !live && !ctx.tiles() {
                                    stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, range.end, false, false, None, Box::new([]));
                                }
                                return self.memo_row_hashed(p, shell, ver_hash, || {
                                    let Some(steps) = steps_from_locs(group, &t.messages[*start..range.end], script_diffs) else { return self.wrap(s, col()) };
                                    self.wrap(s, turns::events_row(s, p, &t.session, &self.key, &steps).pt(*pt))
                                });
                            }
                        }
                        TurnRowKind::Subagent { loc: at } => {
                            let mi = *start + at.entry as usize;
                            if let Some(step) = at.step(&t.messages[*start..(mi + 1).min(t.messages.len())], script_diffs) {
                                let sub_ver = group_hash::subagent_row_stamp(s, &t.session, &step);
                                let ver = (
                                    turn_cx,
                                    group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm),
                                    *at,
                                    sub_ver,
                                    pt.to_bits(),
                                );
                                return self.memo_row(p, shell, stamp_cache::TAG_SUBAGENT, ver, || {
                                    self.wrap(s, turns::subagent_row(s, p, &t.session, &step, block).pt(*pt))
                                });
                            }
                        }
                        TurnRowKind::Question { loc: at } => {
                            let mi = *start + at.entry as usize;
                            if let Some(Step::Tool { id, status, payload, .. }) = at.step(&t.messages[*start..(mi + 1).min(t.messages.len())], script_diffs) {
                                let expanded = s.expanded();
                                let qstate = expanded.get_prefixed("question-", id);
                                let open = qstate.is_none_or(|d| d == crate::disclosure::Disclosure::Open);
                                let shutting = matches!(qstate, Some(crate::disclosure::Disclosure::Shutting { .. }));
                                let err_stamp = expanded.stamp_parts("tool:", id, "");
                                let ver = (
                                    turn_cx,
                                    group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm),
                                    *at,
                                    ([open, shutting], err_stamp),
                                    pt.to_bits(),
                                    (s.tool_row_action_version(id), s.session_directory(&t.session), crate::copied::stamp(s)),
                                );
                                let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_QUESTION, ver);
                                if let Some(w) = cache && !live {
                                    stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, mi + 1, false, false, None, Box::from([Box::<str>::from(id)]));
                                }
                                return self.memo_row_hashed(p, shell, ver_hash, || {
                                    self.wrap_question(s, id, status, payload, crate::question_row::view(s, p, &t.session, id, status, payload).pt(*pt))
                                });
                            }
                        }
                        TurnRowKind::Secret { loc: at } => {
                            let mi = *start + at.entry as usize;
                            if let Some(Step::Tool { id, status, payload, .. }) = at.step(&t.messages[*start..(mi + 1).min(t.messages.len())], script_diffs) {
                                return self.wrap(s, crate::tools::secret::view(s, p, &t.session, id, status, payload).pt(*pt));
                            }
                        }
                        TurnRowKind::Thought { thinking, group } if !shimmers => {
                            if let Some((first, last)) = group.first().zip(group.last()) {
                                let range = *start + first.entry as usize..*start + last.entry as usize + 1;
                                let slice = &t.messages[*start..range.end];
                                let default_open = detail.expanded(Category::Thinking);
                                let first_step = first.step(slice, script_diffs);
                                let (open, shutting) = match first_step {
                                    Some(Step::Thought { msg, index, .. }) => {
                                        if s.expanded().none_touched() {
                                            (default_open, false)
                                        } else {
                                            let rkey = format!("r-{msg}-{index}");
                                            let o = crate::disclosure::is_open(s, &rkey, default_open);
                                            (o, !o && crate::disclosure::is_shutting(s, &rkey))
                                        }
                                    }
                                    _ => (false, false),
                                };
                                let mut cached_steps = None;
                                let mut has_math = false;
                                let mut has_mermaid = false;
                                let mut can_memo = first_step.is_some();
                                if can_memo && (open || shutting) {
                                    match steps_from_locs(group, slice, script_diffs) {
                                        Some(steps) => {
                                            has_math = steps_may_have_math(&steps);
                                            if has_math && let Some(m) = s.math_client() { m.hold(); }
                                            has_mermaid = steps_have_mermaid_fence(&steps);
                                            cached_steps = Some(steps);
                                        }
                                        None => can_memo = false,
                                    }
                                }
                                if can_memo {
                                    let copied = (open || shutting).then(|| crate::copied::stamp(s));
                                    let async_ver = (has_math.then(|| super::row_height::math_row_version_tracked(&self.key)), has_mermaid.then(|| s.diagrams().open_id()));
                                    let ver = (turn_cx, group_hash::of(s, t, range.clone(), true, &detail, script_diffs, flatten_cm), group.as_ref(), [live, *thinking, open, shutting], [pt.to_bits(), fade.to_bits()], copied, async_ver);
                                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_THOUGHT, ver);
                                    if let Some(w) = cache && !live {
                                        stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, range.end, has_math, has_math, None, Box::new([]));
                                    }
                                    return self.memo_row_hashed(p, shell, ver_hash, || {
                                        let Some(steps) = cached_steps.or_else(|| steps_from_locs(group, slice, script_diffs)) else { return self.wrap(s, col()) };
                                        let build = || self.wrap(s, turns::thought_row(s, p, &steps, live, *thinking, fade, *pt));
                                        if has_math { rune_kit::math::collect(&self.key, build) } else { build() }
                                    });
                                }
                            }
                        }
                        TurnRowKind::Calls { kind: ckind, after_changes, script_loc, group } => {
                            if let Some((first, last)) = group.first().zip(group.last()) {
                                let lo_entry = script_loc.map_or(first.entry, |sl| sl.entry.min(first.entry));
                                let hi_entry = script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
                                let range = *start + lo_entry as usize..*start + hi_entry as usize + 1;
                                let slice = &t.messages[*start..range.end];
                                if let Some(steps) = steps_from_locs(group, slice, script_diffs)
                                    && !calls_busy(&steps, live)
                                {
                                    let after = flat_exec && *after_changes;
                                    let eff_script = script_loc.filter(|_| flat_exec);
                                    let aux = cx.tools_aux(s, None, &steps);
                                    let tool_media_ver = s.transcript_media().then(|| crate::media::turn::tool_media_stamp(t, *start, ctx.media_cfg));
                                    let ver = (
                                        turn_cx,
                                        group_hash::detail_of(s, t, range.clone(), &detail, script_diffs, flatten_cm),
                                        (group.as_ref(), *ckind, after, eff_script),
                                        live,
                                        pt.to_bits(),
                                        aux,
                                        tool_media_ver,
                                    );
                                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_CALLS, ver);
                                    if let Some(w) = cache && !live {
                                        stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, range.end, false, false, Some(s.shell_output_version()), stamp_cache::collect_action_ids(&steps));
                                    }
                                    return self.memo_row_hashed(p, shell, ver_hash, || {
                                        let script_step = eff_script.and_then(|sl| sl.step(slice, script_diffs));
                                        let out_after = match &script_step {
                                            Some(st) => turns::output_after_from_script(st, &steps),
                                            None => HashMap::new(),
                                        };
                                        self.wrap_calls(s, &t.session, *ckind, &steps, live, after, turns::calls_row(s, p, &t.session, *ckind, &steps, live, after, &out_after, *pt))
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
                RowContent::User { message, above, below, top } => {
                    let layout = pending::PromptLayout { above: *above, below: *below, top: *top };
                    if let Some(el) = self.memo_user_row(s, p, t, proj, ctx, &cx, shell, cache, (*message, layout)) {
                        return el;
                    }
                }
                RowContent::Pending { id, above, below, top } => {
                    let layout = pending::PromptLayout { above: *above, below: *below, top: *top };
                    if let Some(el) = self.memo_pending_row(s, p, t, ctx, &cx, shell, (id, layout)) {
                        return el;
                    }
                }
                RowContent::PendingFooter => {
                    return self.memo_pending_footer_row(s, p, ctx, &cx, shell);
                }
                RowContent::TurnFooter { reply, anchor, interrupted, sources } => {
                    let (reply, anchor) = (reply.map(|i| i as usize), *anchor as usize);
                    let keep_copy = reply.is_some() && ctx.latest_copy == reply;
                    let meta = reply.map(|i| parts::reply_meta_stamp(s, t, i));
                    let chip = reply.filter(|_| *sources && !*interrupted).and_then(|i| parts::sources_of(s, t, i));
                    let favicons = (chip.is_some() && ctx.sources_icons)
                        .then(|| s.media_store().markdown.version());
                    let footer_ver = s.message_footer_version();
                    let footer_info = (footer_ver != 0)
                        .then(|| super::tail::turn_footer_info(t, reply.unwrap_or(anchor), true))
                        .flatten();
                    let ids = (t.messages[anchor].id(), reply.map(|i| t.messages[i].id()));
                    let turn_media_ver = (!*interrupted && reply.is_some() && s.transcript_media())
                        .then(|| crate::media::turn::turn_media_stamp(s, t, reply.unwrap_or(anchor), ctx.media_cfg, ctx.detail));
                    let ver = (
                        cx.base,
                        ids,
                        [*interrupted, *sources, keep_copy],
                        crate::copied::stamp(s),
                        (meta, chip),
                        (favicons, footer_ver, footer_info, turn_media_ver),
                    );
                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_TURN_FOOTER, ver);
                    if let Some(w) = cache {
                        stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, stamp_cache::turn_dep_end(t, reply.unwrap_or(anchor)), false, false, None, Box::new([]));
                    }
                    return self.memo_row_hashed(p, shell, ver_hash, || {
                        self.wrap(s, settled_tail(s, p, t, reply, anchor, *interrupted, *sources, keep_copy))
                    });
                }
                RowContent::TurnTail { reply, anchor, detail: tail_detail } => {
                    let (reply, anchor) = (reply.map(|i| i as usize), *anchor as usize);
                    let (run, busy, tail) = (&tail_detail.run, &tail_detail.busy, &tail_detail.tail);
                    let session = t.session.as_str();
                    let anchor_msg = &t.messages[anchor];
                    let has_text = reply.is_some();
                    let copy_id = t.messages[reply.unwrap_or(anchor)].id();
                    let is_active = s.active_session_id() == Some(session);
                    let mut tk_buf = [0u8; 160];
                    let tk_owned;
                    let tk: &str = if session.len() < tk_buf.len() && run.len() <= tk_buf.len() - 1 - session.len() {
                        let n = session.len();
                        tk_buf[..n].copy_from_slice(session.as_bytes());
                        tk_buf[n] = 0;
                        tk_buf[n + 1..n + 1 + run.len()].copy_from_slice(run.as_bytes());
                        std::str::from_utf8(&tk_buf[..n + 1 + run.len()]).unwrap_or("")
                    } else {
                        tk_owned = format!("{session}\u{0}{run}");
                        tk_owned.as_str()
                    };
                    let draining = reply.is_some_and(|i| s.line_hold().is_draining(session, t.messages[i].id()));
                    let settling = s.working_state().is_settling(session, run);
                    let raw_busy = *busy || draining;
                    let run_st = s.run_state(session);
                    let tail_state = super::tail::tail_state(s, session, run_st, raw_busy, settling, anchor_msg);
                    let shown = tail_state.status().is_none() && has_text;
                    let interrupted = matches!(tail_state, TurnTailState::Interrupted);
                    let detail = ctx.detail;
                    let compacting = super::tail::live_compaction(t, s.session_revert(session));
                    let fades_mask = super::tail::sync_fades(s, session, tk, tail_state, &detail, compacting, shown, interrupted, has_text);
                    let footer_vis = fades_mask.is_some_and(|m| m[2]);
                    let words = crate::working::status(s, run_st);
                    let is_thinking = matches!(tail_state, TurnTailState::Live(LiveActivity::Thinking));
                    let live_thought_ver = (is_thinking
                        && detail.placement(Category::Thinking) == crate::detail::Placement::Grouped)
                        .then(|| {
                            let lt = super::tail::grouped_live_thoughts(s, t, *busy, is_thinking, &detail);
                            let default_open = detail.expanded(Category::Thinking);
                            let open = lt.as_ref().is_some_and(|lt| lt.has_details && crate::disclosure::is_open(s, &lt.key, default_open));
                            let heading = super::tail::thought_heading(s, session, lt.as_ref(), open);
                            let details = lt.map(|lt| {
                                let closing = lt.has_details && !open && crate::disclosure::is_shutting(s, &lt.key);
                                let async_ver = (open || closing).then(|| {
                                    let has_math = lt.parts.iter().any(|pt| rune_kit::math::may_have_math(pt.body));
                                    if has_math && let Some(m) = s.math_client() { m.hold(); }
                                    (has_math.then(super::row_height::math_version_tracked), lt.parts.iter().any(|pt| has_mermaid_fence(pt.body)).then(|| s.diagrams().open_id()))
                                });
                                let body_hash = (open || closing).then(|| {
                                    let mut h = std::hash::DefaultHasher::new();
                                    fade.to_bits().hash(&mut h);
                                    for part in &lt.parts { (part.body, part.streaming).hash(&mut h); }
                                    h.finish()
                                });
                                (lt.key, lt.has_details, open, closing, body_hash, async_ver)
                            });
                            (heading, details)
                        });
                    {
                        let launch_ver = is_active.then(|| {
                            let f = &s.working_state().fades;
                            (self.key.strip_prefix("tail-").is_some_and(|turn| f.launched(turn)), f.launches())
                        });
                        let retry_stamp = matches!(tail_state, TurnTailState::Live(LiveActivity::Retrying))
                            .then(|| {
                                crate::run_state::open_retry(t, s.session_revert(session))
                                    .map(|r| crate::turn_errors::retry_copy_for(s, r))
                            })
                            .flatten();
                        let sources = (ctx.sources_enabled && !interrupted)
                            .then(|| reply.and_then(|i| parts::sources_of(s, t, i)))
                            .flatten();
                        let favicons = (sources.is_some() && ctx.sources_icons)
                            .then(|| s.media_store().markdown.version());
                        let last_text = reply.and_then(|i| parts::last_reply_text(&t.messages[i]));
                        let copy_y = parts::footer_top(last_text, sources.is_some());
                        let footer = super::tail::lane_footer(last_text, has_text, interrupted, sources.is_some());
                        let meta = reply.filter(|_| shown || interrupted || footer_vis).map(|i| parts::reply_meta_stamp(s, t, i));
                        let copied = crate::copied::is_copied_prefixed(s, "copy-", copy_id);
                        let footer_ver = s.message_footer_version();
                        let footer_info = (footer_ver != 0)
                            .then(|| super::tail::turn_footer_info(t, reply.unwrap_or(anchor), tail_state.status().is_none()))
                            .flatten();
                        let tail_geom = (
                            [
                                tail.to_bits(),
                                copy_y.to_bits(),
                                footer.to_bits(),
                                crate::knobs::actions_tail(k).duration.to_bits(),
                            ],
                            crate::knobs::working_knobs_stamp(k),
                        );
                        let working_ver = (
                            s.working_state().since(session).map(f64::to_bits),
                            s.working_state().label(),
                            is_active.then(|| s.working_state().transition_gen()),
                        );
                        let turn_media_ver = (shown && !interrupted && s.transcript_media())
                            .then(|| crate::media::turn::turn_media_stamp(s, t, reply.unwrap_or(anchor), ctx.media_cfg, ctx.detail));
                        let ver = (
                            ctx.turn(cx.base),
                            &**run,
                            copy_id,
                            [*busy, draining, settling, has_text, is_active, copied, compacting],
                            (run_st, tail_state, words, fades_mask, working_ver),
                            tail_geom,
                            (live_thought_ver, launch_ver, retry_stamp, sources, favicons, meta),
                            (s.turn_tail_extra_version(session), footer_ver, footer_info, turn_media_ver),
                        );
                        return self.memo_row(p, shell, stamp_cache::TAG_TURN_TAIL, ver, || {
                            let (el, fold) = turn_tail(s, p, t, &self.key, run, reply, anchor, *busy, *tail, fade);
                            self.wrap_tail(s, el, fold)
                        });
                    }
                }
                RowContent::TurnDiff { from, detail: diff } => {
                    let id = t.messages[diff.idle as usize].id();
                    let state = s.turn_diff(&t.session, from);
                    let expanded = s.expanded();
                    let show_state = expanded.get_prefixed("turn-diff:", id);
                    let open = show_state == Some(crate::disclosure::Disclosure::Open);
                    let shutting = matches!(show_state, Some(crate::disclosure::Disclosure::Shutting { .. }));
                    let ver = (
                        cx.base,
                        (id, &**from, &*diff.files, diff.pt.to_bits()),
                        (ctx.fold, [open, shutting], expanded.stamp_parts("tool:turn-diff-", id, "/"), s.session_directory(&t.session)),
                        crate::turn_diff::state_stamp(&state, open || shutting),
                    );
                    return self.memo_row(p, shell, stamp_cache::TAG_TURN_DIFF, ver, || {
                        self.wrap(s, crate::turn_diff::view_state(s, p, &t.session, id, from, &diff.files, diff.pt, state))
                    });
                }
                RowContent::TurnDivider(run) => {
                    let ver = (cx.base, *run, ctx.divider_gap_bits);
                    return self.memo_row(p, shell, stamp_cache::TAG_TURN_DIVIDER, ver, || {
                        self.wrap(s, crate::compaction::divider_of(s, p, text(opencode_i18n::t!("ui.message.interrupted")).key("label").font(UI).color(p.faint), *run))
                    });
                }
                RowContent::Compaction { message, piece, run } => {
                    if let Message::Compaction(c) = &t.messages[*message as usize]
                        && c.status != model::CompactionStatus::Running
                    {
                        let stamp = crate::compaction::memo_stamp(s, c, *piece, *run);
                        return self.memo_row(p, shell, stamp_cache::TAG_COMPACTION, (cx.base, stamp), || self.wrap(s, crate::compaction::view(s, p, c, *piece, *run)));
                    }
                }
                _ => {}
            }
        }
        let el = self.build_unmemoized(s, p, t, proj, fade, ctx.latest_copy);
        self.apply_shell(p, shell, el)
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn build_unmemoized<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, latest_copy: Option<usize>) -> El {
        ROW_BUILDS.set(ROW_BUILDS.get() + 1);
        let el = match &self.content {
            RowContent::Gap { height, divider } => return Self::gap_el(s, *height, *divider),
            RowContent::User { message, above, below, top } => {
                return self.build_user_unmemoized(s, p, t, *message, pending::PromptLayout { above: *above, below: *below, top: *top });
            }
            RowContent::Pending { id, above, below, top } => {
                return self.build_pending_unmemoized(s, p, t, id, pending::PromptLayout { above: *above, below: *below, top: *top });
            }
            RowContent::Notice { message, alongside, from, run, pt } => match &t.messages[*message as usize] {
                Message::Notice(n) => {
                    let notice_at = |j: u32| match &t.messages[j as usize] {
                        Message::Notice(x) => Some(x),
                        _ => None,
                    };
                    let top = if crate::turn_errors::is_divider(n) { 0.0 } else { *pt };
                    col().w_full().pt(top).child(crate::turn_errors::notice_in_row(s, p, &self.key, n, alongside.and_then(notice_at), from.and_then(notice_at), *run))
                }
                _ => unreachable!(),
            },
            RowContent::PendingNotice(id, _, pt) => {
                match s.inbox_for(&t.session).and_then(|i| i.waiting_notices().find(|n| n.id == **id)) {
                    Some(n) => col().w_full().pt(*pt).child(crate::turn_errors::notice_in_row(s, p, &self.key, n, None, None, crate::compaction::Run::default())),
                    None => col(),
                }
            }
            RowContent::Error { message, pt } => match &t.messages[*message] {
                Message::Assistant(a) => crate::turn_errors::error(s, p, &t.session, a).pt(*pt),
                _ => unreachable!(),
            },
            RowContent::Compaction { message, piece, run } => match &t.messages[*message as usize] {
                Message::Compaction(c) => crate::compaction::view(s, p, c, *piece, *run),
                _ => unreachable!(),
            },
            RowContent::PendingFooter => parts::pending_footer_row(s, p),
            RowContent::CompactionQueued(run) => crate::compaction::queued(s, p, *run),
            RowContent::TurnDivider(run) => crate::compaction::divider_of(
                s,
                p,
                text(opencode_i18n::t!("ui.message.interrupted")).key("label").font(UI).color(p.faint),
                *run,
            ),
            RowContent::TurnDiff { from, detail: diff } => {
                crate::turn_diff::view(s, p, &t.session, t.messages[diff.idle as usize].id(), from, &diff.files, diff.pt)
            }
            RowContent::TurnTail { reply, anchor, detail: tail } => {
                let (el, fold) = turn_tail(s, p, t, &self.key, &tail.run, reply.map(|i| i as usize), *anchor as usize, tail.busy, tail.tail, fade);
                return self.wrap_tail(s, el, fold);
            }
            RowContent::TurnFooter { reply, anchor, interrupted, sources } => {
                let reply = reply.map(|i| i as usize);
                settled_tail(s, p, t, reply, *anchor as usize, *interrupted, *sources, reply.is_some() && latest_copy == reply)
            }
            RowContent::UserImages { id, pt } => attachments::view(s, p, id).map_or_else(col, |a| col().w_full().child(a)).pt(*pt),
            RowContent::ToolImages { start, end, tools } => {
                let (start, end) = (*start as usize, proj.turn_bounds(*start as usize, *end as usize, false).0);
                attachments::tool_images(s, p, &t.messages[start..end], tools)
            }
            RowContent::TurnText { message, part, live, pt } => match &t.messages[*message] {
                Message::Assistant(a) => match &a.parts[*part] {
                    Part::Text { text: body } => {
                        let scan = text_scan(a.part_gen(*part), t.text_append_proof(*message, *part), body, *live);
                        return self.text_row(s, p, t, *message, *part, body, fade, *live, *pt, footer_text(t, *message, *part), Some(scan));
                    }
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            },
            RowContent::Turn { start, end, pt, detail: row } => {
                let block = row.block as usize;
                let (end, live) = proj.turn_bounds(*start, *end, row.live);
                let detail = s.timeline_detail();
                let script_diffs = s.full_codemode(&t.session);
                let flatten_cm = s.flatten_code_mode();
                let flat_exec = script_diffs && !flatten_cm;
                match &row.kind {
                    TurnRowKind::Group { after_changes, group, .. } => {
                        if let Some(last) = group.last()
                            && let Some(steps) = steps_from_locs(group, &t.messages[*start..*start + last.entry as usize + 1], script_diffs)
                        {
                            let grp_end = *start + last.entry as usize + 1;
                            let extra_after = extra_after_for(&steps, flat_exec && *after_changes);
                            return self.wrap(
                                s,
                                turns::group(s, p, &t.session, &self.key, &steps, group, *start..grp_end, live, fade, &extra_after).pt(*pt),
                            );
                        }
                    }
                    TurnRowKind::Events { group } => {
                        if let Some(last) = group.last()
                            && let Some(steps) = steps_from_locs(group, &t.messages[*start..*start + last.entry as usize + 1], script_diffs)
                        {
                            return self.wrap(s, turns::events_row(s, p, &t.session, &self.key, &steps).pt(*pt));
                        }
                    }
                    TurnRowKind::Subagent { loc: at } => {
                        if let Some(step) = at.step(&t.messages[*start..end], script_diffs) {
                            return self.wrap(s, turns::subagent_row(s, p, &t.session, &step, block).pt(*pt));
                        }
                    }
                    TurnRowKind::Question { loc: at } => {
                        if let Some(Step::Tool { id, status, payload, .. }) = at.step(&t.messages[*start..end], script_diffs) {
                            return self.wrap_question(s, id, status, payload, crate::question_row::view(s, p, &t.session, id, status, payload).pt(*pt));
                        }
                    }
                    TurnRowKind::Secret { loc: at } => {
                        if let Some(Step::Tool { id, status, payload, .. }) = at.step(&t.messages[*start..end], script_diffs) {
                            return self.wrap(s, crate::tools::secret::view(s, p, &t.session, id, status, payload).pt(*pt));
                        }
                    }
                    TurnRowKind::Thought { thinking, group } => {
                        if let Some(last) = group.last()
                            && let Some(steps) = steps_from_locs(group, &t.messages[*start..*start + last.entry as usize + 1], script_diffs)
                        {
                            return self.wrap(s, turns::thought_row(s, p, &steps, live, *thinking, fade, *pt));
                        }
                    }
                    TurnRowKind::Calls { kind: ckind, after_changes, script_loc, group } => {
                        if let Some(last) = group.last() {
                            let hi_entry = script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
                            let slice = &t.messages[*start..*start + hi_entry as usize + 1];
                            if let Some(steps) = steps_from_locs(group, slice, script_diffs) {
                                let after = flat_exec && *after_changes;
                                let script_step = script_loc.filter(|_| flat_exec).and_then(|sl| sl.step(slice, script_diffs));
                                let out_after = match &script_step {
                                    Some(st) => turns::output_after_from_script(st, &steps),
                                    None => HashMap::new(),
                                };
                                return self.wrap_calls(s, &t.session, *ckind, &steps, live, after, turns::calls_row(s, p, &t.session, *ckind, &steps, live, after, &out_after, *pt));
                            }
                        }
                    }
                    TurnRowKind::Fallback { .. } => {}
                }
                let visible = &t.messages[..t.visible_len(s.session_revert(&t.session))];
                let blocks = turns::fold_with_flags((&t.session, *start), &entries_in(visible, &t.messages[*start..end], &detail), live, &detail, script_diffs, flatten_cm);
                return match blocks.get(block) {
                    Some(Block::Text { body, live, msg, part, .. }) => {
                        let mi = start + msg;
                        self.text_row(s, p, t, mi, *part, body, fade, *live, *pt, footer_text(t, mi, *part), None)
                    }
                    _ => self.wrap_block(s, &t.session, &blocks, block, live, flat_exec, turns::block_row(s, p, &t.session, &blocks, block, *start..end, live, fade, *pt, flat_exec)),
                };
            }
        };
        self.wrap(s, el)
    }
}
