//! Memoized and unmemoized row builders for assistant text parts (`RowContent::TurnText`).

use std::borrow::Cow;

use opencode_kit::model::{self, Message, Part, Transcript};
use rune::{El, col, row};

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
        let message = t.messages[mi].id();
        if let Some(edited) = s.message_display_edit(&t.session, message) {
            let show_original = s.message_display_shows_original(&t.session, message);
            let last_text = match &t.messages[mi] {
                Message::Assistant(a) => a.parts.iter().rposition(|p| matches!(p, Part::Text { .. })),
                _ => None,
            };
            let anchor = last_text == Some(part);
            let shown: Cow<'_, str> = if show_original {
                match &t.messages[mi] {
                    Message::Assistant(a) => match &a.parts[part] {
                        Part::Text { text } => text.as_cow(),
                        _ => Cow::Borrowed(body),
                    },
                    _ => Cow::Borrowed(body),
                }
            } else if anchor {
                Cow::Borrowed(edited.as_ref())
            } else {
                Cow::Borrowed("")
            };
            let shown_body = shown.as_ref();
            let body_scan = Some(text_scan(None, None, shown_body, false));
            return self.text_row_shown(
                s,
                p,
                t,
                TextRowShownArgs {
                    mi, part, shown_body, full_len: shown_body.len(), reveal: 1.0, live: false, streaming: false, pt,
                    footer: footer_text(t, mi, part), room: 0.0, body_scan, proof: None, resolved_chips: None,
                    display_toggle: anchor.then_some(show_original),
                },
            );
        }
        let (message, full_len) = (message, body.len());
        let (paced, reveal) = s.line_hold().presentation(&t.session, message, part, fade);
        let shown_body = paced.filter(|&n| body.is_char_boundary(n)).map_or(body, |n| &body[..n]);
        let streaming = live || paced.is_some() || s.working_state().settling_row(&t.session, &self.key, message, part);
        let proof = streaming.then(|| t.text_append_proof(mi, part)).flatten();
        let body_scan = text_scan_prefix(scan, (shown_body.len() < full_len).then_some(proof).flatten(), shown_body, full_len);
        let room = if streaming { self.stream_room(proj) } else { 0.0 };
        self.text_row_shown(s, p, t, TextRowShownArgs {
            mi, part, shown_body, full_len, reveal, live, streaming, pt,
            footer: footer_text(t, mi, part), room, body_scan, proof, resolved_chips: None,
            display_toggle: None,
        })
    }

    #[inline(never)]
    fn text_row_shown(&self, s: &dyn ops::TurnTextOps, p: &Pal, t: &Transcript, a: TextRowShownArgs<'_>) -> El {
        let TextRowShownArgs { mi, part, shown_body, full_len, reveal, live, streaming, pt, footer, room, body_scan, proof, resolved_chips, display_toggle } = a;
        let (message, prompt) = (t.messages[mi].id(), prompt_dir(t, mi));
        let stream_key = s.for_text_part(StreamKeyArgs {
            session: &t.session, message, part, row_key: &self.key,
            displayed_len: shown_body.len(), full_len, streaming, proof,
        });
        let facts = reply_facts(shown_body, stream_key.map(|k| k.epoch));
        let media_skip = if !streaming && s.transcript_media() && ((body_scan.is_none_or(|sc| sc.has(FLAG_TICK)) && opencode_kit::path::mentions_inline_media(shown_body)) || s.reply_index_contains(&t.session, message))
            && crate::media::Config::read(true, s.knobs()).dedupe == crate::media::Dedupe::Tools {
            crate::media::turn::turn_tool_media(&t.messages[crate::media::turn::turn_range(t, mi)], s.timeline_detail())
        } else { Vec::new() };
        let (md_el, max_w, pl) = s.markdown_view_top(p, MarkdownTopArgs {
            session: &t.session, row_key: &self.key, src: shown_body, reveal, streaming,
            part: (message, part), prompt, scan: body_scan, media_skip: &media_skip,
            stream_key, resolved_chips,
        });
        let md_el = opencode_ui::virtual_key::with_prefixed_key(&self.key, "-markdown", |k| md_el.key(k))
            .child_exit(rune::Transition::none());
        let md_el = if facts.trim > 0.0 { md_el.mb(-facts.trim) } else { md_el };
        let landing = s.working_state().settling_owner_for(&t.session, &self.key, message, part)
            .or_else(|| streaming.then(|| s.row_owner(&t.session, &self.key, message, part)).flatten());
        let mut body_el = col().w_full().pt(if shown_body.trim().is_empty() { 0.0 } else { pt }).child(md_el);
        if let Some(showing_original) = display_toggle {
            body_el = body_el.child(
                row()
                    .key("display-toggle-row")
                    .w_full()
                    .justify_end()
                    .mt(4.0)
                    .child(s.message_display_toggle(p, &t.session, message, showing_original)),
            );
        }
        let row = s.wrap_text(self, WrapTextArgs { max_w, pl, streaming, landing, el: body_el });
        let row = if streaming && facts.trim > 0.0 && !facts.release_floor
            && !s.reduced_motion() && !s.software_decorative_reduced()
        {
            row.adaptive_stream(room)
        } else { row };
        let final_target = !live && shown_body.len() == full_len;
        let row = if facts.release_floor || final_target { row.streaming(false) } else { row };
        match reply_hover(t, mi, part, live, footer) {
            Some(group) => row.hover_group_shared(group),
            None => row,
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn memo_turn_text_row<S: TimelineHost>(
        &self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, ctx: &TimelineRowCtx,
        cx: &RowMemoContext<'_>, shell: Option<RowShell<'_>>, cache: Option<CacheWrite>,
        (message, part, live, pt): (usize, usize, bool, f32),
    ) -> Option<El> {
        self.memo_turn_text_row_inner(s, p, t, MemoTextArgs { proj, ctx, cx, shell, cache, message, part, live, pt })
    }

    #[inline(never)]
    fn memo_turn_text_row_inner(&self, s: &dyn ops::TurnTextOps, p: &Pal, t: &Transcript, a: MemoTextArgs<'_>) -> Option<El> {
        let MemoTextArgs { proj, ctx, cx, shell, cache, message, part, live, pt } = a;
        let Message::Assistant(a) = &t.messages[message] else { return None };
        if s.message_display_edit(&t.session, &a.id).is_some() {
            return None;
        }
        let Some(Part::Text { text: body }) = a.parts.get(part) else { return None };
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
        let dw = if ui_on { s.genui_width(&t.session).to_bits() } else if body_scan.has(FLAG_MERMAID) { s.genui_diagram_width(&t.session).to_bits() } else { 0 };
        let line = (ctx.experiments_ver, paced);
        let has_fence = body_scan.has(FLAG_FENCE);
        let copied = has_fence.then(|| s.copied_stamp());
        let wrap = has_fence.then(|| (ctx.wrap_code, s.code_wrap_row_stamp(&self.key)));
        let has_math = body_scan.has(FLAG_MATH);
        s.hold_math_if(has_math);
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
            let (ver, resolved) = body.with_str(|b| s.resolve_chips(paced_slice.map_or(b, |n| &b[..n])));
            (Some(ver), Some(resolved))
        } else {
            (None, None)
        };
        let code = (!streaming && body_scan.has(FLAG_TICK)).then(|| s.code_links_version(&t.session));
        let videos = (!streaming && body_scan.has(FLAG_VIDEO))
            .then(|| (s.media_store().videos.version(), s.session_directory(&t.session)));
        let inline_media = (!streaming && s.transcript_media() && (body.may_have_inline_media() || s.reply_index_contains(&t.session, t.messages[message].id())))
            .then(|| s.text_media_stamp(t, message, ctx.media_cfg, ctx.detail));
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
                (hidden, body_scan.has(FLAG_MERMAID).then(rune_kit::mermaid::web_ready_generation), s.code_blocks_version())
            }),
            line,
            (copied, wrap, math_gen, pictures, chips, own, (code, videos, inline_media)),
        );
        let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_TURN_TEXT, ver);
        if let Some(w) = cache && !streaming && !claiming && !body_scan.has(FLAG_UI) && !body_scan.has(FLAG_MERMAID) && !body_scan.has(FLAG_SES) {
            let turn_end = stamp_cache::turn_dep_end(t, message);
            let dep_end = if turn_end != usize::MAX || inline_media.is_some() { turn_end } else { message + 1 };
            s.store_cache(StoreTextArgs { t, r: self, proj, ctx, write: w, ver_hash, dep_end, has_math });
        }
        Some(self.memo_row_hashed(p, shell, ver_hash, || {
            let full = cached_full.unwrap_or_else(|| body.as_cow());
            let shown_body = paced_slice.map_or(full.as_ref(), |n| &full[..n]);
            let shown_args = TextRowShownArgs {
                mi: message, part, shown_body, full_len: body.len(), reveal, live, streaming, pt,
                footer, room, body_scan: Some(body_scan), proof, resolved_chips, display_toggle: None,
            };
            if has_math {
                rune_kit::math::collect(&self.key, || self.text_row_shown(s, p, t, shown_args))
            } else {
                self.text_row_shown(s, p, t, shown_args)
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

struct TextRowShownArgs<'a> {
    mi: usize, part: usize, shown_body: &'a str, full_len: usize, reveal: f32, live: bool,
    streaming: bool, pt: f32, footer: bool, room: f32, body_scan: Option<TextScan>,
    proof: Option<model::TextAppendProof>, resolved_chips: Option<Vec<crate::session_chips::ResolvedChip>>,
    display_toggle: Option<bool>,
}

struct MemoTextArgs<'a> {
    proj: &'a Projection, ctx: &'a TimelineRowCtx, cx: &'a RowMemoContext<'a>,
    shell: Option<RowShell<'a>>, cache: Option<CacheWrite>,
    message: usize, part: usize, live: bool, pt: f32,
}

struct StreamKeyArgs<'a> {
    session: &'a str, message: &'a str, part: usize, row_key: &'a str,
    displayed_len: usize, full_len: usize, streaming: bool, proof: Option<model::TextAppendProof>,
}

struct MarkdownTopArgs<'a> {
    session: &'a str, row_key: &'a str, src: &'a str, reveal: f32, streaming: bool,
    part: (&'a str, usize), prompt: Option<rune::Direction>, scan: Option<TextScan>,
    media_skip: &'a [String], stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    resolved_chips: Option<Vec<crate::session_chips::ResolvedChip>>,
}

struct WrapTextArgs {
    max_w: f32, pl: f32, streaming: bool, landing: Option<crate::working::LandingOwner>, el: El,
}

struct StoreTextArgs<'a> {
    t: &'a Transcript, r: &'a RowSpec, proj: &'a Projection, ctx: &'a TimelineRowCtx,
    write: CacheWrite, ver_hash: u64, dep_end: usize, has_math: bool,
}

