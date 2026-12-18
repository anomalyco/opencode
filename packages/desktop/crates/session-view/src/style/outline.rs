//! Non-generic reasoning-row and Markdown builder helpers outlined from [`super`].

use std::collections::HashMap;
use std::rc::Rc;

use rune::{El, col, el, row, text};
use rune_kit::Markdown;

use super::{
    CODE_LINK, CodeLinks, HOVER_FADE, TRIGGER_INSET, ThoughtPart, UI, arrow, content_w, hover_none,
    markdown_style, mix_table_fmt_epoch,
    reasoning::{THOUGHT, thought_font, thought_height_hint_streaming},
    thought_height_hint,
};
use crate::focus::FocusExt;
use crate::palette::Pal;

pub(super) struct ReasoningHeaderMeta {
    pub(super) has_details: bool,
    pub(super) label: String,
    pub(super) word: &'static str,
    pub(super) heading_drum: Option<(String, String)>,
    pub(super) tooltip: Option<String>,
    pub(super) hint: f32,
}

#[inline(never)]
pub(super) fn reasoning_header_meta(
    parts: &[ThoughtPart<'_>],
    secs: Option<i64>,
    streaming: bool,
    open: bool,
) -> ReasoningHeaderMeta {
    let has_details = parts.iter().any(|part| !part.body.is_blank());
    let open = open && has_details;
    let thinking_word = opencode_i18n::t!("ui.sessionTurn.status.thinking");
    let thought_word = opencode_i18n::t!("ui.message.thought");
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
    let heading_drum = (raw_heading.is_some() || duration.is_some()).then(|| {
        let secondary = match (open, raw_heading.as_deref(), duration.as_deref()) {
            (false, Some(head), Some(took)) if long_duration => format!("{head}\t\u{00b7} {took}"),
            (false, Some(head), _) => head.to_owned(),
            (false, None, Some(took)) if long_duration => format!("\t{took}"),
            (true, _, Some(took)) => format!("\t{took}"),
            _ => String::new(),
        };
        let sec_label = secondary.trim_start_matches('\t').replace('\t', " ");
        (secondary, sec_label)
    });
    let tooltip = (!open)
        .then(|| {
            duration
                .as_ref()
                .map(|took| format!("{thought_word} \u{00b7} {took}"))
        })
        .flatten();
    let hint = if !open {
        0.0
    } else if streaming || parts.iter().any(|part| part.streaming) {
        thought_height_hint_streaming(parts)
    } else {
        thought_height_hint(parts)
    };
    ReasoningHeaderMeta {
        has_details,
        label,
        word: if streaming {
            thinking_word
        } else {
            thought_word
        },
        heading_drum,
        tooltip,
        hint,
    }
}

#[inline(never)]
pub(super) fn reasoning_heading_drum(
    p: &Pal,
    key: &str,
    secondary: String,
    sec_label: String,
    has_details: bool,
    quiet: bool,
) -> El {
    let tnum = UI.features("'tnum' 1");
    let line = UI.line_px();
    let (muted, faint) = (p.muted, p.faint);
    let render_face = move |words: &str, _live: bool| -> El {
        let head_el = |w: &str| {
            let h = text(w.to_owned()).key("a").font(UI).color(muted);
            if quiet {
                h.shrink().min_w(0.0).truncate_fade()
            } else {
                h
            }
        };
        let base = row().key("label").min_w(0.0).h(line).center_y();
        let label = match words.split_once('\t') {
            Some(("", took)) => base.child(text(took.to_owned()).key("a").font(tnum).color(muted)),
            Some((head, tail_dur)) => base
                .gap(6.0)
                .child(head_el(head))
                .child(text(tail_dur.to_owned()).key("b").font(tnum).color(faint)),
            None => base.child(head_el(words)),
        };
        if quiet {
            label.shrink()
        } else {
            label.w_full()
        }
    };
    let measure_face = move |words: &str| -> f32 {
        match words.split_once('\t') {
            Some(("", took)) => rune::text::measure(took, &[], tnum, None).0,
            Some((head, tail_dur)) => {
                rune::text::measure(head, &[], UI, None).0
                    + 6.0
                    + rune::text::measure(tail_dur, &[], tnum, None).0
            }
            None => rune::text::measure(words, &[], UI, None).0,
        }
    };
    let edge_x = if has_details {
        6.0
    } else {
        opencode_ui::roll::EDGE_X
    };
    opencode_ui::drum::Drum::new(format!("heading/{key}"), secondary, UI, p.muted)
        .label(sec_label)
        .lead(6.0)
        .pad_y(TRIGGER_INSET)
        .edge_x(edge_x)
        .shrink(true)
        .reduced(quiet)
        .face(&render_face)
        .measure(&measure_face)
        .build()
        .key("heading")
}

#[inline(never)]
pub(super) fn reasoning_trigger_base(
    label: String,
    streaming: bool,
    quiet: bool,
    title: El,
    heading_el: Option<El>,
    tooltip: Option<String>,
) -> El {
    let mut trigger = row()
        .key("trigger")
        .label(label)
        .busy(streaming)
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .gap(0.0)
        .center_y()
        .radius(4.0);
    if !quiet {
        trigger = trigger
            .animate_layout()
            .animated_changes()
            .motion(opencode_ui::roll::SLIDE);
    }
    trigger = trigger.child(title.key("thought")).children(heading_el);
    if let Some(tip) = tooltip {
        trigger = trigger.help(tip).help_above().help_anchor("thought");
    }
    trigger
}

#[inline(never)]
pub(super) fn reasoning_trigger_details_chrome(p: &Pal, trigger: El, open: bool) -> El {
    let a = el()
        .key("arrow")
        .w(16.0)
        .h(24.0)
        .ml(6.0)
        .width_leads()
        .center()
        .child(arrow(p, open));
    trigger
        .role("button")
        .expanded(open)
        .focus_default(p)
        .hover_group_focus()
        // The triangle fades in under the pointer or keyboard focus (`collapsible.css:26-29`).
        .hover_motion(HOVER_FADE, HOVER_FADE)
        .child(if open || hover_none() {
            a
        } else {
            a.group_opacity(0.0, 1.0)
        })
}

#[inline(never)]
pub(super) fn wrap_reasoning_head(
    p: &Pal,
    trigger: El,
    has_details: bool,
    open_or_closing: bool,
    sticky: f32,
    hold: &str,
    body: Option<El>,
) -> El {
    let mut head = row().key("head").w_full().child(trigger);
    if has_details {
        head = head.fill(p.bg_base);
    }
    let mut head_anchor = None;
    if open_or_closing {
        let soft = rune::Shadow {
            y: 10.0,
            blur: 20.0,
            color: p.bg_base,
            ..Default::default()
        };
        head = head.sticky_top(sticky).stuck_shadow(soft);
        (head_anchor, head) = crate::recall::track_sticky_header(hold, sticky, head);
    }
    col()
        .w_full()
        .children(head_anchor)
        .child(head)
        .children(body)
}

#[inline(never)]
pub(super) fn thought_markdown_style(p: &Pal) -> rune_kit::MarkdownStyle {
    markdown_style(p, p.muted, content_w() - 48.0)
        .body_font(thought_font())
        .heading_font(1, THOUGHT)
        .heading_font(2, THOUGHT)
        .heading_font(3, THOUGHT)
        .heading_font(4, THOUGHT)
}

#[inline(never)]
pub(super) fn finish_reasoning_body(section: El, top_offset: f32, closing: bool) -> El {
    let fade_in =
        rune::Transition::asymmetric(rune::Transition::opacity(), rune::Transition::none())
            .springs(rune::SpringPair::new(
                rune::Spring::new(0.12, 0.0),
                rune::Spring::NONE,
            ));
    let section = if top_offset != 0.0 {
        section.mt(top_offset)
    } else {
        // Keep `TRIGGER_INSET` inside `body_slot`: `reasoning_body` trims the trailing line's
        // own bottom half-leading via `.mb(-trim)`, so the row's external bottom overhang stays
        // constant `TRIGGER_INSET` across Open (streaming and settled), Shutting, and Shut.
        section.pb(TRIGGER_INSET)
    };
    let section = if closing {
        section
    } else {
        section.transition(fade_in).enter_in_instant()
    };
    crate::disclosure::body_slot(section, closing)
}

#[inline(never)]
pub(super) fn apply_markdown_overrides(
    mut md: Markdown,
    wrap_overrides: Option<Rc<HashMap<String, bool>>>,
    wrap_scope: &Rc<str>,
    wrap_default: bool,
    code_index_offset: usize,
    has_session_refs: bool,
    p: &Pal,
) -> Markdown {
    if let Some(overrides) = wrap_overrides {
        let scope = Rc::clone(wrap_scope);
        let mut scoped: Vec<(&str, bool)> = overrides
            .iter()
            .filter_map(|(k, &v)| {
                k.strip_prefix(&*scope)
                    .filter(|r| r.starts_with(':'))
                    .map(|r| (r, v))
            })
            .collect();
        scoped.sort_unstable_by_key(|(k, _)| *k);
        md = md
            .code_wrap_key((wrap_default, code_index_offset, &scoped))
            .code_wrap(move |index, _| {
                overrides
                    .get(&format!("{scope}:{}", index + code_index_offset))
                    .copied()
                    .unwrap_or(wrap_default)
            });
    }
    if has_session_refs {
        let pal = *p;
        md = md.link_style(move |url| crate::session_chips::look(&pal, url));
    }
    md
}

#[inline(never)]
pub(super) fn apply_markdown_code_links(
    md: Markdown,
    p: &Pal,
    code_links: Option<CodeLinks>,
) -> Markdown {
    match code_links {
        Some(found) => md.code_link(p.v2.text_code_path, move |code| {
            found
                .contains_key(code)
                .then(|| format!("{CODE_LINK}{code}"))
        }),
        None => md,
    }
}

pub(super) struct MarkdownBaseSpec<'a> {
    pub(super) raw_src_len: usize,
    pub(super) md_src_len: usize,
    pub(super) streaming: bool,
    pub(super) animate: bool,
    pub(super) rewritten: bool,
    pub(super) stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    pub(super) edit_state: crate::table_fmt::StreamEditState,
    pub(super) split: bool,
    pub(super) scope: &'a str,
}

