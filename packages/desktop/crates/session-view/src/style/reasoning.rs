//! Reasoning disclosure rows and expanded thought Markdown views ([`super`]).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune::{El, TextStyle, col, row, text};

use super::{
    CodeWrap, MarkdownHints, NESTED_GAP, SplitMarkdownOpts, UI, allow_windowed_markdown, content_w,
    hover_none, markdown_styled_wrap_split, nested_collapsible, outline, reply_heading_offset,
    reply_heading_offset_split, sticky_top, streaming_motion,
};
use crate::TimelineHost;
use crate::palette::Pal;

/// A thought's Markdown: 13/20 at the body weight (`message-part.css:677-682`), stepping up to
/// 13.5/21.5 in High-readability mode.
pub(crate) const THOUGHT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);

pub(crate) fn thought_font() -> TextStyle {
    if opencode_ui::readability::active() {
        TextStyle::new(13.5, 430.0)
            .lh(21.5)
            .tracking(0.05)
            .features("'cv05' 1")
    } else {
        THOUGHT
    }
}

/// Between the thoughts of one row (`timeline-next.css:40-45`: `gap: 12px`).
const THOUGHT_RUN_GAP: f32 = 12.0;
/// Empty vertical overhang on each side of a 16 pt line inside a 28 pt disclosure trigger.
pub(crate) const TRIGGER_INSET: f32 = 6.0;

/// One thought of a row of thoughts ([`reasoning`]): its words, and whether the model is still
/// writing it.
pub struct ThoughtPart<'a> {
    pub body: &'a opencode_kit::model::ReasoningText,
    pub streaming: bool,
}

/// Per-part incremental Markdown streaming metadata for `reasoning_body_inner` (`StreamSourceKey`
/// from `Transcript::reasoning_append_proof` and `MarkdownHints` from `text_scan`).
#[derive(Clone, Copy, Default)]
pub(crate) struct ThoughtStreamMeta {
    pub(crate) stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    pub(crate) hints: Option<MarkdownHints>,
    pub(crate) paced: Option<usize>,
    pub(crate) reveal: f32,
    pub(crate) release_floor: bool,
    pub(crate) trim: Option<f32>,
}

/// A thought in a tool group, as Desktop's `AssistantReasoningContent` (`message-content.tsx`)
/// draws it in a compact `BasicTool`: a 28 pt trigger reading "Thought" (plus how long it took
/// once >= 1 s), or "Thinking" shimmering with its latest heading while it streams shut, the
/// disclosure triangle 6 after them, shown under the pointer and while open
/// (`collapsible.css:27-45`); open, the thought in 13/20 muted Markdown 4 below, 12 in
/// (`basic-tool.css:350-354`, `message-part.css:672-709`). `secs` is `None` until it finishes;
/// `live`, the turn still runs.
///
/// The New timeline's `ThoughtRow` (`timeline-next/tools/thought.tsx`) reads like a row of
/// activity: while shut, settled thoughts keep their summary heading in `p.muted` beside
/// "Thought" and omit sub-10 s durations inline (appending a faint `· 14s` once `>= 10 s` and
/// keeping exact seconds on the hover tooltip; intentional difference from official's plain
/// `Thought 4s`), while opening hides the duplicate heading and shows `Thought` plus exact
/// duration above the thought hung from the nested rail ([`nested`]).
///
/// Thoughts one after another are one such row (anomalyco/opencode#66349): `parts` in order,
/// `secs` what they took together, and opening shows each in turn, a paragraph (12) apart
/// (`timeline-next.css:40-45`, `reasoning-part-run`). `thinking`: the row reads Thinking.
#[allow(clippy::too_many_arguments)]
pub fn reasoning<S: TimelineHost>(
    s: &S,
    p: &Pal,
    key: &str,
    parts: &[ThoughtPart],
    secs: Option<i64>,
    thinking: bool,
    open: bool,
    fade: f32,
) -> El {
    reasoning_at(s, p, key, parts, secs, thinking, open, fade, sticky_top())
}

