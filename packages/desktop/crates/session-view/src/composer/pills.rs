//! Copy/paste preservation for composer mention pills in Rune's plain (`!is_rich()`) editor.
//!
//! Clipboard HTML carries only an opaque per-instance tag (`oc:<tag>:<seq>:<idx>`, OS-seeded via
//! `RandomState` on native targets and `0` on `wasm32` so no allocation address is hashed into
//! clipboard HTML) rather than raw pill IDs, keeping internal identifiers, filesystem paths, and
//! heap-derived attachment keys inside the process. The cross-source trust boundary is Rune's
//! `has_own_pills()` check (clipboard revision on native, per-editor `pill_copy` match on
//! `wasm32`), not tag secrecy.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use opencode_kit::prompt::{inline_attachment_key, path_attachment_key};
use rune::{ClipboardContent, TextEdit, Tx};

use super::ComposerHost;
use super::ops::ComposerOps;

struct CopiedPills {
    seq: u64,
    plain_norm: String,
    pills: Vec<(Range<usize>, String)>,
}

static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
static COPIED: Mutex<Option<CopiedPills>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
fn instance_tag() -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    use std::sync::LazyLock;

    static TAG: LazyLock<u64> = LazyLock::new(|| RandomState::new().hash_one(0u8));
    *TAG
}

#[cfg(target_arch = "wasm32")]
fn instance_tag() -> u64 {
    0
}

fn store_copied(next: Option<CopiedPills>) {
    *COPIED.lock().unwrap_or_else(PoisonError::into_inner) = next;
}

/// Copies a plain composer selection with opaque pill-token HTML whenever it wholly covers at
/// least one pill, so Rune records its own-pills trust marker without enabling rich editing or
/// leaking raw pill IDs to the OS clipboard.
#[inline]
pub(super) fn copy<S: ComposerHost>(s: &mut S, _cut: bool, _tx: &mut Tx) -> Option<ClipboardContent> {
    copy_inner(s)
}

#[inline(never)]
fn copy_inner(s: &dyn ComposerOps) -> Option<ClipboardContent> {
    let edit = s.composer_edit();
    let (a, b) = edit.range();
    let extra = edit.has_extra_carets();
    if a >= b && !extra {
        return None;
    }
    if s.composer_shell_mode() || edit.is_rich() || edit.is_secure() || extra || a >= b {
        store_copied(None);
        return None;
    }
    let raw_pills: Vec<(Range<usize>, String)> = edit
        .pills()
        .filter(|(r, _)| a <= r.start && r.end <= b)
        .map(|(r, id)| ((r.start - a)..(r.end - a), id.to_owned()))
        .collect();
    if raw_pills.is_empty() {
        store_copied(None);
        return None;
    }
    let selected = edit.selected();
    let (plain_norm, rel_pills) = normalize_crlf_with_pills(selected, raw_pills);
    if rel_pills.is_empty() {
        store_copied(None);
        return None;
    }
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let opaque_html = build_opaque_html(&plain_norm, &rel_pills, instance_tag(), seq);
    store_copied(Some(CopiedPills { seq, plain_norm, pills: rel_pills }));
    // Keep `selected` verbatim so Rune's `OwnPills` / `pill_copy` plain-text check matches.
    Some(ClipboardContent::new(selected).with_html(opaque_html))
}

/// Restores app-owned mention pills from the matching in-process copy snapshot while pasting
/// `plain` verbatim into a plain composer as a single undo step. Returns `false` when the caller
/// should fall back to normal paste.
#[inline(never)]
pub(super) fn paste_own_pills(s: &mut dyn ComposerOps, html: &str, plain: &str) -> bool {
    if plain.is_empty() || html.is_empty() || !html.contains("data-pill=") || s.composer_shell_mode() {
        return false;
    }
    let edit = s.composer_edit();
    if edit.is_rich() || edit.is_secure() || edit.is_single_line() || edit.input_budget().is_some() {
        return false;
    }
    let clean_cow = normalize_crlf(plain);
    let clean: &str = &clean_cow;
    let (seq, pills) = {
        let guard = COPIED.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = guard.as_ref() else { return false };
        if entry.plain_norm.as_str() != clean {
            return false;
        }
        (entry.seq, entry.pills.clone())
    };
    if !matches_opaque_html(html, seq, pills.len()) {
        return false;
    }

    let mut prev_end = 0usize;
    let mut kept: Vec<(Range<usize>, String)> = Vec::with_capacity(pills.len());
    for (r, id) in pills {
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
                // Use `insert_user` so already-normalized slices (e.g. `a\r\r\n` -> `a\r\n`) are
                // not CRLF-normalized a second time by `paste`.
                edit.insert_user(&clean[at..r.start]);
            }
            edit.insert_pill(id, &clean[r.clone()]);
            at = r.end;
        }
        if at < clean.len() {
            edit.insert_user(&clean[at..]);
        }
    });
    true
}