#[inline(never)]
pub(super) fn build_markdown_base(spec: MarkdownBaseSpec<'_>) -> Markdown {
    let verified_key = spec
        .stream_key
        .filter(|k| spec.streaming && !spec.rewritten && k.len == spec.raw_src_len)
        .and_then(|k| match spec.edit_state {
            crate::table_fmt::StreamEditState::Identity => Some(
                rune_kit::markdown::StreamSourceKey::new(k.source_id, k.epoch, spec.md_src_len),
            ),
            crate::table_fmt::StreamEditState::SettledPrefixOnly { edit_epoch } => {
                let epoch = mix_table_fmt_epoch(k.epoch, edit_epoch);
                Some(rune_kit::markdown::StreamSourceKey::new(
                    k.source_id,
                    epoch,
                    spec.md_src_len,
                ))
            }
            crate::table_fmt::StreamEditState::UnsettledOrUncached => None,
        });
    let base = verified_key.map_or_else(
        || Markdown::borrowed().streaming(spec.streaming),
        Markdown::for_stream,
    );
    let base = if !spec.split && !spec.scope.is_empty() {
        base.key(format!("{}-markdown", spec.scope))
    } else {
        base
    };
    base.streaming_motion(spec.animate)
}

#[inline(never)]
pub(super) fn finish_markdown_el(
    p: &Pal,
    mut md: Markdown,
    md_src: &str,
    animate: bool,
    fade: f32,
    tentative: Option<rune::Direction>,
    favicons_only: Option<Rc<crate::images::markdown::MdStore>>,
) -> El {
    if animate && fade > 0.0 {
        md = md.reveal(fade);
    }
    if let Some(d) = tentative {
        md = md.dir_tentative(d);
    }
    if let Some(favicons) = favicons_only {
        md = md
            .link_favicon_key(favicons.favicon_key())
            .link_favicon(move |url| favicons.favicon(url));
    }
    md.build_str(&crate::palette::kit(p), md_src)
        .selection_group(false)
}