/// Fallback expanded body height estimate (points) for a run of thoughts when the open row has
/// not yet been measured, used by the pinned-end collapse sweep cap (`disclosure::FOLD_TRAVEL_CAP`).
///
/// Streams at most 4 KiB per settled part (plus O(1) tail-byte accounting) because
/// `FOLD_TRAVEL_CAP` maxes out at 2000 pt (default 1000 pt), avoiding a full redundant `ColdStr`
/// decompression ahead of `reasoning_body_inner`.
pub(crate) fn thought_height_hint(parts: &[ThoughtPart]) -> f32 {
    const LINE_H: f32 = 20.0;
    const PARA_GAP: f32 = 12.0;
    // Rough average characters per line at the thought font size inside the timeline column.
    const CHARS_PER_LINE: f32 = 68.0;
    const MAX_PREFIX_BYTES: usize = 4096;
    const MAX_SWEEP_CAP: f32 = 2000.0;
    let (mut total, mut non_empty) = (NESTED_GAP, 0usize);
    for part in parts {
        if part.body.is_blank() {
            continue;
        }
        let cow = part.body.prefix(MAX_PREFIX_BYTES);
        let tail_bytes = part.body.len().saturating_sub(cow.len());
        let trimmed = cow.trim();
        if trimmed.is_empty() && tail_bytes == 0 {
            continue;
        }
        if non_empty > 0 {
            total += THOUGHT_RUN_GAP;
        }
        non_empty += 1;
        for (pi, para) in trimmed
            .split("\n\n")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .enumerate()
        {
            if pi > 0 {
                total += PARA_GAP;
            }
            for line in para.lines() {
                total +=
                    (line.trim().chars().count().max(1) as f32 / CHARS_PER_LINE).ceil() * LINE_H;
            }
        }
        if tail_bytes > 0 {
            let prefix_chars = cow.chars().count().max(1);
            let est_tail_chars = ((tail_bytes as u64).saturating_mul(prefix_chars as u64)
                / (cow.len().max(1) as u64))
                .max(1);
            total += (est_tail_chars as f32 / CHARS_PER_LINE).ceil() * LINE_H;
        }
        if total > MAX_SWEEP_CAP {
            return total;
        }
    }
    if non_empty == 0 { 0.0 } else { total }
}

/// O(1) byte-length fallback height estimate for live streaming thoughts so open streaming
/// disclosures skip O(N) UTF-8 paragraph/char scans on every 60 Hz token delta.
pub(super) fn thought_height_hint_streaming(parts: &[ThoughtPart]) -> f32 {
    const LINE_H: f32 = 20.0;
    // Slightly denser than `CHARS_PER_LINE` (68) to account for paragraph breaks and short lines
    // without walking the accumulated thought buffer while streaming.
    const BYTES_PER_LINE: f32 = 56.0;
    let (mut total, mut non_empty) = (NESTED_GAP, 0usize);
    for part in parts {
        let bytes = part.body.len();
        if bytes == 0 {
            continue;
        }
        if non_empty > 0 {
            total += THOUGHT_RUN_GAP;
        }
        non_empty += 1;
        total += (bytes as f32 / BYTES_PER_LINE).ceil().max(1.0) * LINE_H;
    }
    if non_empty == 0 { 0.0 } else { total }
}

/// Like [`reasoning`], pinning an open header `sticky` points below the scroll viewport's top
/// (`opencode#65246`, matching open tool groups in `turns::group` and `compaction::quiet_view`).
#[allow(clippy::too_many_arguments)]
pub fn reasoning_at<S: TimelineHost>(
    s: &S,
    p: &Pal,
    key: &str,
    parts: &[ThoughtPart],
    secs: Option<i64>,
    thinking: bool,
    open: bool,
    fade: f32,
    sticky: f32,
) -> El {
    reasoning_in_row(
        s,
        p,
        key,
        None,
        parts,
        &[],
        secs,
        thinking,
        open,
        fade,
        sticky,
    )
}

