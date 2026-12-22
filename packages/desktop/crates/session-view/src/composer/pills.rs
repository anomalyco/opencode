//! Copy/paste preservation for composer mention pills in Rune's plain (`!is_rich()`) editor.

use std::borrow::Cow;
use std::ops::Range;

use opencode_kit::prompt::{inline_attachment_key, path_attachment_key};
use rune::{ClipboardContent, TextEdit, Tx};

use super::ComposerHost;
use super::ops::ComposerOps;

/// Copies a plain composer selection with HTML whenever it wholly covers at least one pill, so
/// Rune records its own-pills trust marker on native and `wasm32` without enabling rich editing.
#[inline]
pub(super) fn copy<S: ComposerHost>(s: &mut S, _cut: bool, _tx: &mut Tx) -> Option<ClipboardContent> {
    copy_inner(s)
}

#[inline(never)]
fn copy_inner(s: &dyn ComposerOps) -> Option<ClipboardContent> {
    if s.composer_shell_mode() {
        return None;
    }
    let edit = s.composer_edit();
    if edit.is_rich() || edit.is_secure() || edit.has_extra_carets() {
        return None;
    }
    let (a, b) = edit.range();
    if a >= b || !edit.pills().any(|(r, _)| a <= r.start && r.end <= b) {
        return None;
    }
    let html = edit.selected_html();
    if !html.contains("<span data-pill=") {
        return None;
    }
    Some(ClipboardContent::new(edit.selected()).with_html(html))
}

/// Restores app-owned mention pills from `html` while pasting `plain` verbatim (preserving spaces,
/// tabs, and indentation) into a plain composer as a single undo step. Returns `false` when the
/// caller should fall back to normal paste.
#[inline(never)]
pub(super) fn paste_own_pills(s: &mut dyn ComposerOps, html: &str, plain: &str) -> bool {
    if plain.is_empty()
        || html.is_empty()
        || s.composer_shell_mode()
        || s.composer_edit().is_rich()
        || s.composer_edit().is_secure()
    {
        return false;
    }
    let frag = TextEdit::from_html(html);
    let frag_pills: Vec<(Range<usize>, &str)> = frag.pills().collect();
    if frag_pills.is_empty() {
        return false;
    }
    let clean_cow = normalize_newlines(plain);
    let clean: &str = &clean_cow;
    let aligned = if frag.text.as_str() == clean {
        frag_pills
    } else {
        let Some(mapped) = align_pills(frag.text.as_str(), &frag_pills, clean) else {
            return false;
        };
        mapped
    };

    let mut prev_end = 0usize;
    let mut kept: Vec<(Range<usize>, &str)> = Vec::with_capacity(aligned.len());
    for (r, id) in aligned {
        if r.start < prev_end
            || r.start >= r.end
            || r.end > clean.len()
            || !clean.is_char_boundary(r.start)
            || !clean.is_char_boundary(r.end)
        {
            return false;
        }
        prev_end = r.end;
        if id.strip_prefix("attachment:").is_none_or(|key| has_attachment(s, key)) {
            kept.push((r, id));
        }
    }
    if kept.is_empty() {
        return false;
    }

    let edit = s.composer_edit_mut();
    edit.undo_group(|edit| {
        edit.clear_extra_carets();
        let mut at = 0usize;
        for (r, id) in kept {
            if r.start > at {
                edit.paste(&clean[at..r.start]);
            }
            edit.insert_pill(id, &clean[r.clone()]);
            at = r.end;
        }
        if at < clean.len() {
            edit.paste(&clean[at..]);
        }
    });
    true
}

fn has_attachment(s: &dyn ComposerOps, key: &str) -> bool {
    s.composer_attachments().iter().any(|f| inline_attachment_key(f) == key)
        || s.composer_path_attachments().iter().any(|p| path_attachment_key(&p.path) == key)
}

fn normalize_newlines(s: &str) -> Cow<'_, str> {
    if !s.contains('\r') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// Matches `rune_edit`'s HTML parser whitespace collapsing: every whitespace char except NBSP.
fn is_html_ws(ch: char) -> bool {
    ch.is_whitespace() && ch != '\u{00a0}'
}

fn skip_ws_and_ctrl(s: &str, mut i: usize) -> (usize, bool) {
    let mut saw_ws = false;
    while let Some(ch) = s[i..].chars().next() {
        if is_html_ws(ch) {
            saw_ws = true;
        } else if !ch.is_control() {
            break;
        }
        i += ch.len_utf8();
    }
    (i, saw_ws)
}