fn skip_yaml_frontmatter(src: &str) -> &str {
    let body = src.strip_prefix('\u{feff}').unwrap_or(src);
    let Some((first_raw, rest)) = body.split_once('\n') else {
        return body;
    };
    let first = first_raw.strip_suffix('\r').unwrap_or(first_raw).trim_end_matches([' ', '\t']);
    if first != "---" {
        return body;
    }
    let mut cursor = rest;
    while !cursor.is_empty() {
        let (raw, after) = cursor.split_once('\n').unwrap_or((cursor, ""));
        let trimmed = raw.strip_suffix('\r').unwrap_or(raw).trim_end_matches([' ', '\t']);
        if trimmed == "---" || trimmed == "..." {
            return after;
        }
        cursor = after;
    }
    // No closing delimiter: scan as normal Markdown rather than swallowing the reply.
    body
}

fn is_thematic_break(rest: &str, first: u8) -> bool {
    if !matches!(first, b'*' | b'-' | b'_') {
        return false;
    }
    let mut count = 0usize;
    let only_marker = rest.bytes().all(|b| {
        if b == first {
            count += 1;
            true
        } else {
            matches!(b, b' ' | b'\t')
        }
    });
    only_marker && count >= 3
}

/// Strips a bullet (`-`/`*`/`+`) or ordered (`1.`/`1)`) list marker from `rest` (already
/// stripped of 0..=3 leading spaces), returning `(after_marker, consumed_cols)`.
fn strip_list_marker(rest: &str, first: u8) -> Option<(&str, usize)> {
    let bytes = rest.as_bytes();
    let marker_len = if matches!(first, b'*' | b'-' | b'+') {
        if is_thematic_break(rest, first) {
            return None;
        }
        1
    } else if first.is_ascii_digit() {
        let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        if !(1..=9).contains(&digits) || !bytes.get(digits).is_some_and(|&b| matches!(b, b'.' | b')')) {
            return None;
        }
        digits + 1
    } else {
        return None;
    };
    match bytes.get(marker_len) {
        None => Some(("", marker_len + 1)),
        Some(&b' ' | &b'\t') => Some((&rest[marker_len + 1..], marker_len + 1)),
        Some(_) => None,
    }
}

