//! Per-row memoized element builders for [`RowSpec::build`].
//!
//! Every `RowContent::Turn` variant (`Group`, `Events`, `Subagent`, `Question`, `Thought`, `Calls`)
//! reconstructs its own `Step`s directly from `loc` / `group: Rc<Vec<Loc>>` over its narrow message
//! span, eliminating whole-turn `turns::fold_with_flags` on row build, and keys its `rune::memo` on
//! its own slice rather than the growing turn's `*end`.

mod pending;
mod stream_key;
pub(super) use stream_key::reasoning_scan_and_meta;

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{self, Message, Part, Transcript};
use rune::{El, col, text};

use super::group_hash::{self, RowMemoContext, extra_after_for, steps_from_locs};
use super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::row_height::{
    FLAG_FENCE, FLAG_IMG, FLAG_LINK, FLAG_MATH, FLAG_MERMAID, FLAG_SES, FLAG_TICK, FLAG_UI,
    FLAG_VIDEO, TextScan, text_scan, text_scan_prefix, text_scan_prose,
};
use super::{
    EAGER_ROWS, Projection, ROW_BUILDS, RowContent, RowSpec, TurnRowKind, attachments,
    entries_in, footer_text, parts, prompt_dir, reply_hover, settled_tail, turn_tail,
};
use crate::TimelineHost;
use crate::detail::Category;
use crate::palette::Pal;
use crate::style::UI;
use crate::turns::{self, Block, Step};

pub(super) fn scan_may_have_ui(scan: TextScan, streaming: bool, body: &str) -> bool {
    scan.has(FLAG_UI)
        || (streaming && scan.has(FLAG_FENCE) && !body.ends_with('\n') && {
            let tail = body.rfind('\n').map_or(0, |i| i + 1);
            crate::genui::may_have_ui(&body[tail..], true)
        })
}

fn interrupted_divider<S: TimelineHost>(s: &S, p: &Pal, run: crate::compaction::Run) -> El {
    crate::compaction::divider_of(s, p, text(opencode_i18n::t!("ui.message.interrupted")).key("label").font(UI).color(p.faint), run)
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

pub(super) fn hold_math_if<S: TimelineHost>(s: &S, has_math: bool) {
    if has_math && let Some(m) = s.math_client() {
        m.hold();
    }
}

fn step_at<'a>(t: &'a Transcript, start: usize, at: turns::Loc, script_diffs: bool) -> (usize, Option<Step<'a>>) {
    let mi = start + at.entry as usize;
    (mi, at.step(&t.messages[start..(mi + 1).min(t.messages.len())], script_diffs))
}

pub(super) fn stack_turn_key<'a>(buf: &'a mut [u8; 160], owned: &'a mut String, session: &str, run: &str) -> &'a str {
    let total = session.len().saturating_add(1).saturating_add(run.len());
    if total <= buf.len() {
        let n = session.len();
        buf[..n].copy_from_slice(session.as_bytes());
        buf[n] = 0;
        buf[n + 1..total].copy_from_slice(run.as_bytes());
        std::str::from_utf8(&buf[..total]).unwrap_or("")
    } else {
        *owned = format!("{session}\u{0}{run}");
        owned.as_str()
    }
}

const TAG_NOTICE: u8 = 16;

fn notice_at(t: &Transcript, j: u32) -> Option<&model::Notice> {
    match t.messages.get(j as usize) {
        Some(Message::Notice(x)) => Some(x),
        _ => None,
    }
}

