//! Fenced code-block language scanning and exact `diff` / `patch` dispatch for plugin
//! `AddCodeBlock` renderers.

use std::rc::Rc;

use rune::El;
use rune_kit::{DiffFrame, Markdown};
use rune_markdown::{CodeBlockKind, Event, Options, Parser, Tag};

use crate::TimelineHost;
use crate::palette::Pal;

/// Matches `rune-kit-core/src/markdown/parser.rs`'s `PARSER_MAX_BLOCK_DEPTH`.
const PARSER_MAX_BLOCK_DEPTH: usize = 1024;

/// Zero-allocation CommonMark container+fence scan reusing `super::heading`'s exact matchers.
/// Returns `Ok(matched)` when every block boundary is unambiguous, or `Err(emitted)` to resume
/// via `rune_markdown::Parser` after skipping the `emitted` fence words already visited.
fn scan_fence_langs(src: &str, f: &mut impl FnMut(&str) -> bool) -> Result<bool, usize> {
    use super::heading::{
        LineCur, ScanContainer, ScanLeaf, Scanner, is_fence_close, is_table_delim_like,
        is_thematic_break, match_atx_heading, match_blockquote, match_fence_open,
        match_list_marker, match_setext_level, next_line, trim_end_ws,
    };
    let bytes = src.as_bytes();
    let mut st = Scanner::new();
    let mut pos = 0usize;
    let mut emitted = 0usize;

    'lines: while let Some((line_start, line_end, next_pos)) = next_line(bytes, pos) {
        pos = next_pos;
        let mut cur = LineCur::new(line_start, line_end);
        let mut matched = 0usize;
        while matched < st.depth {
            match st.containers[matched] {
                ScanContainer::Quote => {
                    let Some(next) = match_blockquote(bytes, cur) else { break };
                    cur = next;
                    matched += 1;
                }
                ScanContainer::Item { padding, has_child } => {
                    if cur.is_blank(bytes) {
                        if !has_child { break; }
                        matched += 1;
                    } else if cur.indent(bytes) >= padding {
                        cur.skip_spaces_up_to(bytes, padding);
                        matched += 1;
                    } else {
                        break;
                    }
                }
            }
        }
        let mut all_matched = matched == st.depth;
        if let ScanLeaf::Fence { ch, len } = st.leaf {
            if all_matched {
                if cur.indent(bytes) <= 3 {
                    let mut c = cur;
                    c.skip_all_spaces(bytes);
                    if is_fence_close(&bytes[c.pos..c.end], ch, len) {
                        st.leaf = ScanLeaf::Empty;
                    }
                }
                continue 'lines;
            }
            st.depth = matched;
            all_matched = true;
            st.leaf = ScanLeaf::Empty;
        }

        let mut maybe_lazy = !all_matched && matches!(st.leaf, ScanLeaf::Para { .. });
        let mut opened_new = false;
        while !cur.is_blank(bytes) {
            let in_para = matches!(st.leaf, ScanLeaf::Para { .. });
            let in_table = matches!(st.leaf, ScanLeaf::MaybeTable);
            if cur.indent(bytes) >= 4 {
                if !in_para && !in_table && !maybe_lazy {
                    st.reset_leaf(matched, ScanLeaf::Empty);
                    continue 'lines;
                }
                break;
            }
            if let Some(next) = match_blockquote(bytes, cur) {
                if !st.push_container(matched, ScanContainer::Quote) { return Err(emitted); }
                matched = st.depth;
                all_matched = true;
                maybe_lazy = false;
                opened_new = true;
                cur = next;
                continue;
            }
            let mut trimmed_c = cur;
            trimmed_c.skip_all_spaces(bytes);
            let rest = &bytes[trimmed_c.pos..trimmed_c.end];
            if match_atx_heading(src, trimmed_c.pos, trimmed_c.end).is_some() {
                st.reset_leaf(matched, ScanLeaf::Empty);
                continue 'lines;
            }
            if let Some((ch, len)) = match_fence_open(rest) {
                let info = src[trimmed_c.pos + len..trimmed_c.end].trim_matches([' ', '\t']);
                let word = info.split(|c: char| c.is_whitespace() || c == ',').next().unwrap_or("");
                if memchr::memchr3(b'\\', b'&', 0, word.as_bytes()).is_some() { return Err(emitted); }
                st.reset_leaf(matched, ScanLeaf::Fence { ch, len });
                if !word.is_empty() {
                    emitted += 1;
                    if f(word) { return Ok(true); }
                }
                continue 'lines;
            }
            if rest.first() == Some(&b'<') { return Err(emitted); }
            if all_matched && match_setext_level(rest).is_some() {
                match st.leaf {
                    ScanLeaf::Para { maybe_refdef, .. } => {
                        if maybe_refdef { return Err(emitted); }
                        st.leaf = ScanLeaf::Empty;
                        continue 'lines;
                    }
                    ScanLeaf::MaybeTable if is_thematic_break(rest) => {
                        st.leaf = ScanLeaf::Empty;
                        continue 'lines;
                    }
                    ScanLeaf::MaybeTable => return Err(emitted),
                    _ => {}
                }
            }
            if all_matched && (in_para || in_table) && is_table_delim_like(trim_end_ws(rest)) {
                // Under `TABLES_INTERRUPT_PARAGRAPH`, a rejected table delimiter leaves `Paragraph`
                // open, so a subsequent delimiter-like line (e.g. `- | -` after `a\n---|---`) can
                // upgrade to a table instead of opening a list item. Bail before emitting fences.
                let maybe_refdef = matches!(st.leaf, ScanLeaf::Para { maybe_refdef: true, .. });
                if maybe_refdef || in_table || match_list_marker(bytes, cur).is_some() { return Err(emitted); }
                st.leaf = ScanLeaf::MaybeTable;
                continue 'lines;
            }
            if is_thematic_break(rest) {
                st.reset_leaf(matched, ScanLeaf::Empty);
                continue 'lines;
            }
            if let Some(m) = match_list_marker(bytes, cur) {
                let is_list = matched < st.depth && matches!(st.containers[matched], ScanContainer::Item { .. });
                if !m.can_interrupt_para && !is_list {
                    if in_table { return Err(emitted); }
                    if in_para { break; }
                }
                if !st.push_container(matched, ScanContainer::Item { padding: m.padding, has_child: false }) {
                    return Err(emitted);
                }
                matched = st.depth;
                all_matched = true;
                maybe_lazy = false;
                opened_new = true;
                cur = m.next;
                continue;
            }
            break;
        }
        if cur.is_blank(bytes) {
            st.depth = matched;
            st.leaf = ScanLeaf::Empty;
            continue 'lines;
        }
        let continue_leaf = !opened_new
            && (maybe_lazy || (all_matched && matches!(st.leaf, ScanLeaf::Para { .. } | ScanLeaf::MaybeTable)));
        if continue_leaf { continue 'lines; }
        if !opened_new && !all_matched && matches!(st.leaf, ScanLeaf::MaybeTable) { return Err(emitted); }
        cur.skip_all_spaces(bytes);
        st.reset_leaf(matched, ScanLeaf::Para { maybe_refdef: bytes[cur.pos] == b'[', maybe_empty: false });
    }
    Ok(false)
}

