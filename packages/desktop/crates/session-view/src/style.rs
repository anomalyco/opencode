//! Timeline-specific Markdown, reasoning disclosure, and stopped-turn helpers.
//!
//! Shared pure UI tokens, typography, layout metrics, Markdown styling, Find marks, and spinners
//! live in [`opencode_ui::style`] and are re-exported here for compatibility.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

type CodeLinks = Rc<HashMap<String, Option<String>>>;
type MdMedia = crate::images::markdown::MdMedia;

use rune::{Color, El, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Markdown, MarkdownStyle};
use rune_theme_opencode::icons as ic;

use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;

pub use opencode_ui::style::*;

/// A thought's Markdown: 13/20 at the body weight (`message-part.css:677-682`), stepping up to
/// 13.5/21.5 in High-readability mode.
const THOUGHT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);

fn thought_font() -> TextStyle {
    if opencode_ui::readability::active() {
        TextStyle::new(13.5, 430.0).lh(21.5).tracking(0.05).features("'cv05' 1")
    } else {
        THOUGHT
    }
}

/// Between the thoughts of one row (`timeline-next.css:40-45`: `gap: 12px`).
const THOUGHT_RUN_GAP: f32 = 12.0;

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
pub fn reasoning<S: TimelineHost>(s: &S, p: &Pal, key: &str, parts: &[ThoughtPart], secs: Option<i64>, thinking: bool, open: bool, fade: f32) -> El {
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
        if part.body.is_blank() { continue; }
        let cow = part.body.as_cow();
        let trimmed = cow.trim();
        if trimmed.is_empty() { continue; }
        if non_empty > 0 { total += THOUGHT_RUN_GAP; }
        non_empty += 1;
        for (pi, para) in trimmed.split("\n\n").map(str::trim).filter(|s| !s.is_empty()).enumerate() {
            if pi > 0 { total += PARA_GAP; }
            for line in para.lines() {
                total += (line.trim().chars().count().max(1) as f32 / CHARS_PER_LINE).ceil() * LINE_H;
            }
        }
    }
    if non_empty == 0 { 0.0 } else { total }
}

/// Like [`reasoning`], pinning an open header `sticky` points below the scroll viewport's top
/// (`opencode#65246`, matching open tool groups in `turns::group` and `compaction::quiet_view`).
#[allow(clippy::too_many_arguments)]
pub fn reasoning_at<S: TimelineHost>(s: &S, p: &Pal, key: &str, parts: &[ThoughtPart], secs: Option<i64>, thinking: bool, open: bool, fade: f32, sticky: f32) -> El {
    reasoning_in_row(s, p, key, None, parts, &[], secs, thinking, open, fade, sticky)
}