struct ReasoningHeadArgs<'a> {
    key: &'a str,
    row_key: Option<&'a str>,
    parts: &'a [ThoughtPart<'a>],
    stream_meta: &'a [ThoughtStreamMeta],
    secs: Option<i64>,
    thinking: bool,
    open: bool,
    fade: f32,
    sticky: f32,
}

#[inline(never)]
fn reasoning_in_row_inner(s: &dyn ops::ReasoningOps, p: &Pal, a: ReasoningHeadArgs<'_>) -> El {
    let ReasoningHeadArgs { key, row_key, parts, stream_meta, secs, thinking, open, fade, sticky } = a;
    let streaming = thinking;
    let default_open = s.thinking_default_open();
    let closing = s.is_shutting(key);
    let meta = outline::reasoning_header_meta(parts, secs, streaming, open || closing);
    let open = open && meta.has_details;
    let closing = closing && meta.has_details;
    let quiet = s.quiet();
    // Roll only the status word. The neighboring heading retains its face and baseline.
    let title = opencode_ui::drum::Drum::new(format!("thought/{key}"), meta.word, UI, p.muted)
        .pad_y(TRIGGER_INSET)
        .edge_x(6.0)
        .reduced(quiet)
        .face(&|words, active| {
            if streaming && active {
                s.shimmer(p, words, UI)
            } else {
                row().child(text(words).key("label").font(UI).color(p.muted))
            }
        })
        .build();
    let heading_el = meta.heading_drum.map(|(secondary, sec_label)| {
        outline::reasoning_heading_drum(p, key, secondary, sec_label, meta.has_details, quiet)
    });
    let trigger = outline::reasoning_trigger_base(
        meta.label,
        streaming,
        quiet,
        title,
        heading_el,
        meta.tooltip,
    );
    // `open` and `closing` are already gated on `meta.has_details` above, and
    // `wrap_reasoning_head` reads `hold` only when `expanded` is true.
    let expanded = open || closing;
    let (trigger, body, hold) = if meta.has_details {
        let hold = format!("{key}/head");
        let fold_row = row_key
            .map(str::to_owned)
            .or_else(|| crate::disclosure::row_key(key))
            .unwrap_or_else(|| hold.clone());
        let (trigger_fold, trigger_hold, body_keys) = if expanded {
            (fold_row.clone(), hold.clone(), Some((fold_row, hold)))
        } else {
            (fold_row, hold, None)
        };
        let trigger = s.wire_trigger_press(
            outline::reasoning_trigger_details_chrome(p, trigger, open),
            CollapseArgs {
                key: key.to_owned(),
                default_open,
                fold_row: trigger_fold,
                hold: trigger_hold,
                hint: meta.hint,
            },
        );
        let (body, hold) = if let Some((fold_row, hold)) = body_keys {
            let body = reasoning_body_inner(
                s,
                p,
                ReasoningBodyArgs {
                    key,
                    default_open,
                    fold_row,
                    hold: hold.clone(),
                    hint: meta.hint,
                    parts,
                    stream_meta,
                    closing,
                    fade,
                    top_offset: 0.0,
                },
            );
            (Some(body), Some(hold))
        } else {
            (None, None)
        };
        (trigger, body, hold)
    } else {
        (trigger.role("group"), None, None)
    };
    outline::wrap_reasoning_head(
        p,
        trigger,
        meta.has_details,
        expanded,
        sticky,
        hold.as_deref().unwrap_or(""),
        body,
    )
}

/// Like [`reasoning_at`], naming the owning timeline row (`row_key`) when it is not the default
/// standalone `th-{msg}-{index}` (for example a thought-only `c-*` group or a nested `r-*` step).
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn reasoning_in_row<S: TimelineHost>(
    s: &S,
    p: &Pal,
    key: &str,
    row_key: Option<&str>,
    parts: &[ThoughtPart],
    stream_meta: &[ThoughtStreamMeta],
    secs: Option<i64>,
    thinking: bool,
    open: bool,
    fade: f32,
    sticky: f32,
) -> El {
    reasoning_in_row_inner(
        s,
        p,
        ReasoningHeadArgs { key, row_key, parts, stream_meta, secs, thinking, open, fade, sticky },
    )
}