fn notice_memo_ver<S: TimelineHost>(s: &S, t: &Transcript, ctx: &TimelineRowCtx, base: super::group_hash::BaseStamp<'_>, n: &model::Notice, meta: (Option<u32>, Option<u32>, crate::compaction::Run, f32)) -> Option<u64> {
    use model::NoticeKind;
    if s.expanded().get_prefixed("ev-", &n.id).is_some() { return None; }
    let (alongside, from, run, pt) = meta;
    let mut h = DefaultHasher::new();
    (ctx.turn(base), ctx.fold_bounce_bits, n.id.as_str()).hash(&mut h);
    match &n.kind {
        NoticeKind::Idle => 0u8.hash(&mut h),
        NoticeKind::Moved { directory, .. } => (1u8, directory.as_str(), run).hash(&mut h),
        NoticeKind::Agent { .. } | NoticeKind::Model { .. } => {
            let pair = [Some(n), alongside.and_then(|j| notice_at(t, j))];
            let agent = pair.iter().flatten().find_map(|x| match &x.kind { NoticeKind::Agent { agent, .. } => Some(agent.as_str()), _ => None });
            let model = pair.iter().flatten().find_map(|x| match &x.kind { NoticeKind::Model { model, previous } => Some((model.as_ref(), previous.as_deref())), _ => None });
            let model_key = model.map(|(m, own_prev)| {
                let prev = from.and_then(|j| notice_at(t, j)).and_then(|f| match &f.kind { NoticeKind::Model { previous, .. } => previous.as_deref(), _ => None }).or(own_prev);
                let speed = if agent.is_none() && !prev.is_some_and(|x| x.provider == m.provider && x.id == m.id) { prev.and_then(|pr| s.model_speed_switch(m, pr)) } else { None };
                (m, prev, s.model_name(m), speed)
            });
            (2u8, agent, model_key, run).hash(&mut h);
        }
        NoticeKind::Instructions { sources } => (3u8, sources.as_slice(), pt.to_bits()).hash(&mut h),
        NoticeKind::Restart => (4u8, pt.to_bits()).hash(&mut h),
        NoticeKind::Job { id, description, script: None, required, .. } => (5u8, id.as_str(), description.as_str(), *required, pt.to_bits()).hash(&mut h),
        NoticeKind::Text(body) => (6u8, body.as_str(), pt.to_bits()).hash(&mut h),
        NoticeKind::Finished(_) | NoticeKind::Job { script: Some(_), .. } => return None,
    }
    Some(stamp_cache::hash_content_ver(TAG_NOTICE, h.finish()))
}