fn skip_ctrl(s: &str, mut i: usize) -> usize {
    while let Some(ch) = s[i..].chars().next() {
        if !ch.is_control() || is_html_ws(ch) {
            break;
        }
        i += ch.len_utf8();
    }
    i
}

fn line_spans(s: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for line in s.split('\n') {
        out.push((start, line));
        start += line.len() + 1;
    }
    out
}

fn align_pills<'a>(
    frag: &str,
    pills: &[(Range<usize>, &'a str)],
    clean: &str,
) -> Option<Vec<(Range<usize>, &'a str)>> {
    let frag_lines = line_spans(frag);
    let clean_lines = line_spans(clean);
    let n = frag_lines.len();
    let extra = clean_lines.len().checked_sub(n)?;
    let lead_empty = clean_lines.first().is_some_and(|&(_, l)| l.is_empty());
    let trail_empty = clean_lines.last().is_some_and(|&(_, l)| l.is_empty());
    match extra {
        0 => try_align_lines(&frag_lines, &clean_lines, pills),
        1 => {
            if trail_empty
                && let Some(out) = try_align_lines(&frag_lines, &clean_lines[..n], pills)
            {
                return Some(out);
            }
            if lead_empty {
                return try_align_lines(&frag_lines, &clean_lines[1..], pills);
            }
            None
        }
        2 if lead_empty && trail_empty => {
            try_align_lines(&frag_lines, &clean_lines[1..1 + n], pills)
        }
        _ => None,
    }
}

fn try_align_lines<'a>(
    frag_lines: &[(usize, &str)],
    clean_lines: &[(usize, &str)],
    pills: &[(Range<usize>, &'a str)],
) -> Option<Vec<(Range<usize>, &'a str)>> {
    let mut out = Vec::with_capacity(pills.len());
    let mut pi = 0usize;
    for (&(f_off, f_line), &(c_off, c_line)) in frag_lines.iter().zip(clean_lines.iter()) {
        let f_end = f_off + f_line.len();
        let start_pi = pi;
        while pi < pills.len() && pills[pi].0.end <= f_end {
            if pills[pi].0.start < f_off {
                return None;
            }
            pi += 1;
        }
        if !align_line(f_off, f_line, c_off, c_line, &pills[start_pi..pi], &mut out) {
            return None;
        }
    }
    (pi == pills.len()).then_some(out)
}

fn align_line<'a>(
    f_off: usize,
    f_line: &str,
    c_off: usize,
    c_line: &str,
    line_pills: &[(Range<usize>, &'a str)],
    out: &mut Vec<(Range<usize>, &'a str)>,
) -> bool {
    let mut c_idx = skip_ws_and_ctrl(c_line, 0).0;
    let mut cur = 0usize;
    let mut open: Option<usize> = None;

    for (f_idx, f_ch) in f_line.char_indices() {
        if let Some(start) = open {
            let p_end = line_pills[cur].0.end - f_off;
            if f_idx > p_end {
                return false;
            }
            if f_idx == p_end {
                if start >= c_idx {
                    return false;
                }
                out.push((c_off + start..c_off + c_idx, line_pills[cur].1));
                open = None;
                cur += 1;
            }
        }
        let ws = is_html_ws(f_ch);
        if !ws {
            c_idx = skip_ctrl(c_line, c_idx);
        }
        if open.is_none() && cur < line_pills.len() {
            let p_start = line_pills[cur].0.start - f_off;
            if f_idx > p_start {
                return false;
            }
            if f_idx == p_start {
                open = Some(c_idx);
            }
        }
        if ws {
            let (next, saw_ws) = skip_ws_and_ctrl(c_line, c_idx);
            if !saw_ws {
                return false;
            }
            c_idx = next;
        } else {
            let Some(c_ch) = c_line[c_idx..].chars().next() else {
                return false;
            };
            if c_ch != f_ch {
                return false;
            }
            c_idx += c_ch.len_utf8();
        }
    }

    if let Some(start) = open {
        let p_end = line_pills[cur].0.end - f_off;
        if f_line.len() != p_end || start >= c_idx {
            return false;
        }
        out.push((c_off + start..c_off + c_idx, line_pills[cur].1));
        cur += 1;
    }
    cur == line_pills.len() && skip_ws_and_ctrl(c_line, c_idx).0 == c_line.len()
}