/// Expanded reasoning Markdown hung from the interactive nested rail (`ThoughtRow`,
/// `timeline-next/tools/thought.tsx:73-83`), shared by standalone/grouped `reasoning_at` and the
/// unified live `Thinking` status lane in `timeline::tail`.
///
/// `top_offset` pulls the section up inside `body_slot` (for example `-3.0` under `TurnTail`'s
/// 36 pt lane) so a closing `body_slot` (`h(0.0)`) contributes exact `0.0` layout height and
/// never shortens the row while shutting.
struct ReasoningBodyArgs<'a> {
    key: &'a str,
    default_open: bool,
    fold_row: String,
    hold: String,
    hint: f32,
    parts: &'a [ThoughtPart<'a>],
    stream_meta: &'a [ThoughtStreamMeta],
    closing: bool,
    fade: f32,
    top_offset: f32,
}

struct ReasoningSplitArgs<'a> {
    part_scope: &'a str,
    src: &'a str,
    reveal: f32,
    animate: bool,
    windowed: bool,
    stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    style: &'a rune_kit::MarkdownStyle,
}

struct ThoughtMdArgs<'a> {
    src: &'a str,
    reveal: f32,
    streaming: bool,
    animate: bool,
    style: rune_kit::MarkdownStyle,
    part_scope: &'a str,
    hints: Option<MarkdownHints>,
    stream_key: Option<rune_kit::markdown::StreamSourceKey>,
}

struct CollapseArgs {
    key: String,
    default_open: bool,
    fold_row: String,
    hold: String,
    hint: f32,
}

mod ops {
    use rune::{Direction, El, TextStyle};

    use super::{
        CodeWrap, CollapseArgs, NESTED_GAP, SplitMarkdownOpts, ThoughtMdArgs,
        markdown_styled_wrap_split, nested_collapsible, streaming_motion,
    };
    use crate::TimelineHost;
    use crate::diagram::Diagrams;
    use crate::images::MediaStore;
    use crate::palette::Pal;