/// Like [`reasoning_at`], naming the owning timeline row (`row_key`) when it is not the default
/// standalone `th-{msg}-{index}` (for example a thought-only `c-*` group or a nested `r-*` step).
#[allow(clippy::too_many_arguments)]
pub(crate) fn reasoning_in_row<S: TimelineHost>(s: &S, p: &Pal, key: &str, row_key: Option<&str>, parts: &[ThoughtPart], stream_meta: &[ThoughtStreamMeta], secs: Option<i64>, thinking: bool, open: bool, fade: f32, sticky: f32) -> El {
    let streaming = thinking;
    // What it shows untouched: Timeline detail's Thinking setting, live and settled alike.
    let default_open = s.timeline_detail().expanded(crate::detail::Category::Thinking);
    // Shutting, the thought stays mounted under the row's clip while its height folds away;
    // `open` stays as the press sees it, so a press mid-fold springs it back (never a snap).
    let closing = crate::disclosure::is_shutting(s, key);
    // `hideDetails={props.parts.every((part) => !part.text.trim())}` (`thought.tsx:50`).
    let has_details = parts.iter().any(|part| !part.body.is_blank());
    let open = open && has_details;
    let closing = closing && has_details;
    let thinking_word = opencode_i18n::t!("ui.sessionTurn.status.thinking");
    let thought_word = opencode_i18n::t!("ui.message.thought");
    let title = if streaming { crate::working::shimmer(s, p, thinking_word, UI) } else { text(thought_word).font(UI).color(p.muted) };
    // Extract the latest completed thought summary heading (`message-content.tsx:917`,
    // `reasoningHeading`) while shut (`!open`): shown via `heading_row` in `p.muted` beside
    // shimmering "Thinking" while streaming and kept under the same drum key beside "Thought"
    // once settled (hidden when open so the trigger never repeats the bold heading in the body).
    let raw_heading = parts.iter().rev().find_map(|part| part.body.heading());
    let heading = (!open).then_some(raw_heading.as_deref()).flatten();
    let settled_secs = (!streaming).then_some(secs).flatten().filter(|&n| n > 0);
    let duration = settled_secs.map(|n| crate::turns::elapsed(n * 1000));
    let long_duration = settled_secs.is_some_and(|n| n >= 10);
    let label = match (streaming, heading, duration.as_deref()) {
        (true, Some(head), _) => format!("{thinking_word} {head}"),
        (true, None, _) => thinking_word.to_string(),
        (false, Some(head), Some(took)) => format!("{thought_word} {head} \u{00b7} {took}"),
        (false, Some(head), None) => format!("{thought_word} {head}"),
        (false, None, Some(took)) => format!("{thought_word} {took}"),
        (false, None, None) => thought_word.to_string(),
    };
    let tnum = UI.features("'tnum' 1");
    // Its words as official's trigger names itself from them, "Thought 4s": the texts below are
    // nothing new for a reader. Keep the heading drum mounted across open/close on `SLIDE`
    // (`tail::status_row`) so its clipped width leads `▾` instead of leaving a fading duplicate.
    let mut trigger = row()
        .key("trigger").label(label).busy(streaming).w_full().min_w(0.0).h(28.0).gap(0.0).center_y().radius(4.0)
        .animate_layout().animated_changes().motion(opencode_ui::roll::SLIDE)
        .child(title.key(if streaming { "thinking" } else { "thought" }));
    if raw_heading.is_some() || duration.is_some() {
        let secondary = match (open, raw_heading.as_deref(), duration.as_deref()) {
            (false, Some(head), Some(took)) if long_duration => format!("{head}\t\u{00b7} {took}"),
            (false, Some(head), _) => head.to_owned(),
            (false, None, Some(took)) if long_duration => format!("\t{took}"),
            (true, _, Some(took)) => format!("\t{took}"),
            _ => String::new(),
        };
        let sec_label = secondary.trim_start_matches('\t').replace('\t', " ");
        let reduced = s.reduced_motion();
        let line = UI.line_px();
        let (muted, faint) = (p.muted, p.faint);
        let render_face = move |words: &str, _live: bool| -> El {
            let head_el = |w: &str| {
                let h = text(w.to_owned()).key("a").font(UI).color(muted);
                if reduced { h.shrink().min_w(0.0).truncate_fade() } else { h }
            };
            let base = row().key("label").min_w(0.0).h(line).center_y();
            let label = match words.split_once('\t') {
                Some(("", took)) => base.child(text(took.to_owned()).key("a").font(tnum).color(muted)),
                Some((head, tail_dur)) => base.gap(6.0).child(head_el(head)).child(text(tail_dur.to_owned()).key("b").font(tnum).color(faint)),
                None => base.child(head_el(words)),
            };
            if reduced { label.shrink() } else { label.w_full() }
        };
        let measure_face = move |words: &str| -> f32 {
            match words.split_once('\t') {
                Some(("", took)) => rune::text::measure(took, &[], tnum, None).0,
                Some((head, tail_dur)) => rune::text::measure(head, &[], UI, None).0 + 6.0 + rune::text::measure(tail_dur, &[], tnum, None).0,
                None => rune::text::measure(words, &[], UI, None).0,
            }
        };
        let edge_x = if has_details { 6.0 } else { opencode_ui::roll::EDGE_X };
        trigger = trigger.child(
            opencode_ui::drum::Drum::new(format!("heading/{key}"), secondary, UI, p.muted)
                .label(sec_label).lead(6.0).edge_x(edge_x).shrink(true).reduced(reduced)
                .face(&render_face).measure(&measure_face).build().key("heading"),
        );
    }
    if !open && let Some(took) = &duration {
        trigger = trigger.help(format!("{thought_word} \u{00b7} {took}")).help_above().help_anchor("thought");
    }
    // A row whose thoughts are all empty is neither expandable nor clickable (`hideDetails`).
    let hold = format!("{key}/head");
    let fold_row = row_key.map(str::to_owned).or_else(|| crate::disclosure::row_key(key)).unwrap_or_else(|| hold.clone());
    // Collapse-only fallback for `sweeps_end`: skip walking reasoning text while shut or closing.
    let hint = if open { thought_height_hint(parts) } else { 0.0 };
    let trigger = if has_details {
        let a = el().key("arrow").w(16.0).h(24.0).ml(6.0).width_leads().center().child(arrow(p, open));
        trigger
            .role("button")
            .expanded(open)
            .focus_default(p)
            .hover_group_focus()
            // The triangle fades in under the pointer or keyboard focus (`collapsible.css:26-29`).
            .hover_motion(HOVER_FADE, HOVER_FADE)
            .on_press(crate::disclosure::set_in_row::<S>(key.to_owned(), default_open, fold_row.clone(), hold.clone(), hint))
            .child(if open || hover_none() { a } else { a.group_opacity(0.0, 1.0) })
    } else {
        trigger.role("group")
    };
    // Square opaque `bg_base` bar behind the rounded trigger so lines and the nested rail
    // scrolling beneath never peek through corners, and a collapsing body (`disclosure::reveal`
    // under Rune's `Hold`) wipes cleanly under it.
    let mut head = row().key("head").w_full().child(trigger);
    if has_details {
        head = head.fill(p.bg_base);
    }
    if open || closing {
        let soft = rune::Shadow { y: 10.0, blur: 20.0, color: p.bg_base, ..Default::default() };
        head = head.sticky_top(sticky).stuck_shadow(soft);
    }
    let mut c = col().w_full().child(head);
    if open || closing {
        c = c.child(reasoning_body::<S>(p, key, default_open, fold_row, hold, hint, parts, stream_meta, closing, fade, 0.0));
    }
    c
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
    let md = |i: usize, part: &ThoughtPart| {
        let style = markdown_style(p, p.muted, content_w() - 48.0).body_font(thought_font()).heading_font(1, THOUGHT).heading_font(2, THOUGHT).heading_font(3, THOUGHT).heading_font(4, THOUGHT);
        // Finished thoughts skip per-paragraph word reveal; only a live streaming part fades
        // in newly arriving tokens, while the whole expanded section fades in at once below.
        let reveal = if part.streaming { fade } else { 0.0 };
        let meta = stream_meta.get(i).copied().unwrap_or_default();
        let body_cow = part.body.as_cow();
        markdown_styled_wrap_scanned::<S, (&[Range<usize>], rune_kit::Highlight)>(
            p,
            body_cow.as_ref(),
            reveal,
            part.streaming,
            style,
            Vec::new(),
            Vec::new(),
            None,
            || None,
            &[],
            None,
            None,
            CodeWrap::default(),
            meta.hints,
            meta.stream_key,
        )
    };
    // One thought is its words; several stand a paragraph apart, an empty one left out unless
    // the model is writing it (`thought.tsx:73-83`).
    let body = match parts {
        [one] => col().key("thought").w_full().child(md(0, one)),
        _ => col().key("thought").w_full().gap(THOUGHT_RUN_GAP).children(
            parts.iter().enumerate().filter(|(_, part)| part.streaming || !part.body.is_blank()).map(|(i, part)| col().key(format!("part-{i}")).w_full().child(md(i, part))),
        ),
    };
    // The whole expanded thought fades in as one section while its height folds open on the
    // fold's spring (`disclosure::set`, 0.20 s): a 0.12 s fade lands under the height's edge
    // rather than trailing it (#1858).
    let fade_in = rune::Transition::asymmetric(rune::Transition::opacity(), rune::Transition::none())
        .springs(rune::SpringPair::new(rune::Spring::new(0.12, 0.0), rune::Spring::NONE));
    let section = nested_collapsible(p, NESTED_GAP, body, crate::disclosure::collapse_in_row::<S>(key.to_owned(), default_open, fold_row, hold, hint));
    let section = if top_offset != 0.0 { section.mt(top_offset) } else { section };
    // Opening fades the whole section in as it folds open; shutting skips the fade, so nothing
    // replays it. The section keeps one wrapper open and closing alike: only its height
    // drops on the press frame (its words stay painted under the row's clip), never its
    // place in the tree, which would remount it mid-shut.
    let section = if closing { section } else { section.transition(fade_in).enter_in_instant() };
    crate::disclosure::body_slot(section, closing)
}

