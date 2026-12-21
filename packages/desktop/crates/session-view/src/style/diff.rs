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

/// Visits the first non-empty info-string word of each fenced code block in `src` in
/// `rune_kit::Markdown`'s parse order (`rune-kit-core/src/markdown/parser/tags.rs`), stopping
/// early and returning `true` when `f` returns `true`.
fn for_each_fence_lang(src: &str, mut f: impl FnMut(&str) -> bool) -> bool {
    if !src.contains("```") && !src.contains("~~~") {
        return false;
    }
    let opts = Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::NO_TABLE_CELL_PADDING
        | Options::TABLES_INTERRUPT_PARAGRAPH;
    for ev in Parser::new_ext_with_max_block_depth(src, opts, PARSER_MAX_BLOCK_DEPTH) {
        if let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) = ev {
            let word = info.split(|c: char| c.is_whitespace() || c == ',').next().unwrap_or("");
            if !word.is_empty() && f(word) {
                return true;
            }
        }
    }
    false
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