    pub(super) trait ReasoningOps: 'static {
        fn thinking_default_open(&self) -> bool;
        fn is_shutting(&self, key: &str) -> bool;
        fn quiet(&self) -> bool;
        fn shimmer(&self, p: &Pal, words: &str, font: TextStyle) -> El;
        fn wire_trigger_press(&self, trigger: El, target: CollapseArgs) -> El;
        fn streaming_motion(&self) -> bool;
        fn screen_reader(&self) -> bool;
        fn has_matching_code_block(&self, src: &str) -> bool;
        fn code_blocks_version(&self) -> u64;
        fn reply_link_help_version(&self) -> Option<u64>;
        fn has_rewrite_markdown(&self, src: &str) -> bool;
        fn has_code_block_actions(&self, p: &Pal, lang: Option<&str>) -> bool;
        fn media_store(&self) -> &MediaStore;
        fn diagrams(&self) -> &Diagrams;
        fn genui_width(&self) -> f32;
        fn genui_diagram_width(&self) -> f32;
        fn render_scanned_md(&self, p: &Pal, args: ThoughtMdArgs<'_>, heading_offset: u8, windowed: bool) -> El;
        fn render_split_md(&self, p: &Pal, args: ThoughtMdArgs<'_>, dir: Option<Direction>, opts: SplitMarkdownOpts) -> El;
        fn collapse_section(&self, p: &Pal, body: El, target: CollapseArgs) -> El;
    }

    const _: Option<&dyn ReasoningOps> = None;

    impl<S: TimelineHost> ReasoningOps for S {
        fn thinking_default_open(&self) -> bool {
            <S as TimelineHost>::timeline_detail(self).expanded(crate::detail::Category::Thinking)
        }
        fn is_shutting(&self, key: &str) -> bool { crate::disclosure::is_shutting(self, key) }
        fn quiet(&self) -> bool {
            <S as TimelineHost>::reduced_motion(self) || <S as TimelineHost>::software_decorative_reduced(self)
        }
        fn shimmer(&self, p: &Pal, words: &str, font: TextStyle) -> El {
            crate::working::shimmer(self, p, words, font)
        }
        fn wire_trigger_press(&self, trigger: El, target: CollapseArgs) -> El {
            trigger.on_press(crate::disclosure::set_in_row::<S>(
                target.key, target.default_open, target.fold_row, target.hold, target.hint,
            ))
        }
        fn streaming_motion(&self) -> bool { streaming_motion(self) }
        fn screen_reader(&self) -> bool { <S as TimelineHost>::screen_reader(self) }
        fn has_matching_code_block(&self, src: &str) -> bool { S::has_markdown_code_blocks() && crate::style::diff::may_have_matching_code_block::<S>(src) }
        fn code_blocks_version(&self) -> u64 { <S as TimelineHost>::code_blocks_version(self) }
        fn reply_link_help_version(&self) -> Option<u64> { S::reply_link_help_version() }
        fn has_rewrite_markdown(&self, src: &str) -> bool { S::rewrite_markdown(src).is_some() }
        fn has_code_block_actions(&self, p: &Pal, lang: Option<&str>) -> bool { !S::code_block_actions(p, lang, "").is_empty() }
        fn media_store(&self) -> &MediaStore { <S as TimelineHost>::media_store(self) }
        fn diagrams(&self) -> &Diagrams { <S as TimelineHost>::diagrams(self) }
        fn genui_width(&self) -> f32 { crate::genui::width(self) }
        fn genui_diagram_width(&self) -> f32 { crate::genui::diagram_width(self) }
        fn render_scanned_md(&self, p: &Pal, args: ThoughtMdArgs<'_>, heading_offset: u8, windowed: bool) -> El {
            let table_key = args.stream_key.map(|k| {
                crate::table_fmt::TableCacheKey::new(k.source_id, crate::table_fmt::StreamRole::Full)
            });
            markdown_styled_wrap_split::<S>(
                p, args.src, args.reveal, args.streaming, args.animate, args.style,
                &[], crate::copied::empty(), || None, || None, &[], None, None,
                CodeWrap::scoped(args.part_scope), args.hints, args.stream_key,
                SplitMarkdownOpts {
                    table_key,
                    code_index_offset: 0, diff_index_offset: 0,
                    heading_level_offset: heading_offset,
                    windowed, reply_streaming: args.streaming,
                },
            )
        }
        fn render_split_md(&self, p: &Pal, args: ThoughtMdArgs<'_>, dir: Option<Direction>, opts: SplitMarkdownOpts) -> El {
            markdown_styled_wrap_split::<S>(
                p, args.src, args.reveal, args.streaming, args.animate, args.style,
                &[], crate::copied::empty(), || None, || None, &[], dir, None,
                CodeWrap::scoped(args.part_scope), args.hints, args.stream_key, opts,
            )
        }
        fn collapse_section(&self, p: &Pal, body: El, target: CollapseArgs) -> El {
            nested_collapsible(
                p,
                NESTED_GAP,
                body,
                crate::disclosure::collapse_in_row::<S>(target.key, target.default_open, target.fold_row, target.hold, target.hint),
            )
        }
    }
}

#[inline(never)]
fn reasoning_body_inner(s: &dyn ops::ReasoningOps, p: &Pal, a: ReasoningBodyArgs<'_>) -> El {
    let ReasoningBodyArgs { key, default_open, fold_row, hold, hint, parts, stream_meta, closing, fade, top_offset } = a;
    let animate = s.streaming_motion();
    let base_windowed = allow_windowed_markdown(s.screen_reader());
    let last_idx = match parts {
        [_] => Some(0),
        _ => parts
            .iter()
            .enumerate()
            .rev()
            .find(|(_, part)| part.streaming || !part.body.is_blank())
            .map(|(i, _)| i),
    };
    let last_trim = std::cell::Cell::new(0.0_f32);
    let md = |i: usize, part: &ThoughtPart| {
        let style = outline::thought_markdown_style(p);
        // Finished thoughts skip per-paragraph word reveal; only a live streaming part fades
        // in newly arriving tokens, while the whole expanded section fades in at once below.
        let meta = stream_meta.get(i).copied().unwrap_or_default();
        let reveal = if animate && part.streaming && !closing {
            if meta.paced.is_some() { meta.reveal } else { fade }
        } else {
            0.0
        };
        let body_cow = part.body.as_cow();
        let body_str = if part.streaming {
            meta.paced
                .filter(|&n| body_cow.is_char_boundary(n))
                .map_or(body_cow.as_ref(), |n| &body_cow[..n])
        } else {
            body_cow.as_ref()
        };
        if last_idx == Some(i) {
            let trim = meta
                .trim
                .unwrap_or_else(|| crate::timeline::rhythm::thought_bottom_trim_body(body_str));
            last_trim.set(trim);
        }
        let has_fence = meta.hints.map_or_else(|| part.body.may_have_fence(), |h| h.has_fence);
        let windowed = base_windowed && !(has_fence && s.has_matching_code_block(body_str));
        let part_scope = format!("{fold_row}-{key}-{i}");
        if part.streaming
            && let Some(split_el) = try_render_reasoning_split(
                s,
                p,
                ReasoningSplitArgs {
                    part_scope: &part_scope,
                    src: body_str,
                    reveal,
                    animate,
                    windowed,
                    stream_key: meta.stream_key,
                    style: &style,
                },
            )
        {
            return split_el;
        }
        s.render_scanned_md(
            p,
            ThoughtMdArgs {
                src: body_str,
                reveal,
                streaming: part.streaming,
                animate,
                style,
                part_scope: &part_scope,
                hints: meta.hints,
                stream_key: meta.stream_key,
            },
            reply_heading_offset(body_str, part.streaming),
            windowed,
        )
    };
    // One thought is its words; several stand a paragraph apart, an empty one left out unless
    // the model is writing it (`thought.tsx:73-83`).
    let body = match parts {
        [one] => col().key("thought").w_full().child(md(0, one)),
        _ => col().key("thought").w_full().gap(THOUGHT_RUN_GAP).children(
            parts
                .iter()
                .enumerate()
                .filter(|(_, part)| part.streaming || !part.body.is_blank())
                .map(|(i, part)| {
                    let mut key_buf = [0u8; 32];
                    let part_key =
                        opencode_ui::virtual_key::format_index_key(b"part-", i, &mut key_buf);
                    col().key(part_key).w_full().child(md(i, part))
                }),
        ),
    };
    let trim = last_trim.get();
    let body = if trim > 0.0 { body.mb(-trim) } else { body };
    let section = s.collapse_section(
        p,
        body,
        CollapseArgs { key: key.to_owned(), default_open, fold_row, hold, hint },
    );
    outline::finish_reasoning_body(section, top_offset, closing)
}

/// Attempts to render a live streaming reasoning part as a memoized settled prefix plus an active
/// trailing block, mirroring `TurnText`'s `stream_prefix::try_render_split` so streaming deltas
/// only rebuild the active trailing block instead of re-parsing the full thought buffer.
#[inline(never)]
fn try_render_reasoning_split(
    s: &dyn ops::ReasoningOps,
    p: &Pal,
    a: ReasoningSplitArgs<'_>,
) -> Option<El> {
    let ReasoningSplitArgs { part_scope, src, reveal, animate, windowed, stream_key, style } = a;
    let link_help_ver = s.reply_link_help_version()?;
    if s.has_rewrite_markdown(src) {
        return None;
    }
    let info = crate::timeline::stream_prefix::find_split(src, stream_key)?;
    if info.settled_hints.has_img || info.tail_hints.has_img {
        return None;
    }
    if info.settled_fences > 0
        && (s.has_code_block_actions(p, None)
            || info.settled_langs().any(|lang| s.has_code_block_actions(p, lang)))
    {
        return None;
    }

    let settled = &src[..info.split];
    let tail = &src[info.split..];
    let heading_offset = reply_heading_offset_split(settled, tail);
    let table_doc_key = stream_key.map_or_else(
        || {
            let mut h = DefaultHasher::new();
            (Rc::as_ptr(&s.media_store().markdown).addr(), part_scope).hash(&mut h);
            h.finish()
        },
        |k| k.source_id,
    );
    let prefix_ver = {
        let mut h = DefaultHasher::new();
        (
            (
                p.theme,
                p.generation,
                p.dark,
                p.forced,
                p.readable,
                opencode_ui::readability::stamp(),
            ),
            opencode_i18n::locale().id(),
            crate::scroller::device_scale().to_bits(),
            rune::text::font_epoch(),
            (hover_none(), animate, windowed),
            content_w().to_bits(),
            style,
            (part_scope, link_help_ver, heading_offset),
        )
            .hash(&mut h);
        match stream_key {
            Some(k) if k.len == src.len() => (1u8, k.source_id, k.epoch, info.split).hash(&mut h),
            _ => (0u8, settled).hash(&mut h),
        }
        if info.settled_fences > 0 {
            (
                s.genui_width().to_bits(),
                s.genui_diagram_width().to_bits(),
                crate::diagram::shown_id(),
                s.diagrams().hidden_in(settled),
                (
                    rune_kit::syntax::web_ready_generation(),
                    rune_kit::mermaid::web_ready_generation(),
                    s.code_blocks_version(),
                ),
            )
                .hash(&mut h);
        }
        h.finish()
    };

    let prefix_sk =
        crate::timeline::stream_prefix::prefix_stream_key(stream_key, src.len(), settled.len());
    let prefix_el = opencode_ui::virtual_key::with_prefixed_key(part_scope, "-md-prefix", |prefix_key| {
        rune::memo(prefix_key, prefix_ver, || {
            s.render_split_md(
                p,
                ThoughtMdArgs {
                    src: settled,
                    reveal: 0.0,
                    streaming: false,
                    animate,
                    style: style.clone(),
                    part_scope,
                    hints: Some(info.settled_hints),
                    stream_key: prefix_sk,
                },
                None,
                SplitMarkdownOpts {
                    table_key: Some(crate::table_fmt::TableCacheKey::new(
                        table_doc_key,
                        crate::table_fmt::StreamRole::Prefix,
                    )),
                    code_index_offset: 0, diff_index_offset: 0,
                    heading_level_offset: heading_offset,
                    windowed, reply_streaming: true,
                },
            )
            .key(prefix_key.to_owned())
        })
    });

    // Derive a tail-scoped verified `StreamSourceKey` sharing `source_id` so `VerifiedCache`
    // reuses a single slot per streaming thought part and resets cleanly when `split` advances.
    let tail_stream_key = stream_key.filter(|k| k.len == src.len()).map(|k| {
        let mixed_epoch = k.epoch.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (info.split as u64);
        rune_kit::markdown::StreamSourceKey::new(k.source_id, mixed_epoch, tail.len())
    });
    let tail_el = s
        .render_split_md(
            p,
            ThoughtMdArgs {
                src: tail,
                reveal,
                streaming: true,
                animate,
                style: style.clone(),
                part_scope,
                hints: Some(info.tail_hints),
                stream_key: tail_stream_key,
            },
            info.tail_dir,
            SplitMarkdownOpts {
                table_key: Some(crate::table_fmt::TableCacheKey::new(
                    table_doc_key,
                    crate::table_fmt::StreamRole::Tail,
                )),
                code_index_offset: info.settled_source_fences,
                diff_index_offset: info.settled_fences.saturating_sub(info.settled_source_fences),
                heading_level_offset: heading_offset,
                windowed, reply_streaming: true,
            },
        )
        .key("md-tail");
    let tail_el = if info.seam_mt > 0.0 {
        tail_el.mt(info.seam_mt)
    } else {
        tail_el
    };
    Some(col().w_full().child(prefix_el).child(tail_el))
}
