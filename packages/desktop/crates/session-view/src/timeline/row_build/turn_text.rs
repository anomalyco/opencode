//! Memoized and unmemoized row builders for assistant text parts (`RowContent::TurnText`).

use opencode_kit::model::{self, Message, Part, Transcript};
use rune::{El, col};

use super::RowShell;
use super::super::group_hash::RowMemoContext;
use super::super::row_height::{
    FLAG_FENCE, FLAG_IMG, FLAG_LINK, FLAG_MATH, FLAG_MERMAID, FLAG_SES, FLAG_TICK,
    FLAG_UI, FLAG_VIDEO, TextScan, reply_facts, text_scan, text_scan_prefix, text_scan_prose,
};
use super::super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::super::{Projection, RowContent, RowSpec, footer_text, markdown_view_top, parts, prompt_dir, reply_hover};
use crate::TimelineHost;
use crate::palette::Pal;

pub(in crate::timeline) fn scan_may_have_ui(scan: TextScan, streaming: bool, body: &str) -> bool {
    scan.has(FLAG_UI)
        || (streaming && scan.has(FLAG_FENCE) && !body.ends_with('\n') && {
            let tail = body.rfind('\n').map_or(0, |i| i + 1);
            crate::genui::may_have_ui(&body[tail..], true)
        })
}

impl RowSpec {
    /// Only the text immediately above the live status lane can use its gap.
    /// An intervening tool can leave this as the last text in the transcript.
    pub(super) fn stream_room(&self, proj: &Projection) -> f32 {
        // Pending prompts and a turn diff can sit below the status lane.
        for i in (1..proj.len()).rev() {
            match proj.get(i).map(|r| &r.content) {
                Some(RowContent::TurnTail { detail, .. }) if detail.busy && proj.get(i - 1).is_some_and(|r| r.key == self.key) => {
                    return (detail.tail + crate::working::LANE_TEXT_TOP) * 0.5;
                }
                Some(RowContent::Pending { .. } | RowContent::PendingFooter | RowContent::TurnDiff { .. }
                    | RowContent::CompactionQueued(_) | RowContent::ForkOrigin(_) | RowContent::Gap { .. }) => continue,
                _ => break,
            }
        }
        0.0
    }