/// Per-markdown code-block wrapping state (`Settings › Timeline › Wrap code blocks` plus any
/// per-block hover toggles keyed by `"{scope}:{index}"`).
#[derive(Clone, Default)]
pub struct CodeWrap {
    pub default: bool,
    pub scope: Rc<str>,
    pub overrides: Option<Rc<HashMap<String, bool>>>,
    /// When set, `code_card` evaluates narrow-pane overflow for top-level code blocks via a
    /// boolean `layout_with` predicate on this column frame key instead of reading exact width.
    pub(crate) overflow_frame: Option<Rc<str>>,
}

impl CodeWrap {
    pub fn of<S: TimelineHost>(s: &S, scope: &str) -> Self {
        // Only this scope's toggles (`<scope>:<n>`), not every block's the window has.
        let overrides = s
            .code_wrap_overrides()
            .map(|m| m.iter().filter(|(k, _)| k.strip_prefix(scope).is_some_and(|r| r.starts_with(':'))).map(|(k, &on)| (k.clone(), on)).collect::<HashMap<_, _>>())
            .filter(|m| !m.is_empty())
            .map(Rc::new);
        Self { default: s.wrap_code_blocks(), scope: Rc::from(scope), overrides, overflow_frame: None }
    }

    pub(crate) fn with_overflow_frame(mut self, frame: Option<Rc<str>>) -> Self {
        self.overflow_frame = frame;
        self
    }
}