mod ops {
    use opencode_kit::model::Transcript;
    use rune::El;
    use rune_kit::markdown::StreamSourceKey;
    use super::{MarkdownTopArgs, RowSpec, StoreTextArgs, StreamKeyArgs, WrapTextArgs, markdown_view_top};
    use crate::TimelineHost;
    use crate::detail::Detail;
    use crate::diagram::Diagrams;
    use crate::images::MediaStore;
    use crate::line_reveal::Hold;
    use crate::palette::Pal;
    use crate::session_chips::ResolvedChip;
    use crate::working::{LandingOwner, Working};

    pub(super) trait TurnTextOps: 'static {
        fn message_display_edit(&self, session: &str, message: &str) -> Option<std::sync::Arc<str>>;
        fn message_display_toggle(&self, p: &Pal, session: &str, message: &str, showing_original: bool) -> El;
        fn for_text_part(&self, a: StreamKeyArgs<'_>) -> Option<StreamSourceKey>;
        fn transcript_media(&self) -> bool;
        fn reply_index_contains(&self, session: &str, msg: &str) -> bool;
        fn knobs(&self) -> &rune_knobs::Knobs;
        fn timeline_detail(&self) -> Detail;
        fn markdown_view_top(&self, p: &Pal, a: MarkdownTopArgs<'_>) -> (El, f32, f32);
        fn working_state(&self) -> &Working;
        fn row_owner(&self, session: &str, row_key: &str, message: &str, part: usize) -> Option<LandingOwner>;
        fn wrap_text(&self, spec: &RowSpec, a: WrapTextArgs) -> El;
        fn reduced_motion(&self) -> bool;
        fn software_decorative_reduced(&self) -> bool;
        fn line_hold(&self) -> &Hold;
        fn code_block_lang(&self, lang: &str) -> bool;
        fn code_blocks_version(&self) -> u64;
        fn genui_width(&self, session: &str) -> f32;
        fn genui_diagram_width(&self, session: &str) -> f32;
        fn copied_stamp(&self) -> u64;
        fn code_wrap_row_stamp(&self, row_key: &str) -> u64;
        fn hold_math_if(&self, has_math: bool);
        fn media_store(&self) -> &MediaStore;
        fn session_directory(&self, session: &str) -> Option<&str>;
        fn resolve_chips(&self, src: &str) -> (u64, Vec<ResolvedChip>);
        fn code_links_version(&self, session: &str) -> u64;
        fn text_media_stamp(&self, t: &Transcript, message: usize, media_cfg: u64, detail: Detail) -> u64;
        fn diagrams(&self) -> &Diagrams;
        fn store_cache(&self, a: StoreTextArgs<'_>);
    }

    const _: Option<&dyn TurnTextOps> = None;

    impl<S: TimelineHost> TurnTextOps for S {
        fn message_display_edit(&self, session: &str, message: &str) -> Option<std::sync::Arc<str>> {
            <S as TimelineHost>::message_display_edit(self, session, message)
        }
        fn message_display_toggle(&self, p: &Pal, session: &str, message: &str, showing_original: bool) -> El {
            crate::message_display::toggle_button(self, p, session, message, showing_original)
        }
        fn for_text_part(&self, a: StreamKeyArgs<'_>) -> Option<StreamSourceKey> {
            super::super::stream_key::for_text_part(self, a.session, a.message, a.part, a.row_key, a.displayed_len, a.full_len, a.streaming, a.proof)
        }
        fn transcript_media(&self) -> bool { <S as TimelineHost>::transcript_media(self) }
        fn reply_index_contains(&self, session: &str, msg: &str) -> bool {
            <S as TimelineHost>::reply_index(self, session).is_some_and(|i| i.contains(msg))
        }
        fn knobs(&self) -> &rune_knobs::Knobs { <S as TimelineHost>::knobs(self) }
        fn timeline_detail(&self) -> Detail { <S as TimelineHost>::timeline_detail(self) }
        fn markdown_view_top(&self, p: &Pal, a: MarkdownTopArgs<'_>) -> (El, f32, f32) {
            markdown_view_top(self, p, a.session, a.row_key, a.src, a.reveal, a.streaming, a.part, a.prompt, a.scan, a.media_skip, a.stream_key, a.resolved_chips)
        }
        fn working_state(&self) -> &Working { <S as TimelineHost>::working_state(self) }
        fn row_owner(&self, session: &str, row_key: &str, message: &str, part: usize) -> Option<LandingOwner> {
            crate::working::row_owner(self, session, row_key, message, part)
        }
        fn wrap_text(&self, spec: &RowSpec, a: WrapTextArgs) -> El { spec.wrap_text(self, a.max_w, a.pl, a.streaming, a.landing, a.el) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn software_decorative_reduced(&self) -> bool { <S as TimelineHost>::software_decorative_reduced(self) }
        fn line_hold(&self) -> &Hold { <S as TimelineHost>::line_hold(self) }
        fn code_block_lang(&self, lang: &str) -> bool { <S as TimelineHost>::code_block_lang(self, lang) }
        fn code_blocks_version(&self) -> u64 { <S as TimelineHost>::code_blocks_version(self) }
        fn genui_width(&self, session: &str) -> f32 { crate::genui::width_for(self, Some(session)) }
        fn genui_diagram_width(&self, session: &str) -> f32 { crate::genui::diagram_width_for(self, Some(session)) }
        fn copied_stamp(&self) -> u64 { crate::copied::stamp(self) }
        fn code_wrap_row_stamp(&self, row_key: &str) -> u64 { <S as TimelineHost>::code_wrap_row_info(self, row_key).0 }
        fn hold_math_if(&self, has_math: bool) { super::super::hold_math_if(self, has_math); }
        fn media_store(&self) -> &MediaStore { <S as TimelineHost>::media_store(self) }
        fn session_directory(&self, session: &str) -> Option<&str> { <S as TimelineHost>::session_directory(self, session) }
        fn resolve_chips(&self, src: &str) -> (u64, Vec<ResolvedChip>) { crate::session_chips::resolve_with_version(self, src) }
        fn code_links_version(&self, session: &str) -> u64 { <S as TimelineHost>::code_links_version(self, session) }
        fn text_media_stamp(&self, t: &Transcript, message: usize, media_cfg: u64, detail: Detail) -> u64 {
            crate::media::turn::text_media_stamp(self, t, message, media_cfg, detail)
        }
        fn diagrams(&self) -> &Diagrams { <S as TimelineHost>::diagrams(self) }
        fn store_cache(&self, a: StoreTextArgs<'_>) {
            super::super::super::stamp_cache::store(self, a.t, a.r, a.proj, a.ctx, a.write, a.ver_hash, a.dep_end, a.has_math, a.has_math, None, Box::new([]));
        }
    }
}