fn has_attachment(s: &dyn ComposerOps, key: &str) -> bool {
    s.composer_attachments().iter().any(|f| inline_attachment_key(f) == key)
        || s.composer_path_attachments().iter().any(|p| path_attachment_key(&p.path) == key)
}

fn normalize_crlf(s: &str) -> Cow<'_, str> {
    if !s.contains("\r\n") {
        return Cow::Borrowed(s);
    }
    Cow::Owned(s.replace("\r\n", "\n"))
}

fn normalize_crlf_with_pills(
    selected: &str,
    pills: Vec<(Range<usize>, String)>,
) -> (String, Vec<(Range<usize>, String)>) {
    if !selected.contains("\r\n") {
        return (selected.to_owned(), pills);
    }
    let mut out = String::with_capacity(selected.len());
    let mut dropped = Vec::new();
    let mut start = 0usize;
    while let Some(rel) = selected[start..].find("\r\n") {
        let cr = start + rel;
        out.push_str(&selected[start..cr]);
        dropped.push(cr);
        out.push('\n');
        start = cr + 2;
    }
    out.push_str(&selected[start..]);
    let remap = |off: usize| off - dropped.partition_point(|&cr| cr < off);
    let mapped = pills
        .into_iter()
        .filter_map(|(r, id)| {
            let s = remap(r.start);
            let e = remap(r.end);
            (s < e).then_some((s..e, id))
        })
        .collect();
    (out, mapped)
}

fn escape_html_text(s: &str, out: &mut String) {
    let mut last = 0usize;
    for (i, b) in s.bytes().enumerate() {
        let esc = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            _ => continue,
        };
        out.push_str(&s[last..i]);
        out.push_str(esc);
        last = i + 1;
    }
    out.push_str(&s[last..]);
}

fn build_opaque_html(
    plain_norm: &str,
    pills: &[(Range<usize>, String)],
    tag: u64,
    seq: u64,
) -> String {
    let prefix = format!("<span data-pill=\"oc:{tag:x}:{seq}:");
    let mut out = String::with_capacity(plain_norm.len() + pills.len() * (prefix.len() + 12) + 16);
    let mut pi = 0usize;
    let mut line_start = 0usize;
    for line in plain_norm.split('\n') {
        let line_end = line_start + line.len();
        if line.is_empty() {
            out.push_str("<p><br></p>");
        } else {
            out.push_str("<p>");
            let mut at = line_start;
            while pi < pills.len() && pills[pi].0.start < line_end {
                let r = &pills[pi].0;
                let end = r.end.min(line_end);
                if r.start > at {
                    escape_html_text(&plain_norm[at..r.start], &mut out);
                }
                if r.start >= at && end > r.start {
                    out.push_str(&prefix);
                    out.push_str(&pi.to_string());
                    out.push_str("\">");
                    escape_html_text(&plain_norm[r.start..end], &mut out);
                    out.push_str("</span>");
                    at = end;
                }
                pi += 1;
            }
            if at < line_end {
                escape_html_text(&plain_norm[at..line_end], &mut out);
            }
            out.push_str("</p>");
        }
        line_start = line_end + 1;
    }
    out
}

fn matches_opaque_html(html: &str, seq: u64, expected_len: usize) -> bool {
    let prefix = format!("oc:{:x}:{seq}:", instance_tag());
    let frag = TextEdit::from_html(html);
    let mut count = 0usize;
    for (expected, (_, id)) in frag.pills().enumerate() {
        let Some(rest) = id.strip_prefix(prefix.as_str()) else {
            return false;
        };
        let canonical = !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
            && (rest.len() == 1 || !rest.starts_with('0'));
        if !canonical || rest.parse::<usize>().ok() != Some(expected) {
            return false;
        }
        count = expected + 1;
    }
    count == expected_len
}