    /// A reply's text part (part `part` of message `mi`), its words held back for Grow, then
    /// show (`line_reveal`). The text a turn's footer copies shares its tail's hover
    /// (`reply_hover`), the tail being a row of its own under it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn text_row<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        mi: usize,
        part: usize,
        body: &str,
        fade: f32,
        live: bool,
        pt: f32,
        proj: &Projection,
        scan: Option<TextScan>,
    ) -> El {
        let (message, full_len) = (t.messages[mi].id(), body.len());
        let (paced, reveal) = s.line_hold().presentation(&t.session, message, part, fade);
        let shown_body = paced.filter(|&n| body.is_char_boundary(n)).map_or(body, |n| &body[..n]);
        let streaming = live || paced.is_some() || s.working_state().settling_row(&t.session, &self.key, message, part);
        let proof = streaming.then(|| t.text_append_proof(mi, part)).flatten();
        let body_scan = text_scan_prefix(scan, (shown_body.len() < full_len).then_some(proof).flatten(), shown_body, full_len);
        let room = if streaming { self.stream_room(proj) } else { 0.0 };
        self.text_row_shown(s, p, t, mi, part, shown_body, full_len, reveal, live, streaming, pt, footer_text(t, mi, part), room, body_scan, proof, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn text_row_shown<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        mi: usize,
        part: usize,
        shown_body: &str,
        full_len: usize,
        reveal: f32,
        live: bool,
        streaming: bool,
        pt: f32,
        footer: bool,
        room: f32,
        body_scan: Option<TextScan>,
        proof: Option<model::TextAppendProof>,
        resolved_chips: Option<Vec<crate::session_chips::ResolvedChip>>,
    ) -> El {
        let (message, prompt) = (t.messages[mi].id(), prompt_dir(t, mi));
        let stream_key = super::stream_key::for_text_part(s, &t.session, message, part, &self.key, shown_body.len(), full_len, streaming, proof);
        let facts = reply_facts(shown_body, stream_key.map(|k| k.epoch));
        let media_skip = if !streaming && s.transcript_media() && ((body_scan.is_none_or(|sc| sc.has(FLAG_TICK)) && opencode_kit::path::mentions_inline_media(shown_body)) || s.reply_index(&t.session).is_some_and(|i| i.contains(message)))
            && crate::media::Config::read(true, s.knobs()).dedupe == crate::media::Dedupe::Tools {
            crate::media::turn::turn_tool_media(&t.messages[crate::media::turn::turn_range(t, mi)], s.timeline_detail())
        } else { Vec::new() };
        let (md_el, max_w, pl) = markdown_view_top(s, p, &t.session, &self.key, shown_body, reveal, streaming, (message, part), prompt, body_scan, &media_skip, stream_key, resolved_chips);
        // A late delimiter (or EOF) can replace prefix + tail with one document.
        // Keep its parent stable and retire the old blocks in the same paint.
        let md_el = opencode_ui::virtual_key::with_prefixed_key(&self.key, "-markdown", |k| md_el.key(k))
            .child_exit(rune::Transition::none());
        let md_el = if facts.trim > 0.0 { md_el.mb(-facts.trim) } else { md_el };
        let landing = s.working_state().settling_owner_for(&t.session, &self.key, message, part)
            .or_else(|| streaming.then(|| crate::working::row_owner(s, &t.session, &self.key, message, part)).flatten());
        // An open drawing grows, but the canonical layout may shrink. Release Rune's
        // streaming height floor at the close, even before text.ended. The same live
        // tail GrowTrack keeps its velocity and the row's landing callback.
        let row = self.wrap_text(s, max_w, pl, streaming, landing, col().w_full().pt(if shown_body.trim().is_empty() { 0.0 } else { pt }).child(md_el));
        // Cards and diagrams keep their own edge.
        let row = if streaming && facts.trim > 0.0 && !facts.release_floor
            && !s.reduced_motion() && !s.software_decorative_reduced()
        {
            row.adaptive_stream(room)
        } else { row };
        // Keep md-tail and its reveal while the last ink lands, but tell the
        // growth track it has the final target. Otherwise it still paces the
        // last fraction of a line as if more text were coming.
        let final_target = !live && shown_body.len() == full_len;
        let row = if facts.release_floor || final_target { row.streaming(false) } else { row };
        match reply_hover(t, mi, part, live, footer) {
            Some(group) => row.hover_group_shared(group).hover_motion(crate::style::INSTANT, crate::style::INSTANT),
            None => row,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn memo_turn_text_row<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        proj: &Projection,
        ctx: &TimelineRowCtx,
        cx: &RowMemoContext<'_>,
        shell: Option<RowShell<'_>>,
        cache: Option<CacheWrite>,
        (message, part, live, pt): (usize, usize, bool, f32),
    ) -> Option<El> {
        let Message::Assistant(a) = &t.messages[message] else {
            return None;
        };
        let Some(Part::Text { text: body }) = a.parts.get(part) else {
            return None;
        };
        let fade = ctx.fade;
        let (paced, reveal) = s.line_hold().presentation(&t.session, &a.id, part, fade);
        let claiming = s.working_state().settling_row(&t.session, &self.key, &a.id, part);
        let streaming = live || paced.is_some() || claiming;
        let proof = t.text_append_proof(message, part);
        let (shown_len, body_scan, paced_slice, cached_full) = if let Some(n) = paced {
            let full = body.as_cow();
            let cut = if full.is_char_boundary(n) { n } else { full.len() };
            let scan = if cut < body.len() {
                text_scan_prefix(None, proof, &full[..cut], body.len())
                    .unwrap_or_else(|| text_scan(None, None, &full[..cut], false))
            } else {
                text_scan(a.part_gen(part), proof, &full, live)
            };
            (cut, scan, (cut < body.len()).then_some(cut), Some(full))
        } else {
            (body.len(), text_scan_prose(a.part_gen(part), proof, body, live), None, None)
        };
        let ui_on = (body_scan.has(FLAG_UI)
            || (streaming
                && body_scan.has(FLAG_FENCE)
                && body.with_str(|b| scan_may_have_ui(body_scan, true, paced_slice.map_or(b, |n| &b[..n])))))
            && s.code_block_lang("ui");
        let dw = if ui_on { crate::genui::width_for(s, Some(&t.session)).to_bits() } else if body_scan.has(FLAG_MERMAID) { crate::genui::diagram_width_for(s, Some(&t.session)).to_bits() } else { 0 };
        let line = (ctx.experiments_ver, paced);
        let has_fence = body_scan.has(FLAG_FENCE);
        let copied = has_fence.then(|| crate::copied::stamp(s));
        let wrap = has_fence.then(|| (ctx.wrap_code, s.code_wrap_row_info(&self.key).0));
        let has_math = body_scan.has(FLAG_MATH);
        super::hold_math_if(s, has_math);
        let math_gen = has_math.then(|| rune_kit::math::version(&self.key));
        let footer = ctx.last_text_part == Some((message, part));
        let room = if streaming { self.stream_room(proj) } else { 0.0 };
        let pictures = (body_scan.has(FLAG_IMG) || body_scan.has(FLAG_LINK)).then(|| {
            let m = s.media_store();
            let directory = s.session_directory(&t.session);
            (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str()), directory)
        });
        let own = parts::has_reply_hover(t, message, part, live, footer).then(|| t.messages[message].id());
        let (chips, resolved_chips) = if body_scan.has(FLAG_SES) {
            let (ver, resolved) = body.with_str(|b| {
                crate::session_chips::resolve_with_version(s, paced_slice.map_or(b, |n| &b[..n]))
            });
            (Some(ver), Some(resolved))
        } else {
            (None, None)
        };
        let code = (!streaming && body_scan.has(FLAG_TICK)).then(|| s.code_links_version(&t.session));
        let videos = (!streaming && body_scan.has(FLAG_VIDEO))
            .then(|| (s.media_store().videos.version(), s.session_directory(&t.session)));
        let inline_media = (!streaming && s.transcript_media() && (body.may_have_inline_media() || s.reply_index(&t.session).is_some_and(|i| i.contains(t.messages[message].id()))))
            .then(|| crate::media::turn::text_media_stamp(s, t, message, ctx.media_cfg, ctx.detail));
        let ver = (
            cx.base,
            (body_scan.hash, shown_len),
            [live, ui_on, claiming, footer, ctx.assistive && cfg!(not(target_arch = "wasm32"))],
            [pt.to_bits(), reveal.to_bits(), room.to_bits()],
            dw,
            has_fence.then(|| {
                let hidden = s.diagrams().is_open()
                    .then(|| body.with_str(|b| s.diagrams().hidden_in(paced_slice.map_or(b, |n| &b[..n]))))
                    .flatten();
                (hidden, body_scan.has(FLAG_MERMAID).then(rune_kit::mermaid::web_ready_generation))
            }),
            line,
            (copied, wrap, math_gen, pictures, chips, own, (code, videos, inline_media)),
        );
        let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_TURN_TEXT, ver);
        if let Some(w) = cache && !streaming && !claiming && !body_scan.has(FLAG_UI) && !body_scan.has(FLAG_MERMAID) && !body_scan.has(FLAG_SES) {
            let turn_end = stamp_cache::turn_dep_end(t, message);
            let dep_end = if turn_end != usize::MAX || inline_media.is_some() {
                turn_end
            } else {
                message + 1
            };
            stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, dep_end, has_math, has_math, None, Box::new([]));
        }
        Some(self.memo_row_hashed(p, shell, ver_hash, || {
            let full = cached_full.unwrap_or_else(|| body.as_cow());
            let shown_body = paced_slice.map_or(full.as_ref(), |n| &full[..n]);
            if has_math {
                rune_kit::math::collect(&self.key, || {
                    self.text_row_shown(s, p, t, message, part, shown_body, body.len(), reveal, live, streaming, pt, footer, room, Some(body_scan), proof, resolved_chips)
                })
            } else {
                self.text_row_shown(s, p, t, message, part, shown_body, body.len(), reveal, live, streaming, pt, footer, room, Some(body_scan), proof, resolved_chips)
            }
        }))
    }

    pub(super) fn build_turn_text_unmemoized<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        proj: &Projection,
        fade: f32,
        (message, part, live, pt): (usize, usize, bool, f32),
    ) -> El {
        match &t.messages[message] {
            Message::Assistant(a) => match &a.parts[part] {
                Part::Text { text: body } => {
                    let scan = text_scan_prose(a.part_gen(part), t.text_append_proof(message, part), body, live);
                    body.with_str(|b| self.text_row(s, p, t, message, part, b, fade, live, pt, proj, Some(scan)))
                }
                _ => unreachable!(),
            },
            _ => unreachable!(),
        }
    }
}