/// `copied` are the copy buttons showing their ticks (`copied::current`), for code blocks' own.
/// `chips` are the tooltips of the session chips in `src` (`session_chips::tips`), by link.
/// `code_links` is the inline code naming files the host found (`TimelineHost::code_links`).
#[allow(clippy::too_many_arguments)]
pub fn markdown_styled<S: TimelineHost, H: rune_kit::markdown::HighlightItem>(
    p: &Pal, src: &str, fade: f32, streaming: bool, style: MarkdownStyle, highlights: Vec<H>,
    copied: Vec<String>, media: Option<MdMedia>, chips: &[(String, String)],
    tentative: Option<rune::Direction>, code_links: Option<CodeLinks>,
) -> El {
    markdown_styled_wrap::<S, H>(p, src, fade, streaming, style, highlights, copied, media, chips, tentative, code_links, CodeWrap::default())
}

/// Link-interaction options differing between assistant reply Markdown and user-bubble Markdown.
pub(crate) struct MarkdownLinkOpts {
    pub check_can_open_session: bool,
    pub instant_external: bool,
    pub session: Option<String>,
    pub message: Option<Rc<str>>,
}

thread_local! {
    static EMPTY_TIPS: Rc<[(String, String)]> = Rc::from([]);
}

/// Shared zero-allocation empty session-chip tooltip slice for Markdown builds without chips.
#[inline]
pub(crate) fn empty_tips() -> Rc<[(String, String)]> {
    EMPTY_TIPS.with(Rc::clone)
}

#[inline]
fn shared_tips(chips: &[(String, String)]) -> Rc<[(String, String)]> {
    if chips.is_empty() {
        empty_tips()
    } else {
        Rc::from(chips)
    }
}

/// Bundled shared Markdown chrome parameters threaded through [`configure_markdown`].
pub(crate) struct MarkdownExtras<H> {
    pub style: MarkdownStyle,
    pub highlights: Vec<H>,
    pub copied: Vec<String>,
    pub tips: Rc<[(String, String)]>,
    pub has_session_refs: bool,
    pub has_fence: bool,
    pub code_links: Option<CodeLinks>,
    pub code_wrap: CodeWrap,
    pub link_opts: MarkdownLinkOpts,
}

fn code_links_key(links: Option<&HashMap<String, Option<String>>>) -> Option<u64> {
    let links = links?;
    let mut sum = 0u64;
    for (k, v) in links {
        let mut one = rustc_hash::FxHasher::default();
        (k.as_str(), v.as_deref()).hash(&mut one);
        let mut m = one.finish();
        m ^= m >> 30;
        m = m.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        m ^= m >> 27;
        m = m.wrapping_mul(0x94d0_49bb_1331_11eb);
        m ^= m >> 31;
        sum = sum.wrapping_add(m);
    }
    let mut h = rustc_hash::FxHasher::default();
    (links.len(), sum).hash(&mut h);
    Some(h.finish())
}

fn unverified_code_link(url: &str, links: Option<&HashMap<String, Option<String>>>) -> bool {
    url.strip_prefix(CODE_LINK).is_some_and(|code| !links.is_some_and(|f| f.contains_key(code)))
}