/// Strips up to `max_quotes` leading blockquote `>` markers (0..=3 spaces before each `>`,
/// optional single space after), returning `(remaining, stripped_count)`.
fn strip_blockquotes(mut s: &str, max_quotes: usize) -> (&str, usize) {
    let mut depth = 0;
    while depth < max_quotes {
        let indent = s.bytes().take(3).take_while(|&b| b == b' ').count();
        if s.as_bytes().get(indent) != Some(&b'>') {
            break;
        }
        s = &s[indent + 1..];
        if let Some(after) = s.strip_prefix(' ') {
            s = after;
        }
        depth += 1;
    }
    (s, depth)
}

/// Strips at least `min_col` columns of leading spaces/tabs (4-column tab stops), returning
/// `None` when `s` has fewer than `min_col` columns of indentation.
fn strip_indent_cols(s: &str, min_col: usize) -> Option<&str> {
    if min_col == 0 {
        return Some(s);
    }
    let mut col = 0usize;
    for (idx, b) in s.bytes().enumerate() {
        if col >= min_col {
            return Some(&s[idx..]);
        }
        match b {
            b' ' => col += 1,
            b'\t' => col += 4 - (col % 4),
            _ => return None,
        }
    }
    (col >= min_col).then_some("")
}

/// Strips nested blockquote (`>`) and list-item markers from `line`, returning
/// `(remaining, quote_depth, list_col, had_list)` where `list_col` is the content-column offset
/// of the innermost list marker stripped after the last `>`.
fn strip_containers(mut s: &str) -> (&str, usize, usize, bool) {
    let mut quote_depth = 0usize;
    let mut list_col = 0usize;
    let mut had_list = false;
    loop {
        let indent = s.bytes().take(3).take_while(|&b| b == b' ').count();
        let rest = &s[indent..];
        let Some(&first) = rest.as_bytes().first() else {
            return (rest, quote_depth, list_col, had_list);
        };
        if first == b'>' {
            s = &rest[1..];
            if let Some(after) = s.strip_prefix(' ') {
                s = after;
            }
            quote_depth += 1;
            list_col = 0;
            continue;
        }
        if let Some((after, consumed)) = strip_list_marker(rest, first) {
            s = after;
            list_col += indent + consumed;
            had_list = true;
            continue;
        }
        return (s, quote_depth, list_col, had_list);
    }
}