fn parse_fence_langs(src: &str, mut skip: usize, mut f: impl FnMut(&str) -> bool) -> bool {
    let opts = Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::NO_TABLE_CELL_PADDING
        | Options::TABLES_INTERRUPT_PARAGRAPH;
    for ev in Parser::new_ext_with_max_block_depth(src, opts, PARSER_MAX_BLOCK_DEPTH) {
        if let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) = ev {
            let word = info.split(|c: char| c.is_whitespace() || c == ',').next().unwrap_or("");
            if !word.is_empty() {
                if skip > 0 { skip -= 1; } else if f(word) { return true; }
            }
        }
    }
    false
}

/// Visits the first non-empty info-string word of each fenced code block in `src` in
/// `rune_kit::Markdown`'s parse order (`rune-kit-core/src/markdown/parser/tags.rs`), stopping
/// early and returning `true` when `f` returns `true`.
fn for_each_fence_lang(src: &str, mut f: impl FnMut(&str) -> bool) -> bool {
    if !src.contains("```") && !src.contains("~~~") {
        return false;
    }
    match scan_fence_langs(src, &mut f) {
        Ok(matched) => matched,
        Err(skip) => parse_fence_langs(src, skip, f),
    }
}

/// Whether `src` contains a fenced code block whose language matches any listed or deferred
/// non-`"rune-ui"` `AddCodeBlock` plugin (never wakes dormant plugins).
#[inline]
pub(crate) fn may_have_matching_code_block<S: TimelineHost>(src: &str) -> bool {
    for_each_fence_lang(src, S::may_match_markdown_code_block)
}

fn fence_langs(src: &str) -> Rc<[&'static str]> {
    let mut out = Vec::new();
    for_each_fence_lang(src, |word| {
        if word.eq_ignore_ascii_case("diff") {
            out.push("diff");
        } else if word.eq_ignore_ascii_case("patch") {
            out.push("patch");
        }
        false
    });
    Rc::from(out)
}

/// Attaches `Markdown::diff_frame` only when `src` contains at least one `diff` or `patch` fence,
/// preserving fast block memoization on messages without diff fences.
#[inline]
pub(super) fn attach<S: TimelineHost>(
    md: Markdown, pal: Pal, scope: Rc<str>, diff_index_offset: usize, streaming: bool, src: &str,
) -> Markdown {
    let langs = fence_langs(src);
    if langs.is_empty() {
        return md;
    }
    md.diff_frame(move |card, d| card_el::<S>(&pal, card, d, &scope, diff_index_offset, streaming, &langs))
}

#[inline]
fn card_el<S: TimelineHost>(
    p: &Pal, card: El, d: &DiffFrame<'_>, scope: &str,
    diff_index_offset: usize, streaming: bool, langs: &[&'static str],
) -> El {
    let Some(&lang) = langs.get(d.index) else { return card };
    let key = format!("diff:{scope}:{}", diff_index_offset + d.index);
    S::markdown_code_block(p, lang, &key, d.source, streaming).unwrap_or(card)
}