fn steps_through_last<'a>(t: &'a Transcript, start: usize, group: &[turns::Loc], script_diffs: bool) -> Option<(usize, Vec<Step<'a>>)> {
    let end = start + group.last()?.entry as usize + 1;
    steps_from_locs(group, &t.messages[start..end], script_diffs).map(|steps| (end, steps))
}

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
        let glide = if s.software_decorative_reduced() { rune::Spring::NONE } else { opencode_ui::roll::SLIDE };
        rune::el().w_full().h(Self::gap_height(s, height, divider)).inert().a11y_hidden().no_scroll_anchor().fold_glide(glide).fold_feather(0.0)
    }

    pub(super) fn apply_shell(&self, p: &Pal, shell: Option<RowShell<'_>>, el: El) -> El {
        let Some(sh) = shell else { return el };
        let el = if sh.highlighted { el.fill(p.accent.alpha(0.12)).radius(8.0) } else { el };
        sh.marks.attach_row(&self.key, el, sh.shaped).focus_return(sh.focus_key)
    }

    fn notice_el<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, n: &model::Notice, meta: (Option<u32>, Option<u32>, crate::compaction::Run, f32)) -> El {
        let (alongside, from, run, pt) = meta;
        let top = if crate::turn_errors::is_divider(n) { 0.0 } else { pt };
        col().w_full().pt(top).child(crate::turn_errors::notice_in_row(s, p, &self.key, n, alongside.and_then(|j| notice_at(t, j)), from.and_then(|j| notice_at(t, j)), run))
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
        let (message, full_len) = (t.messages[mi].id(), body.len());
        let paced = s.line_hold().paced(&t.session, message, part);
        let shown_body = paced.filter(|&n| body.is_char_boundary(n)).map_or(body, |n| &body[..n]);
        let streaming = live || paced.is_some();
        let proof = streaming.then(|| t.text_append_proof(mi, part)).flatten();
        let body_scan = text_scan_prefix(scan, (shown_body.len() < full_len).then_some(proof).flatten(), shown_body, full_len);
        let reveal = if streaming { fade } else { 0.0 };
        self.text_row_shown(s, p, t, mi, part, shown_body, full_len, reveal, live, streaming, pt, footer, body_scan, proof)
    }

    #[allow(clippy::too_many_arguments)]
    fn text_row_shown<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, mi: usize, part: usize, shown_body: &str, full_len: usize, reveal: f32, live: bool, streaming: bool, pt: f32, footer: bool, body_scan: Option<TextScan>, proof: Option<model::TextAppendProof>) -> El {
        let (message, prompt) = (t.messages[mi].id(), prompt_dir(t, mi));
        let stream_key = stream_key::for_text_part(s, &t.session, message, part, &self.key, shown_body.len(), full_len, streaming, proof);
        let facts = super::row_height::reply_facts(shown_body, stream_key.map(|k| k.epoch));
        let media_skip = if !streaming && s.transcript_media() && body_scan.map_or_else(|| shown_body.contains('`'), |sc| sc.has(FLAG_TICK))
            && crate::media::Config::read(true, s.knobs()).dedupe == crate::media::Dedupe::Tools {
            crate::media::turn::turn_tool_media(&t.messages[crate::media::turn::turn_range(t, mi)], s.timeline_detail())
        } else { Vec::new() };
        let (md_el, max_w, pl) = super::markdown_view_top(s, p, &t.session, &self.key, shown_body, reveal, streaming, Some(message), prompt, body_scan, &media_skip, stream_key);
        // Retire the outgoing split wrappers synchronously when this becomes
        // a table. Matched document rows keep their own reveal tracks.
        let md_el = if body_scan.is_some_and(|sc| sc.has(super::row_height::FLAG_PIPE)) {
            md_el.child_exit(rune::Transition::none())
        } else { md_el };
        let md_el = if facts.trim > 0.0 { md_el.mb(-facts.trim) } else { md_el };
        let landing = s.working_state().settling_owner_for(&t.session, &self.key, message, part)
            .or_else(|| streaming.then(|| crate::working::row_owner(s, &t.session, &self.key, message, part)).flatten());
        // An open drawing grows, but the canonical layout may shrink. Release Rune's
        // streaming height floor at the close, even before text.ended. The same live
        // tail GrowTrack keeps its velocity and the row's landing callback.
        let row = self.wrap_text(s, max_w, pl, streaming, landing, col().w_full().pt(if shown_body.trim().is_empty() { 0.0 } else { pt }).child(md_el));
        let row = if facts.release_floor { row.streaming(false) } else { row };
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
    pub(super) fn build_with<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, ctx: &TimelineRowCtx, shell: Option<RowShell<'_>>, cache: Option<CacheWrite>) -> El {
        let eager = EAGER_ROWS.get();
        if let RowContent::Gap { height, divider } = &self.content {
            let h_bits = Self::gap_height(s, *height, *divider).to_bits();
            if !eager {
                return rune::memo(self.key.as_str(), (h_bits, ctx.reduced_motion, ctx.software_decorative_reduced), || {
                    ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                    Self::gap_el(s, *height, *divider)
                });
            }
            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
            return Self::gap_el(s, *height, *divider);
        }
        let fade = ctx.fade;
        let find_ver = cache.map_or_else(|| s.find_row_version(&self.key), |c| c.find_ver);
        let cx = RowMemoContext { base: ctx.base(&t.session, find_ver, self.streaming) };
        if !eager {
            match &self.content {
                RowContent::TurnText { message, part, live, pt } => {
                    if let Message::Assistant(a) = &t.messages[*message]
                        && let Some(Part::Text { text: body }) = a.parts.get(*part)
                    {
                        let hold = s.line_hold();
                        let paced = (!hold.is_empty()).then(|| hold.paced(&t.session, &a.id, *part)).flatten();
                        let streaming = *live || paced.is_some();
                        let proof = t.text_append_proof(*message, *part);
                        let (shown_len, body_scan, paced_slice) = if let Some(n) = paced {
                            let full = body.as_cow();
                            let cut = if full.is_char_boundary(n) { n } else { full.len() };
                            let scan = if cut < body.len() {
                                text_scan_prefix(None, proof, &full[..cut], body.len())
                                    .unwrap_or_else(|| text_scan(None, None, &full[..cut], false))
                            } else {
                                text_scan(a.part_gen(*part), proof, &full, *live)
                            };
                            (cut, scan, (cut < body.len()).then_some(cut))
                        } else {
                            (body.len(), text_scan_prose(a.part_gen(*part), proof, body, *live), None)
                        };
                        let ui_on = (body_scan.has(FLAG_UI)
                            || (streaming
                                && body_scan.has(FLAG_FENCE)
                                && body.with_str(|b| scan_may_have_ui(body_scan, true, paced_slice.map_or(b, |n| &b[..n])))))
                            && s.code_block_lang("ui");
                        let dw = if ui_on { crate::genui::width(s).to_bits() } else if body_scan.has(FLAG_MERMAID) { crate::genui::diagram_width(s).to_bits() } else { 0 };
                        let line = (ctx.experiments_ver, paced);
                        let has_fence = body_scan.has(FLAG_FENCE);
                        let copied = has_fence.then(|| crate::copied::stamp(s));
                        let wrap = has_fence.then(|| (ctx.wrap_code, group_hash::code_wrap_stamp(s.code_wrap_overrides(), &self.key)));
                        let has_math = body_scan.has(FLAG_MATH);
                        hold_math_if(s, has_math);
                        let math_gen = has_math.then(|| rune_kit::math::version(&self.key));
                        let footer = ctx.last_text_part == Some((*message, *part));
                        let pictures = (body_scan.has(FLAG_IMG) || body_scan.has(FLAG_LINK)).then(|| {
                            let m = s.media_store();
                            let directory = s.session_directory(&t.session);
                            (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str()), directory)
                        });
                        let own = parts::has_reply_hover(t, *message, *part, *live, footer).then(|| t.messages[*message].id());
                        let chips = body_scan.has(FLAG_SES).then(|| body.with_str(|b| crate::session_chips::version(s, paced_slice.map_or(b, |n| &b[..n]))));
                        let code = (!streaming && body_scan.has(FLAG_TICK)).then(|| s.code_links_version(&t.session));
                        let videos = (!streaming && body_scan.has(FLAG_VIDEO))
                            .then(|| (s.media_store().videos.version(), s.session_directory(&t.session)));
                        let inline_media = (!streaming && s.transcript_media() && body_scan.has(FLAG_TICK))
                            .then(|| crate::media::turn::text_media_stamp(s, t, *message, ctx.media_cfg, ctx.detail));
                        let reveal = if streaming { fade } else { 0.0 };
                        let claiming = s.working_state().settling_row(&t.session, &self.key, &a.id, *part);
                        let ver = (
                            cx.base,
                            (body_scan.hash, shown_len),
                            [*live, ui_on, claiming],
                            [pt.to_bits(), reveal.to_bits()],
                            dw,
                            body_scan.has(FLAG_FENCE).then(|| (body.with_str(|b| s.diagrams().hidden_in(paced_slice.map_or(b, |n| &b[..n]))), body_scan.has(FLAG_MERMAID).then(rune_kit::mermaid::web_ready_generation))),
                            line,
                            (copied, wrap, math_gen, pictures, chips, own, (code, videos, inline_media)),
                        );
                        let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_TURN_TEXT, ver);
                        if let Some(w) = cache && !streaming && !claiming && !body_scan.has(FLAG_UI) && !body_scan.has(FLAG_MERMAID) && !body_scan.has(FLAG_SES) {
                            let turn_end = stamp_cache::turn_dep_end(t, *message);
                            let dep_end = if turn_end != usize::MAX || (s.transcript_media() && body_scan.has(FLAG_TICK)) {
                                turn_end
                            } else {
                                *message + 1
                            };
                            stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, dep_end, has_math, has_math, None, Box::new([]));
                        }
                        return self.memo_row_hashed(p, shell, ver_hash, || {
                            let full = body.as_cow();
                            let shown_body = paced_slice.map_or(full.as_ref(), |n| &full[..n]);
                            if has_math {
                                rune_kit::math::collect(&self.key, || {
                                    self.text_row_shown(s, p, t, *message, *part, shown_body, body.len(), reveal, *live, streaming, *pt, footer, Some(body_scan), proof)
                                })
                            } else {
                                self.text_row_shown(s, p, t, *message, *part, shown_body, body.len(), reveal, *live, streaming, *pt, footer, Some(body_scan), proof)
                            }
                        });
                    }
                }
                RowContent::Turn { start, end, pt, detail: row } => {
                    let block = row.block as usize;
                    let (end, turn_live) = proj.turn_bounds(*start, *end, row.live);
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
                            let range = group.first().zip(group.last()).map_or(*start..end, |(f, l)| *start + f.entry as usize..*start + l.entry as usize + 1);
                            let mounted = open || shutting;
                            let resolve = || group_hash::plan::resolve(s, t, &self.key, *start, group, live, after, mounted).map(|p| p.plan);
                            let plan = if mounted && fold.is_none() { resolve() } else { None };
                            // A thought-only or work-only group draws its own disclosure, not a virtual list.
                            let special = if mounted && fold.is_some() && !group.is_empty() {
                                steps_from_locs(group, &t.messages[*start..range.end], script_diffs)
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
                                    .then(|| group_hash::events_tile_stamp(s, group, &t.messages[*start..range.end], script_diffs))
                                    .flatten();
                                let closed_hash = (!open && !shutting).then_some(slice_hash);
                                if live && let Some(sh) = closed_hash { turns::note_live_slice(&self.key, sh); }
                                let label_settling = !live && turns::group_settling(s, &self.key, closed_hash);
                                let settling_tail = open && s.expanded().is_settling_tail(&disclosure);
                                let hdr_stamp = s.ends().recall.marks(&t.session).group_header_stamp(&disclosure, mounted);
                                let ver = (
                                    turn_cx,
                                    slice_hash,
                                    ((open || shutting).then_some((*start, range.end)), group.is_empty().then_some(block), group.digest, hdr_stamp),
                                    ([live, label_settling, open, shutting, after, settling_tail, ctx.springing], s.expanded().opening_tail_skip(&disclosure), s.expanded().opening_tail_until(&disclosure).map(f64::to_bits)),
                                    [pt.to_bits(), fade.to_bits(), ctx.fold_bounce_bits],
                                    (open_aux.as_ref().map(|(_, stamp)| stamp), tile_ver),
                                );
                                let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_GROUP, ver);
                                if let Some(w) = cache && !live && !label_settling && !settling_tail && !group.is_empty() && !(ctx.tiles() && disclosure.contains(":events:")) && open_aux.as_ref().is_none_or(|(d, _)| !d.skip_stamp_cache()) {
                                    stamp_cache::store_group(s, t, self, proj, ctx, w, ver_hash, range.end, open_aux);
                                }
                                return self.memo_row_hashed(p, shell, ver_hash, || {
                                    // A closed row only looks for its old heading on an actual memo miss.
                                    let plan = if !mounted && fold.is_none() { resolve() } else { plan };
                                    if let Some(plan) = plan {
                                        return self.wrap(s, turns::planned_group(s, p, &t.session, &self.key, &plan, *start..range.end, live, fade).pt(*pt));
                                    }
                                    if !group.is_empty()
                                        && let Some(steps) = special.or_else(|| steps_from_locs(group, &t.messages[*start..range.end], script_diffs))
                                    {
                                        let extra_after = extra_after_for(&steps, after);
                                        return self.wrap(s, turns::group(s, p, &t.session, &self.key, &steps, group, *start..range.end, live, fade, &extra_after).pt(*pt));
                                    }
                                    let visible = &t.messages[..t.visible_len(s.session_revert(&t.session))];
                                    let blocks = turns::fold_with_flags((&t.session, *start), &entries_in(visible, &t.messages[*start..end], &detail), turn_live, &detail, script_diffs, flatten_cm);
                                    self.wrap_block(s, &t.session, &blocks, block, turn_live, flat_exec, turns::block_row(s, p, &t.session, &blocks, block, *start..end, turn_live, fade, *pt, flat_exec))
                                });
                            }
                        }
                        TurnRowKind::Events { group } => {
                            if let Some((first, last)) = group.first().zip(group.last()) {
                                let range = *start + first.entry as usize..*start + last.entry as usize + 1;
                                let open = s.expanded().contains(&self.key);
                                let shutting = !open && crate::disclosure::is_shutting(s, &self.key);
                                let tile_ver = group_hash::events_tile_stamp(s, group, &t.messages[*start..range.end], script_diffs);
                                let ver = (turn_cx, group_hash::of(s, t, range.clone(), true, &detail, script_diffs, flatten_cm), group.as_ref(), pt.to_bits(), ([open, shutting], tile_ver));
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
                            if let (mi, Some(step)) = step_at(t, *start, *at, script_diffs) {
                                let sub_ver = group_hash::subagent_row_stamp(s, &t.session, &step);
                                let ver = (turn_cx, group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm), *at, sub_ver, pt.to_bits());
                                return self.memo_row(p, shell, stamp_cache::TAG_SUBAGENT, ver, || {
                                    self.wrap(s, turns::subagent_row(s, p, &t.session, &step, block).pt(*pt))
                                });
                            }
                        }
                        TurnRowKind::Question { loc: at } => {
                            if let (mi, Some(Step::Tool { id, status, payload, .. })) = step_at(t, *start, *at, script_diffs) {
                                let expanded = s.expanded();
                                let (open, shutting) = expanded.open_and_shutting_prefixed("question-", id, true);
                                let ver = (turn_cx, group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm), *at, ([open, shutting], expanded.stamp_parts("tool:", id, "")), pt.to_bits(), (s.tool_row_action_version(id), s.session_directory(&t.session), crate::copied::stamp(s)));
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
                            if let (_, Some(Step::Tool { id, status, payload, .. })) = step_at(t, *start, *at, script_diffs) {
                                return self.wrap(s, crate::tools::secret::view(s, p, &t.session, id, status, payload).pt(*pt));
                            }
                        }
                        TurnRowKind::Thought { thinking, group } => {
                            if let Some((first, last)) = group.first().zip(group.last()) {
                                let range = *start + first.entry as usize..*start + last.entry as usize + 1;
                                let slice = &t.messages[*start..range.end];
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
                                                    let (scan, meta) = stream_key::reasoning_scan_and_meta(s, t, *start + loc.entry as usize, loc.part as usize, msg, &self.key, cow.as_ref(), part_streaming);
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
                                    let async_ver = (has_math.then(|| super::row_height::math_row_version_tracked(&self.key)), has_mermaid.then(|| (s.diagrams().open_id(), rune_kit::mermaid::web_ready_generation())));
                                    let ver = (turn_cx, content_hash, group.as_ref(), [live, *thinking, open, shutting], [pt.to_bits(), fade.to_bits()], copied, async_ver);
                                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_THOUGHT, ver);
                                    if let Some(w) = cache && !live {
                                        stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, range.end, has_math, has_math, None, Box::new([]));
                                    }
                                    return self.memo_row_hashed(p, shell, ver_hash, || {
                                        let build = || self.wrap(s, turns::thought_row_with_stream(s, p, &steps, &stream_meta, live, *thinking, fade, *pt));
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
                                if let Some(steps) = steps_from_locs(group, slice, script_diffs) {
                                    let after = flat_exec && *after_changes;
                                    let eff_script = script_loc.filter(|_| flat_exec);
                                    let aux = cx.tools_aux(s, &steps);
                                    let tool_media_ver = s.transcript_media().then(|| crate::media::turn::tool_media_stamp(t, *start, ctx.media_cfg));
                                    let script_file_ver = (*ckind == turns::Calls::Files && crate::tools::script::has_open_fallback(s, &t.session, &steps)).then(|| s.script_file_version(&t.session));
                                    let ver = (turn_cx, group_hash::detail_of(s, t, range.clone(), &detail, script_diffs, flatten_cm), (group.as_ref(), *ckind, after, eff_script), live, pt.to_bits(), aux, (tool_media_ver, script_file_ver));
                                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_CALLS, ver);
                                    if let Some(w) = cache && !live {
                                        let dep_end = if s.transcript_media() { stamp_cache::turn_dep_end(t, *start) } else { range.end };
                                        stamp_cache::store_with_files(s, t, self, proj, ctx, w, ver_hash, dep_end, false, false, Some(s.shell_output_version()), script_file_ver, stamp_cache::collect_action_ids(&steps));
                                    }
                                    return self.memo_row_hashed(p, shell, ver_hash, || {
                                        with_calls_output_after(eff_script, slice, script_diffs, &steps, |out_after| {
                                            self.wrap_calls(s, &t.session, *ckind, &steps, live, after, turns::calls_row(s, p, &t.session, *ckind, &steps, live, after, out_after, *pt))
                                        })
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
                    let sealing = ids.1.and_then(|id| s.working_state().sealed_footer_id(&t.session, id));
                    let ver = (
                        cx.base,
                        ids,
                        ([*interrupted, *sources, keep_copy], sealing),
                        crate::copied::stamp(s),
                        (meta, chip),
                        (favicons, footer_ver, footer_info, turn_media_ver),
                    );
                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_TURN_FOOTER, ver);
                    if let Some(w) = cache && sealing.is_none() {
                        stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, stamp_cache::turn_dep_end(t, reply.unwrap_or(anchor)), false, false, None, Box::new([]));
                    }
                    return self.memo_row_hashed(p, shell, ver_hash, || {
                        self.wrap(s, settled_tail(s, p, t, reply, anchor, *interrupted, *sources, keep_copy))
                    });
                }
                RowContent::TurnTail { reply, anchor, detail: tail_detail } => {
                    let (reply, anchor) = (reply.map(|i| i as usize), *anchor as usize);
                    let ver_hash = stamp_cache::turn_tail_ver_hash(s, t, ctx, cx.base, &self.key, reply, anchor, tail_detail);
                    return self.memo_row_hashed(p, shell, ver_hash, || {
                        let (el, fold) = turn_tail(s, p, t, &self.key, &tail_detail.run, reply, anchor, tail_detail.busy, tail_detail.tail, fade);
                        self.wrap_tail(s, el, fold)
                    });
                }
                RowContent::TurnDiff { from, detail: diff } => {
                    let id = t.messages[diff.idle as usize].id();
                    let state = s.turn_diff(&t.session, from);
                    let expanded = s.expanded();
                    let (open, shutting) = expanded.open_and_shutting_prefixed("turn-diff:", id, false);
                    let ver = (
                        cx.base,
                        (id, &**from, &*diff.files, diff.pt.to_bits()),
                        (ctx.fold, [open, shutting], expanded.stamp_parts("tool:turn-diff-", id, "/"), crate::turn_diff::gap_stamp(expanded, &t.session, id), s.session_directory(&t.session)),
                        crate::turn_diff::state_stamp(&state, open || shutting),
                    );
                    return self.memo_row(p, shell, stamp_cache::TAG_TURN_DIFF, ver, || {
                        self.wrap(s, crate::turn_diff::view_state(s, p, &t.session, id, from, &diff.files, diff.pt, state))
                    });
                }
                RowContent::TurnDivider(run) => {
                    let ver = (cx.base, *run);
                    return self.memo_row(p, shell, stamp_cache::TAG_TURN_DIVIDER, ver, || {
                        self.wrap(s, interrupted_divider(s, p, *run))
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
                RowContent::Notice { message, alongside, from, run, pt } => {
                    let meta = (*alongside, *from, *run, *pt);
                    if let Message::Notice(n) = &t.messages[*message as usize]
                        && let Some(ver_hash) = notice_memo_ver(s, t, ctx, cx.base, n, meta)
                    {
                        return self.memo_row_hashed(p, shell, ver_hash, || self.wrap(s, self.notice_el(s, p, t, n, meta)));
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
                Message::Notice(n) => self.notice_el(s, p, t, n, (*alongside, *from, *run, *pt)),
                _ => unreachable!(),
            },
            RowContent::PendingNotice(id, _, pt) => {
                match s.inbox_for(&t.session).and_then(|i| i.waiting_notices().find(|n| n.id == **id)) {
                    Some(n) => col().w_full().pt(*pt).child(crate::turn_errors::notice_in_row(s, p, &self.key, n, None, None, crate::compaction::Run::default())),
                    None => col(),
                }
            }
            RowContent::Error { message, pt } => match &t.messages[*message] {
                Message::Assistant(a) => crate::turn_errors::error(s, p, a).pt(*pt),
                _ => unreachable!(),
            },
            RowContent::Compaction { message, piece, run } => match &t.messages[*message as usize] {
                Message::Compaction(c) => crate::compaction::view(s, p, c, *piece, *run),
                _ => unreachable!(),
            },
            RowContent::PendingFooter => parts::pending_footer_row(s, p),
            RowContent::CompactionQueued(run) => crate::compaction::queued(s, p, *run),
            RowContent::TurnDivider(run) => interrupted_divider(s, p, *run),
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
                        let scan = text_scan_prose(a.part_gen(*part), t.text_append_proof(*message, *part), body, *live);
                        return body.with_str(|b| self.text_row(s, p, t, *message, *part, b, fade, *live, *pt, footer_text(t, *message, *part), Some(scan)));
                    }
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            },
            RowContent::Turn { start, end, pt, detail: row } => {
                let block = row.block as usize;
                let (end, turn_live) = proj.turn_bounds(*start, *end, row.live);
                let live = turn_live && row.live;
                let detail = s.timeline_detail();
                let script_diffs = s.full_codemode(&t.session);
                let flatten_cm = s.flatten_code_mode();
                let flat_exec = script_diffs && !flatten_cm;
                match &row.kind {
                    TurnRowKind::Group { after_changes, group, fold } => {
                        let mounted = s.expanded().contains(&self.key) || crate::disclosure::is_shutting(s, &self.key);
                        if fold.is_none() && let Some(last) = group.last()
                            && let Some(prepared) = group_hash::plan::resolve(s, t, &self.key, *start, group, live, flat_exec && *after_changes, mounted)
                        {
                            let span = *start..*start + last.entry as usize + 1;
                            return self.wrap(s, turns::planned_group(s, p, &t.session, &self.key, &prepared.plan, span, live, fade).pt(*pt));
                        }
                        if let Some((grp_end, steps)) = steps_through_last(t, *start, group, script_diffs) {
                            let extra_after = extra_after_for(&steps, flat_exec && *after_changes);
                            return self.wrap(
                                s,
                                turns::group(s, p, &t.session, &self.key, &steps, group, *start..grp_end, live, fade, &extra_after).pt(*pt),
                            );
                        }
                    }
                    TurnRowKind::Events { group } => {
                        if let Some((_, steps)) = steps_through_last(t, *start, group, script_diffs) {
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
                        if let Some((_, steps)) = steps_through_last(t, *start, group, script_diffs) {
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
                                            Some(stream_key::reasoning_scan_and_meta(s, t, *start + loc.entry as usize, loc.part as usize, msg, &self.key, cow.as_ref(), part_streaming).1)
                                        }
                                        _ => None,
                                    })
                                    .collect()
                            } else {
                                Vec::new()
                            };
                            return self.wrap(s, turns::thought_row_with_stream(s, p, &steps, &stream_meta, live, *thinking, fade, *pt));
                        }
                    }
                    TurnRowKind::Calls { kind: ckind, after_changes, script_loc, group } => {
                        if let Some(last) = group.last() {
                            let hi_entry = script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
                            let slice = &t.messages[*start..*start + hi_entry as usize + 1];
                            if let Some(steps) = steps_from_locs(group, slice, script_diffs) {
                                let after = flat_exec && *after_changes;
                                return with_calls_output_after(script_loc.filter(|_| flat_exec), slice, script_diffs, &steps, |out_after| {
                                    self.wrap_calls(s, &t.session, *ckind, &steps, live, after, turns::calls_row(s, p, &t.session, *ckind, &steps, live, after, out_after, *pt))
                                });
                            }
                        }
                    }
                    TurnRowKind::Fallback { .. } => {}
                }
                let visible = &t.messages[..t.visible_len(s.session_revert(&t.session))];
                let blocks = turns::fold_with_flags((&t.session, *start), &entries_in(visible, &t.messages[*start..end], &detail), turn_live, &detail, script_diffs, flatten_cm);
                return match blocks.get(block) {
                    Some(Block::Text { body, live, msg, part, .. }) => {
                        let mi = start + msg;
                        body.with_str(|b| self.text_row(s, p, t, mi, *part, b, fade, *live, *pt, footer_text(t, mi, *part), None))
                    }
                    _ => self.wrap_block(s, &t.session, &blocks, block, turn_live, flat_exec, turns::block_row(s, p, &t.session, &blocks, block, *start..end, turn_live, fade, *pt, flat_exec)),
                };
            }
        };
        self.wrap(s, el)
    }
}