#[derive(Clone, Copy)]
struct OpenFence {
    ch: u8,
    len: usize,
    quote_depth: usize,
    list_col: usize,
}

/// Returns the `Markdown::heading_level_offset` (`0..=2`) that maps the shallowest ATX or
/// Setext heading in `src` to `h3` (under the session `h1` and turn `h2`), avoiding `h2 -> h4` skips
/// when a reply starts at `##`. Scans ATX headings nested inside blockquotes and list items while
/// skipping YAML frontmatter, fenced (```` ``` ```` / `~~~`, including inside blockquotes/lists), and
/// indented code blocks; returns `0` when `src` has no headings or already starts at `h3` or deeper.
pub(crate) fn reply_heading_offset(src: &str) -> u8 {
    if !src.as_bytes().iter().any(|&b| matches!(b, b'#' | b'=' | b'-')) {
        return 0;
    }
    let body = skip_yaml_frontmatter(src);
    let mut min_level = u8::MAX;
    let mut fence: Option<OpenFence> = None;
    let mut prev_para_quote: Option<usize> = None;
    for raw in body.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(open) = fence {
            let (after_q, qd) = strip_blockquotes(line, open.quote_depth);
            let blank = after_q.bytes().all(|b| matches!(b, b' ' | b'\t'));
            if qd < open.quote_depth {
                fence = None;
            } else if blank {
                prev_para_quote = None;
                continue;
            } else if let Some(after_list) = strip_indent_cols(after_q, open.list_col) {
                let indent = after_list.bytes().take(3).take_while(|&b| b == b' ').count();
                let rest = &after_list[indent..];
                if rest.as_bytes().first() == Some(&open.ch) {
                    let run = rest.bytes().take_while(|&b| b == open.ch).count();
                    if run >= open.len && rest[run..].bytes().all(|b| matches!(b, b' ' | b'\t')) {
                        fence = None;
                    }
                }
                prev_para_quote = None;
                continue;
            } else {
                fence = None;
            }
        }
        // Check Setext underlines before stripping list markers so a single `-` after a paragraph
        // still counts as an `h2` underline (while `- item\n---` has `prev_para_quote == None`).
        if let Some(pq) = prev_para_quote {
            let (after_q, qd) = strip_blockquotes(line, pq.saturating_add(1));
            if qd == pq {
                let ind = after_q.bytes().take(3).take_while(|&b| b == b' ').count();
                let rest = &after_q[ind..];
                if let Some(&first) = rest.as_bytes().first()
                    && matches!(first, b'=' | b'-')
                    && rest.trim_end_matches([' ', '\t']).bytes().all(|b| b == first)
                {
                    min_level = min_level.min(if first == b'=' { 1 } else { 2 });
                    if min_level == 1 {
                        return 2;
                    }
                    prev_para_quote = None;
                    continue;
                }
            }
        }
        let (inner, quote_depth, list_col, had_list) = strip_containers(line);
        let indent = inner.bytes().take(3).take_while(|&b| b == b' ').count();
        let rest = &inner[indent..];
        let Some(&first) = rest.as_bytes().first() else {
            prev_para_quote = None;
            continue;
        };
        if matches!(first, b' ' | b'\t') {
            prev_para_quote = None;
            continue;
        }
        if matches!(first, b'`' | b'~') {
            let run = rest.bytes().take_while(|&b| b == first).count();
            if run >= 3 && (first != b'`' || !rest[run..].contains('`')) {
                fence = Some(OpenFence { ch: first, len: run, quote_depth, list_col });
                prev_para_quote = None;
                continue;
            }
        }
        if first == b'#' {
            let run = rest.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&run)
                && rest.as_bytes().get(run).is_none_or(|&b| matches!(b, b' ' | b'\t'))
            {
                min_level = min_level.min(run as u8);
                if min_level == 1 {
                    return 2;
                }
                prev_para_quote = None;
                continue;
            }
        }
        prev_para_quote = (!had_list && first != b'<' && !is_thematic_break(rest, first)).then_some(quote_depth);
    }
    if min_level == u8::MAX { 0 } else { 3u8.saturating_sub(min_level) }
}
