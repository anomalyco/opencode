//! Names shown on a single line.

use std::borrow::Cow;

/// `s` with every control character (newline, tab, CR, ...) shown as a space, so a file name
/// holding one stays on its row. Official `packages/gui-plugins/src/file/pierre-tree.tsx:97`
/// (and `list.tsx:201` `whitespace-nowrap`) gets this from CSS `white-space: nowrap`.
/// Borrows `s` when it has none.
pub fn one_line(s: &str) -> Cow<'_, str> {
    if s.chars().any(char::is_control) {
        Cow::Owned(s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect())
    } else {
        Cow::Borrowed(s)
    }
}