/// Wires shared timeline Markdown chrome (selection, wide scrolling, code/diagram cards,
/// per-block wrap overrides, session chips, verified inline-code file links, tooltips, and
/// primary/secondary link handlers) onto `md`.
pub(crate) fn configure_markdown<S: TimelineHost, H: rune_kit::markdown::HighlightItem>(
    p: &Pal,
    md: Markdown,
    extras: MarkdownExtras<H>,
) -> Markdown {
    use crate::user_parts::{session_of_link, session_of_raw_link};
    let MarkdownExtras { style, highlights, copied, tips, has_session_refs, has_fence, code_links, code_wrap, link_opts } = extras;
    let style = style.math_scale(crate::scroller::device_scale());
    let pal = *p;
    let full = has_fence.then(|| Rc::new(style.clone()));
    let code_key = code_links_key(code_links.as_deref());
    let CodeWrap { default: wrap_default, scope: wrap_scope, overrides: wrap_overrides, overflow_frame } = code_wrap;
    let override_scope = wrap_overrides.is_some().then(|| Rc::clone(&wrap_scope));
    let MarkdownLinkOpts { check_can_open_session, instant_external, session: msg_session, message } = link_opts;
    let mut md = md
        .style(style)
        .highlights(highlights)
        .selectable(true)
        .scroll_wide(true)
        // Official Markdown sets `overflow-wrap: break-word` (`packages/session-ui/src/components/markdown.css:54`)
        // so long URLs wrap inside the column while `scroll_wide(true)` keeps code and tables scrolling.
        .wrap_anywhere(true)
        .wrap_code(wrap_default)
        .code_frame_key((
            pal.theme, pal.generation, pal.dark, pal.forced, pal.readable,
            opencode_ui::readability::stamp(), opencode_i18n::locale().id(),
            &copied, wrap_default, &wrap_scope, overflow_frame.as_deref(),
            crate::scroller::device_scale().to_bits(),
        ))
        .code_frame(move |card, c| code_card::<S>(&pal, card, c, &copied, wrap_default, &wrap_scope, overflow_frame.as_deref()))
        .on_link_key((check_can_open_session, instant_external, code_key));
    md = if code_links.is_none() && !check_can_open_session && !instant_external {
        md.on_link_tx(|s: &mut S, url: &str, tx: &mut Tx| match session_of_link(url) {
            Some(_) if tx.button() == rune::PointerButton::Middle => {}
            Some(id) => s.open_session(id, tx),
            None if session_of_raw_link(url).is_some() || url.starts_with(CODE_LINK) => {}
            None => s.open_link(url, tx),
        })
    } else {
        let code_click = code_links.as_ref().map(Rc::clone);
        md.on_link_tx(move |s: &mut S, url: &str, tx: &mut Tx| match session_of_link(url) {
            // A session's chip is the app's own address: a middle click opens nothing (Desktop's
            // window-open handler refuses its own pages).
            Some(_) if tx.button() == rune::PointerButton::Middle => {}
            Some(id) if !check_can_open_session || s.can_open_session() => s.open_session(id, tx),
            Some(_) => {}
            None if session_of_raw_link(url).is_some() => {}
            // Block attacker-authored `[click](opencode-code-path:...)` links in Markdown: only
            // app-verified inline code spans present in `code_links` may use `CODE_LINK`.
            None if unverified_code_link(url, code_click.as_deref()) => {}
            None => {
                if instant_external { tx.instant(); }
                s.open_link(url, tx);
            }
        })
    };
    if let Some(full) = full {
        md = md
            .diagram_frame(move |card, d| crate::diagram::frame::<S>(&pal, card, d, &full))
            .diagram_frame_key((pal.theme, pal.generation, pal.dark, pal.forced, pal.readable, opencode_ui::readability::stamp(), opencode_i18n::locale().id(), crate::diagram::shown_id()));
    }
    if let Some(ver) = S::reply_link_help_version() { md = md.link_help_key((code_key, &*tips, ver, opencode_i18n::locale().id())); }
    // A verified inline-code path shows its resolved target when workspace suffix search
    // redirected a bare/partial name (or when shadowed by an external path), and `None` when
    // it opens the exact path written. Attacker-authored `opencode-code-path:` Markdown links
    // NEVER suppress their hover URL.
    md = if code_links.is_none() && tips.is_empty() {
        md.link_help(|url| if session_of_raw_link(url).is_some() { None } else { S::reply_link_help(url) })
    } else {
        let code_help = code_links.as_ref().map(Rc::clone);
        md.link_help(move |url| {
            if let Some(code) = url.strip_prefix(CODE_LINK)
                && let Some(tip) = code_help.as_ref().and_then(|f| f.get(code))
            {
                return tip.clone();
            }
            if session_of_raw_link(url).is_some() { return None; }
            tips.iter().find(|(l, _)| l == url).map(|(_, t)| t.clone()).or_else(|| S::reply_link_help(url))
        })
    };
    if let Some((overrides, scope)) = wrap_overrides.zip(override_scope) {
        let mut scoped: Vec<(&str, bool)> = overrides
            .iter()
            .filter_map(|(k, &v)| k.strip_prefix(&*scope).filter(|r| r.starts_with(':')).map(|r| (r, v)))
            .collect();
        scoped.sort_unstable_by_key(|(k, _)| *k);
        md = md.code_wrap_key((wrap_default, &scoped)).code_wrap(move |index, _| overrides.get(&format!("{scope}:{index}")).copied().unwrap_or(wrap_default));
    }
    if has_session_refs { md = md.link_style(move |url| crate::session_chips::look(&pal, url)); }
    md = md.on_link_secondary_key((code_key, msg_session.as_deref(), message.as_deref()));
    md = if code_links.is_none() && message.is_none() {
        md.on_link_secondary(|s: &mut S, url: &str, press, tx: &mut Tx| {
            if let Some(id) = session_of_link(url).or_else(|| session_of_raw_link(url)) { s.session_chip_menu(id, press, tx); }
            else if !url.starts_with(CODE_LINK) { let _ = s.reply_link_menu(url, press, tx); }
        })
    } else {
        let code_menu = code_links.as_ref().map(Rc::clone);
        md.on_link_secondary(move |s: &mut S, url: &str, press, tx: &mut Tx| {
            if let Some(id) = session_of_link(url).or_else(|| session_of_raw_link(url)) {
                s.session_chip_menu(id, press, tx);
            } else if (unverified_code_link(url, code_menu.as_deref()) || !s.reply_link_menu(url, press, tx))
                && let Some(mid) = &message
            {
                let at = crate::images::menu::MenuAt {
                    session: msg_session.clone().or_else(|| s.active_session_id().map(str::to_owned)),
                    message: Some(mid.to_string()),
                    image: None,
                };
                s.context_menu(at, press, tx);
            }
        })
    };
    // A path a finished reply names that the host found is a link in `text-code-path`, without
    // its chip (`markdown.css:443-450`), underlined under the pointer; a press opens it.
    if let Some(found) = code_links {
        md = md.code_link(p.v2.text_code_path, move |code| found.contains_key(code).then(|| format!("{CODE_LINK}{code}")));
    }
    md
}

