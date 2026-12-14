//! Reasoning disclosure rows and expanded thought Markdown views ([`super`]).

use std::ops::Range;

use rune::{El, TextStyle, col, row, text};

use super::{
    CodeWrap, MarkdownHints, NESTED_GAP, UI, markdown_styled_wrap_scanned, nested_collapsible,
    outline, sticky_top, streaming_motion,
};
use crate::TimelineHost;
use crate::palette::Pal;

/// A thought's Markdown: 13/20 at the body weight (`message-part.css:677-682`), stepping up to
/// 13.5/21.5 in High-readability mode.
pub(super) const THOUGHT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);

pub(super) fn thought_font() -> TextStyle {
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

/// Per-part incremental Markdown streaming metadata for [`reasoning_body`] (`StreamSourceKey`
/// from `Transcript::reasoning_append_proof` and `MarkdownHints` from `text_scan`).
#[derive(Clone, Copy, Default)]
pub(crate) struct ThoughtStreamMeta {
    pub(crate) stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    pub(crate) hints: Option<MarkdownHints>,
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
pub(crate) fn thought_height_hint(parts: &[ThoughtPart]) -> f32 {
    const LINE_H: f32 = 20.0;
    const PARA_GAP: f32 = 12.0;
    // Rough average characters per line at the thought font size inside the timeline column.
    const CHARS_PER_LINE: f32 = 68.0;
    let (mut total, mut non_empty) = (NESTED_GAP, 0usize);
    for part in parts {
        if part.body.is_blank() {
            continue;
        }
        let cow = part.body.as_cow();
        let trimmed = cow.trim();
        if trimmed.is_empty() {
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

/// Like [`reasoning_at`], naming the owning timeline row (`row_key`) when it is not the default
/// standalone `th-{msg}-{index}` (for example a thought-only `c-*` group or a nested `r-*` step).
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
    let streaming = thinking;
    let default_open = s
        .timeline_detail()
        .expanded(crate::detail::Category::Thinking);
    let closing = crate::disclosure::is_shutting(s, key);
    let meta = outline::reasoning_header_meta(parts, secs, streaming, open);
    let open = open && meta.has_details;
    let closing = closing && meta.has_details;
    let quiet = s.reduced_motion() || s.software_decorative_reduced();
    // Roll only the status word. The neighboring heading retains its face and baseline.
    let title = opencode_ui::drum::Drum::new(format!("thought/{key}"), meta.word, UI, p.muted)
        .pad_y(TRIGGER_INSET)
        .edge_x(6.0)
        .reduced(quiet)
        .face(&|words, active| {
            if streaming && active {
                crate::working::shimmer(s, p, words, UI)
            } else {
                row().child(text(words.to_owned()).key("label").font(UI).color(p.muted))
            }
        })
        .build();
    let heading_el = meta.heading_drum.map(|(secondary, sec_label)| {
        outline::reasoning_heading_drum(p, key, secondary, sec_label, meta.has_details, quiet)
    });
    let trigger = outline::reasoning_trigger_base(
        p,
        meta.label,
        streaming,
        quiet,
        title,
        heading_el,
        meta.tooltip,
    );
    let hold = format!("{key}/head");
    let fold_row = row_key
        .map(str::to_owned)
        .or_else(|| crate::disclosure::row_key(key))
        .unwrap_or_else(|| hold.clone());
    let trigger = if meta.has_details {
        outline::reasoning_trigger_details_chrome(p, trigger, open).on_press(
            crate::disclosure::set_in_row::<S>(
                key.to_owned(),
                default_open,
                fold_row.clone(),
                hold.clone(),
                meta.hint,
            ),
        )
    } else {
        trigger.role("group")
    };
    let body = (open || closing).then(|| {
        reasoning_body(
            s,
            p,
            key,
            default_open,
            fold_row,
            hold.clone(),
            meta.hint,
            parts,
            stream_meta,
            closing,
            fade,
            0.0,
        )
    });
    outline::wrap_reasoning_head(
        p,
        trigger,
        meta.has_details,
        open || closing,
        sticky,
        &hold,
        body,
    )
}

/// Expanded reasoning Markdown hung from the interactive nested rail (`ThoughtRow`,
/// `timeline-next/tools/thought.tsx:73-83`), shared by standalone/grouped `reasoning_at` and the
/// unified live `Thinking` status lane in `timeline::tail`.
///
/// `top_offset` pulls the section up inside `body_slot` (for example `-3.0` under `TurnTail`'s
/// 36 pt lane) so a closing `body_slot` (`h(0.0)`) contributes exact `0.0` layout height and
/// never shortens the row while shutting.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reasoning_body<S: TimelineHost>(
    s: &S,
    p: &Pal,
    key: &str,
    default_open: bool,
    fold_row: String,
    hold: String,
    hint: f32,
    parts: &[ThoughtPart],
    stream_meta: &[ThoughtStreamMeta],
    closing: bool,
    fade: f32,
    top_offset: f32,
) -> El {
    let animate = streaming_motion(s);
    let md = |i: usize, part: &ThoughtPart| {
        let style = outline::thought_markdown_style(p);
        // Finished thoughts skip per-paragraph word reveal; only a live streaming part fades
        // in newly arriving tokens, while the whole expanded section fades in at once below.
        let reveal = if animate && part.streaming { fade } else { 0.0 };
        let meta = stream_meta.get(i).copied().unwrap_or_default();
        let body_cow = part.body.as_cow();
        let part_scope = format!("{fold_row}-{key}-{i}");
        markdown_styled_wrap_scanned::<S, (&[Range<usize>], rune_kit::Highlight)>(
            p,
            body_cow.as_ref(),
            reveal,
            part.streaming,
            animate,
            style,
            Vec::new(),
            Vec::new(),
            None,
            || None,
            &[],
            None,
            None,
            CodeWrap::scoped(&part_scope),
            meta.hints,
            meta.stream_key,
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
                .map(|(i, part)| col().key(format!("part-{i}")).w_full().child(md(i, part))),
        ),
    };
    let section = nested_collapsible(
        p,
        NESTED_GAP,
        body,
        crate::disclosure::collapse_in_row::<S>(key.to_owned(), default_open, fold_row, hold, hint),
    );
    outline::finish_reasoning_body(section, top_offset, closing)
}
