//! Reply Markdown and Find share Rune's input edits so highlights refer to the original bytes.

use std::ops::Range;

use rune_kit::markdown::{self, Case, Dialect, InputEdit, InputTransform};
use rune_markdown::{Event, LinkType, Options, Tag, TagEnd};
use rustc_hash::FxHashSet;

/// Keep ranges like `1~5` and `1~2` from striking out the prose between them.
pub fn transform(src: &str) -> Option<InputTransform> {
    // Leave verified streaming enabled unless there are two possible single delimiters.
    src.match_indices('~')
        .filter(|&(i, _)| {
            let before = &src[..i];
            (!before.ends_with('~') || before.ends_with("\\~")) && !src[i + 1..].starts_with('~')
        })
        .nth(1)?;
    Some(InputTransform::new(|slice| {
        let mut edits = Vec::new();
        // Rune Kit masks bracket-delimited TeX before parsing. Its source map tells us
        // which apparent strike delimiters already render literally in an equation.
        let visible: FxHashSet<_> = if slice.contains("\\(") || slice.contains("\\[") {
            markdown::find_with(slice, "~", Case::Sensitive, super::REPLY_DIALECT)
                .into_iter()
                .flatten()
                .map(|r| r.start)
                .collect()
        } else {
            FxHashSet::default()
        };
        // Rune gives each strike's full source range, excluding code and link destinations.
        let options = Options::ENABLE_MATH | Options::NO_TABLE_CELL_PADDING;
        let mut marker = None;
        let mut code_end = 0;
        for (event, range) in
            crate::media::parse::markdown_parser_with(slice, options).into_offset_iter()
        {
            let raw = &slice[range.clone()];
            match event {
                Event::Start(Tag::Item) => {
                    // Rune Kit needs the literal [~] at the start of an in-progress task.
                    marker = raw
                        .strip_prefix(['-', '*', '+'])
                        .map(|s| s.trim_start_matches([' ', '\t']))
                        .filter(|s| s.starts_with("[~]"))
                        .map(|s| range.end - s.len() + 1);
                }
                Event::End(TagEnd::Item) => marker = None,
                Event::Start(Tag::CodeBlock(_)) => code_end = range.end,
                // Escaping a shortcut's label must not change its reference key.
                Event::Start(
                    Tag::Link { link_type, id, .. } | Tag::Image { link_type, id, .. },
                ) if id.contains('~') => match link_type {
                    LinkType::Shortcut => {
                        edits.push(InputEdit::insert(range.end, format!("[{id}]")))
                    }
                    LinkType::Collapsed => {
                        edits.push(InputEdit::insert(range.end - 1, id.to_string()))
                    }
                    _ => {}
                },
                Event::Start(Tag::Strikethrough) if !raw.starts_with("~~") => {
                    for at in [range.start, range.end - 1] {
                        if Some(at) != marker && !visible.contains(&at) {
                            edits.push(InputEdit::insert(at, "\\"));
                        }
                    }
                }
                // An unmatched delimiter can pair with the task marker after its original
                // closer is escaped, as in `- [~] 1~5 and 2~3`.
                Event::Text(_)
                    if raw == "~"
                        && range.start >= code_end
                        && marker.is_some_and(|at| at < range.start) =>
                {
                    let prefix = &slice[..range.start];
                    let slashes = prefix.len() - prefix.trim_end_matches('\\').len();
                    if slashes.is_multiple_of(2) {
                        edits.push(InputEdit::insert(range.start, "\\"));
                    }
                }
                _ => {}
            }
        }
        edits
    }))
}

/// Find visible reply text, including Markdown segments around GenUI outlines.
pub fn find(src: &str, query: &str, case: Case, dialect: Dialect) -> Vec<Vec<Range<usize>>> {
    match transform(src) {
        Some(t) => markdown::find_with_transform(src, query, case, dialect, &t),
        None => markdown::find_with(src, query, case, dialect),
    }
}