/// Pre-scanned content hints from `timeline::row_height::TextScan` used to skip redundant
/// table, session-link, image, and favicon wiring on replies without those constructs.
#[derive(Clone, Copy)]
pub(crate) struct MarkdownHints {
    pub(crate) has_pipe: bool,
    pub(crate) has_img: bool,
    pub(crate) has_link: bool,
    pub(crate) has_ses_raw: bool,
    pub(crate) has_fence: bool,
}

/// Like [`markdown_styled`], with explicit code-block wrapping preference and per-block overrides.
#[allow(clippy::too_many_arguments)]
pub fn markdown_styled_wrap<S: TimelineHost, H: rune_kit::markdown::HighlightItem>(
    p: &Pal, src: &str, fade: f32, streaming: bool, style: MarkdownStyle, highlights: Vec<H>,
    copied: Vec<String>, media: Option<MdMedia>, chips: &[(String, String)],
    tentative: Option<rune::Direction>, code_links: Option<CodeLinks>, code_wrap: CodeWrap,
) -> El {
    markdown_styled_wrap_scanned::<S, H>(
        p, src, fade, streaming, style, highlights, copied, None, || media, chips, tentative, code_links, code_wrap, None, None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn markdown_styled_wrap_scanned<S: TimelineHost, H: rune_kit::markdown::HighlightItem>(
    p: &Pal, src: &str, fade: f32, streaming: bool, style: MarkdownStyle, highlights: Vec<H>,
    copied: Vec<String>, message: Option<Rc<str>>, make_media: impl FnOnce() -> Option<MdMedia>,
    chips: &[(String, String)], tentative: Option<rune::Direction>, code_links: Option<CodeLinks>,
    code_wrap: CodeWrap, hints: Option<MarkdownHints>, stream_key: Option<rune_kit::markdown::StreamSourceKey>,
) -> El {
    // Its texts join the timeline's selection group rather than forming one of their own, so
    // a drag runs on out of this reply into the rest of the timeline.
    let rewritten = S::rewrite_markdown(src);
    let raw_src = rewritten.as_deref().unwrap_or(src);
    let hints = if rewritten.is_some() { None } else { hints };
    let build = |enhanced: &crate::table_fmt::EnhancedView<'_>| -> El {
        let md_src = enhanced.text;
        let has_session_refs = !chips.is_empty() || hints.map_or_else(|| md_src.contains("session-raw:"), |h| h.has_ses_raw);
        let remapped_highlights: Vec<(Vec<Range<usize>>, rune_kit::Highlight)> = highlights
            .into_iter()
            .map(|h| {
                let (ranges, hl) = h.into_ranges();
                (if enhanced.is_edited() { ranges.into_iter().map(|r| enhanced.remap_range(r)).collect() } else { ranges }, hl)
            })
            .collect();
        let (has_img, has_link) = hints.map_or((true, true), |h| (h.has_img, h.has_link));
        let media = if has_img || has_link { make_media() } else { None };
        let link_opts = MarkdownLinkOpts {
            check_can_open_session: false,
            instant_external: false,
            session: None,
            message: message.or_else(|| media.as_ref().and_then(|m| m.message.clone())),
        };
        // Only attach `StreamSourceKey` on unmodified, identity-text streaming Markdown so any
        // host rewrite or `table_fmt` in-place edit falls back cleanly to exact content checks.
        let verified_key = stream_key.filter(|k| streaming && rewritten.is_none() && !enhanced.is_edited() && k.len == md_src.len());
        let base = verified_key.map_or_else(|| Markdown::borrowed().streaming(streaming), Markdown::for_stream);
        let has_fence = hints.map_or_else(|| md_src.contains("```") || md_src.contains("~~~"), |h| h.has_fence);
        let mut md = configure_markdown::<S, _>(
            p,
            base,
            MarkdownExtras {
                style,
                highlights: remapped_highlights,
                copied,
                tips: shared_tips(chips),
                has_session_refs,
                has_fence,
                code_links,
                code_wrap,
                link_opts,
            },
        );
        // Leave `Markdown`'s `-1.0` sentinel untouched when `fade <= 0.0` so settled
        // replies never register word-reveal state (`rune-kit/src/markdown/render/inline.rs:247`).
        if fade > 0.0 { md = md.reveal(fade); }
        // Each block reads the way its own words do, code always left to right; until a reply's
        // first words arrive it reads the way its prompt does.
        if let Some(d) = tentative { md = md.dir_tentative(d); }
        let md = match media {
            Some(m) if has_img => crate::images::markdown_pictures::<S>(p, md, m),
            Some(m) if has_link => {
                let favicons = m.store;
                md.link_favicon_key(favicons.favicon_key())
                    .link_favicon(move |url| favicons.favicon(url))
            }
            _ => md,
        };
        md.build_str(&crate::palette::kit(p), md_src).selection_group(false)
    };
    if hints.is_some_and(|h| !h.has_pipe) {
        build(&crate::table_fmt::EnhancedView::borrowed(raw_src))
    } else {
        crate::table_fmt::with_enhanced_tables(raw_src, streaming, build)
    }
}

/// A code block with Desktop's hover toolbar (`markdown.css`'s `markdown-code-toolbar`): optional
/// plugin actions, per-block Wrap button (when the block overflows), and Copy button, sitting 4 pt
/// in from the top right over an opaque background fade that stops 1 pt inside the block's 0.5 pt
/// border (`anomalyco/opencode#64545`, `#64576`).
fn code_line_width_cached(source: &str) -> f32 {
    use std::cell::{Cell, RefCell};
    const KEPT: usize = 512;
    thread_local! {
        static CACHE: RefCell<crate::timeline::lru::SessionLru<(u64, usize, u64), f32, KEPT>> =
            RefCell::new(crate::timeline::lru::SessionLru::new());
        static PITCH: Cell<Option<(u64, bool, f32)>> = const { Cell::new(None) };
    }
    if source.is_empty() {
        return 0.0;
    }
    let epoch = rune::text::font_epoch();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut h);
    let key = (h.finish(), source.len(), epoch);
    CACHE.with_borrow_mut(|c| {
        *c.get_or_insert_with(key, || {
            let (fixed_pitch, wide_ascii) = match PITCH.get() {
                Some((e, fp, wa)) if e == epoch => (fp, wa),
                _ => {
                    let w0 = rune::text::measure("0", &[], CODE, None).0;
                    let wi = rune::text::measure("i", &[], CODE, None).0;
                    let ww = rune::text::measure("W", &[], CODE, None).0;
                    let fp = w0 > 0.0 && (w0 - wi).abs() < 0.01 && (w0 - ww).abs() < 0.01;
                    let wa = w0.max(wi).max(ww).max(CODE.size) * 1.1;
                    PITCH.set(Some((epoch, fp, wa)));
                    (fp, wa)
                }
            };
            let mut max_w = 0.0f32;
            let mut widest_ascii: Option<(usize, &str)> = None;
            for raw in source.split('\n') {
                let trimmed = raw.strip_suffix('\r').unwrap_or(raw);
                for line in trimmed.split('\r') {
                    if line.is_empty() {
                        continue;
                    }
                    let bytes = line.as_bytes();
                    if fixed_pitch && bytes.iter().all(|&b| (0x20..0x7f).contains(&b) || b == b'\t') {
                        let mut cols = 0usize;
                        for &b in bytes {
                            cols += if b == b'\t' { 4 - (cols % 4) } else { 1 };
                        }
                        if widest_ascii.is_none_or(|(best, _)| cols > best) {
                            widest_ascii = Some((cols, line));
                        }
                    } else if !bytes.contains(&b'\t') && bytes.iter().all(|&b| (0x20..0x7f).contains(&b)) && (bytes.len() as f32) * wide_ascii <= max_w {
                        continue;
                    } else {
                        max_w = max_w.max(rune::text::measure(line, &[], CODE, None).0);
                    }
                }
            }
            if let Some((_, line)) = widest_ascii {
                max_w = max_w.max(rune::text::measure(line, &[], CODE, None).0);
            }
            max_w
        }).0
    })
}

fn code_card_overflows(c: &rune_kit::CodeFrame<'_>, scale: f32, overflow_frame: Option<&str>) -> bool {
    if c.overflows_at(scale) {
        return true;
    }
    let Some(frame) = overflow_frame else {
        return false;
    };
    let widest = code_line_width_cached(c.source);
    if widest <= 0.0 {
        return false;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let border_side = (0.5 * s + 1.0 / 64.0).floor().max(1.0) / s;
    let needed = widest + 24.0 + 2.0 * border_side;
    let max_w = content_w().max(0.0);
    let side_pad = sides();
    rune::memo::layout_with(frame, move |r| (r[2] - side_pad).clamp(0.0, max_w) < needed).unwrap_or(false)
}

fn code_card<S: TimelineHost>(p: &Pal, card: El, c: &rune_kit::CodeFrame<'_>, copied: &[String], wrap_default: bool, scope: &str, overflow_frame: Option<&str>) -> El {
    let key = copy_key("code-copy", &(c.index, c.source));
    let copy = copy_button::<S>(p, c.source, key, opencode_i18n::t!("ui.message.copy"), copied);
    let actions = if c.open { Vec::new() } else { S::code_block_actions(p, c.language, c.source) };
    let wrap = (!c.open && code_card_overflows(c, crate::scroller::device_scale(), overflow_frame))
        .then(|| wrap_button::<S>(p, format!("{scope}:{}", c.index), c.wrapped, wrap_default));
    // `markdown.css:421-432` (UP-065 #64576): opaque code background behind the hover buttons,
    // fading 24 pt left and 8 pt down so lines soften instead of cutting, stopping 1 pt inside
    // the block's 0.5 pt hairline border (`inset: -3px -3px -8px -24px` around the 4 pt-inset buttons).
    let backdrop = el()
        .key("code-actions-bg").pin(Some(-24.0), Some(-3.0), Some(-3.0), Some(-8.0))
        .clip_fade_linear(24.0, 0.0, 0.0, 8.0).inert()
        .child(el().w_full().h_full().radius(5.0).fill(p.code_bg));
    let buttons = row().key("code-actions").gap(2.0).pin(None, Some(4.0), Some(4.0), None)
        .child(backdrop).children(actions).children(wrap).child(copy);
    // It also shows while the keyboard is on it or a plugin's action beside it
    // (`markdown.css:379-382`'s `:focus-within`), and always where nothing hovers: its
    // `opacity: 0` is `@media (hover: hover)` only (`markdown.css:359`).
    let idle = if hover_none() { 1.0 } else { 0.0 };
    col().w_full().hover_group_focus().hover_motion(HOVER_FADE, HOVER_FADE)
        .child(card).child(buttons.group_opacity(idle, 1.0))
}

/// The 24 pt ghost button that toggles soft-wrapping for one code block (`markdown.tsx:240-264`).
fn wrap_button<S: TimelineHost>(p: &Pal, key: String, wrapped: bool, wrap_default: bool) -> El {
    let label = if wrapped { opencode_i18n::t!("ui.message.unwrapLines") } else { opencode_i18n::t!("ui.message.wrapLines") };
    row()
        .key("wrap").role("button").label(label).help(label).help_above()
        .size(24.0, 24.0).center().radius(6.0).focus_default(p)
        .hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT)
        .on_press(move |s: &mut S, _tx: &mut Tx| {
            let next = !wrapped;
            // Choosing the default again follows Settings › Timeline › Wrap code blocks from then on.
            s.set_code_wrap_override(key.clone(), (next != wrap_default).then_some(next));
        })
        .child(icon(&ic::TEXT_WRAP, 16.0).color(p.icon_muted))
}

/// A copy button's `copied::mark_copied` mark: `prefix` and a hash of `what`.
fn copy_key(prefix: &str, what: &impl Hash) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    what.hash(&mut h);
    format!("{prefix}-{:016x}", h.finish())
}

/// The 24 pt ghost button that copies `text`, its glyph a tick for a moment after (while
/// `copied` holds its `key`), its tooltip `label` until then.
fn copy_button<S: TimelineHost>(p: &Pal, text: &str, key: String, label: &'static str, copied: &[String]) -> El {
    let done = copied.contains(&key);
    let glyph = icon(if done { &ic::CHECK } else { &ic::OUTLINE_COPY }, 16.0).color(p.icon_muted);
    crate::copied::icon_button::<S>(p, "copy", key, done, label, true, glyph, text.to_owned())
}

/// `markdown_view` with its body text in `color`, its diagrams at most `width` points wide.
pub fn markdown_tinted<S: TimelineHost>(p: &Pal, src: &str, fade: f32, streaming: bool, color: Color, width: f32) -> El {
    markdown_with_highlights::<S>(p, src, fade, streaming, color, width, Vec::new(), Vec::new(), None, &[], None, None)
}

#[allow(clippy::too_many_arguments)]
pub fn markdown_with_highlights<S: TimelineHost>(
    p: &Pal, src: &str, fade: f32, streaming: bool, color: Color, width: f32,
    highlights: Vec<(&[Range<usize>], rune_kit::Highlight)>, copied: Vec<String>,
    media: Option<MdMedia>, chips: &[(String, String)], tentative: Option<rune::Direction>,
    code_links: Option<CodeLinks>,
) -> El {
    markdown_styled::<S, _>(p, src, fade, streaming, markdown_style(p, color, width), highlights, copied, media, chips, tentative, code_links)
}

/// A stopped turn's tail: Desktop's quiet Interrupted, the last item of its reply footer
/// (`text-part-meta`: 12/18 at 440, tracking 0.05, faint; `message-part.css:608-623`). It rises
/// out of Working's place as Working goes, so the stop reads as the run settling (Kit's).
pub fn interrupted_label(p: &Pal) -> El {
    use crate::working::{COPY, COPY_AT, H, LANE_PAD};
    use rune::{Spring, SpringPair, Transition};
    let rise = LANE_PAD + H / 2.0 - (COPY_AT.1 + COPY / 2.0);
    let arrive = Transition::offset(0.0, rise).combined(Transition::opacity());
    row()
        .key("interrupted")
        .h(COPY)
        .center_y()
        .transition(Transition::asymmetric(arrive, Transition::opacity()).springs(SpringPair::new(Spring::new(0.24, 0.0), Spring::new(0.12, 0.0))))
        .child(text(opencode_i18n::t!("ui.message.interrupted")).font(TextStyle::new(12.0, 440.0).lh(18.0).tracking(0.05)).color(p.faint))
}
