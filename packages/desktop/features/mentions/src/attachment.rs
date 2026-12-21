//! Composer `@`-mention helpers for attached prompt media (`opencode#68157`):
//! unique label assignment (`attachmentMentionLabels`), inline pill insertion with space
//! handling (`insertAttachmentMention`), open `@query` range detection, and removing the
//! mention when its attachment goes away.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use opencode_ui::palette::Pal;
use rune::{El, SurfaceFit, TextEdit, el, icon};

/// One prompt attachment surfaced by the host for `@` mention suggestions (`opencode#68157`).
#[derive(Clone)]
pub struct AttachedItem {
    /// Stable attachment key (`inline_attachment_key` or `path_attachment_key`).
    pub id: String,
    pub filename: String,
    /// Optional path shown muted beside the label when it differs from the mention label.
    pub detail: String,
    pub mime: String,
    /// Decoded image thumbnail for image attachments, when ready.
    pub preview: Option<rune::Pixels>,
}

/// Assigns each attachment `(id, filename)` a unique mention label, preserving labels already used
/// by existing `attachment:<id>` pills in `edit` and suffixing duplicates before the extension
/// (`attachmentMentionLabels`, `packages/app/src/composer/prompt-parts.ts`, `opencode#68157`).
pub fn attachment_mention_labels(
    attachments: &[(String, String)],
    edit: &TextEdit,
) -> HashMap<String, String> {
    let mut locked: HashMap<String, String> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut taken: HashSet<String> = attachments.iter().map(|(_, f)| f.clone()).collect();
    for (range, id) in edit.pills() {
        let Some(att_id) = id.strip_prefix("attachment:") else { continue };
        let Some(raw) = edit.text.get(range) else { continue };
        let name = raw.strip_prefix('@').unwrap_or(raw);
        if name.is_empty() {
            continue;
        }
        locked.entry(att_id.to_owned()).or_insert_with(|| name.to_owned());
        seen.insert(name.to_owned());
        taken.insert(name.to_owned());
    }
    let mut result = HashMap::with_capacity(attachments.len());
    for (id, filename) in attachments {
        if let Some(existing) = locked.get(id) {
            result.insert(id.clone(), existing.clone());
            continue;
        }
        if !seen.contains(filename) {
            seen.insert(filename.clone());
            result.insert(id.clone(), filename.clone());
            continue;
        }
        let (stem, ext) = match filename.rfind('.') {
            Some(dot) if dot > 0 => (&filename[..dot], &filename[dot..]),
            _ => (filename.as_str(), ""),
        };
        let mut suffix = 2usize;
        let label = loop {
            let candidate = format!("{stem}-{suffix}{ext}");
            if !taken.contains(&candidate) {
                break candidate;
            }
            suffix += 1;
        };
        taken.insert(label.clone());
        seen.insert(label.clone());
        result.insert(id.clone(), label);
    }
    result
}

/// Returns the byte range of an open `@query` immediately before `caret`, when `edit.text`
/// matches `@{query}` (`activeMentionRange`, `interaction.ts`, `opencode#68157`).
pub fn active_mention_range(edit: &TextEdit, query: &str) -> Option<Range<usize>> {
    let caret = edit.focus.min(edit.text.len());
    // `@` is one byte, so `@{query}` ends at `caret` only when it starts `query.len() + 1` bytes
    // before it; compare in place instead of formatting a needle on every keystroke.
    let start = caret.checked_sub(query.len() + 1)?;
    (edit.text.get(start..caret)?.strip_prefix('@') == Some(query)).then_some(start..caret)
}

/// Inserts an inline `@<label>` pill for attachment `attachment_id` at `replace_range` (or the
/// current caret/selection), adding leading/trailing spaces only when needed and stepping past an
/// existing space/tab without crossing a newline (`insertAttachmentMention`, `prompt-parts.ts`,
/// `opencode#68157`).
pub fn insert_attachment_mention(
    edit: &mut TextEdit,
    attachment_id: &str,
    label: &str,
    replace_range: Option<Range<usize>>,
) {
    let (start, end) = match replace_range {
        Some(r) => (r.start.min(edit.text.len()), r.end.min(edit.text.len())),
        None => {
            let (a, b) = edit.range();
            (a.min(edit.text.len()), b.min(edit.text.len()))
        }
    };
    let before_char = edit.text.get(..start).and_then(|s| s.chars().next_back());
    let after_char = edit.text.get(end..).and_then(|s| s.chars().next());
    let leading_space = before_char.is_some_and(|c| !c.is_whitespace());
    let trailing_space = after_char.is_none_or(|c| !c.is_whitespace());
    let step_existing_space = !trailing_space && matches!(after_char, Some(' ' | '\t'));
    let pill_id = ["attachment:", attachment_id].concat();
    let content = ["@", label].concat();
    edit.undo_group(|e| {
        if leading_space {
            e.set_selection(start, end);
            e.insert(" ");
            let at = e.focus;
            e.replace_with_pill(at..at, pill_id, &content);
        } else {
            e.replace_with_pill(start..end, pill_id, &content);
        }
        if trailing_space {
            e.insert(" ");
        } else if step_existing_space {
            let next = (e.focus + 1).min(e.text.len());
            if e.text.is_char_boundary(next) {
                e.set_selection(next, next);
            }
        }
    });
}

/// Removes the attachment's pills together with one adjacent space, so `@file.png` in
/// `"see @file.png and more"` does not leave a double space behind (`#74181`, improved: the
/// previous version sliced the text around the caret and could panic on a non-boundary).
///
/// The caret is shifted by exactly the bytes removed before it. The whole removal is one undo
/// group, so a single Ctrl-Z restores the pill; rune drops the pill marks itself when the
/// range is cut, so no manual mark list edit is needed.
pub fn remove_attachment_pills(edit: &mut TextEdit, attachment_id: &str) {
    let target = ["attachment:", attachment_id].concat();
    let ranges: Vec<Range<usize>> = edit
        .pills()
        .filter_map(|(r, id)| (id == target).then_some(r))
        .collect();
    if ranges.is_empty() {
        return;
    }
    let (anchor, focus) = (edit.anchor, edit.focus);
    let mut deleted: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    edit.undo_group(|e| {
        for range in ranges.into_iter().rev() {
            let mut start = range.start;
            let mut end = range.end;
            if e.text[end..].starts_with(' ') {
                end += 1;
            } else if start > 0 && e.text[..start].ends_with(' ') {
                start -= 1;
            }
            e.set_selection(start, end);
            e.insert("");
            deleted.push(start..end);
        }
    });
    let shift = |pos: usize| {
        let mut new_pos = pos;
        for range in &deleted {
            if range.end <= pos {
                new_pos -= range.end - range.start;
            } else if range.start < pos {
                new_pos -= pos - range.start;
            }
        }
        new_pos
    };
    edit.set_selection(shift(anchor), shift(focus));
}

/// `outline-photo` fallback icon for image attachment suggestions before thumbnail decode lands.
static OUTLINE_PHOTO: rune::Icon = rune::Icon {
    name: "outline-photo",
    view: 14.0,
    body: r#"<path d="M11.6666 11.6666L8.16663 8.16663L6.99997 9.33332L4.66663 6.99998L2.1583 9.50832M2.04163 2.04165H11.9583V11.9583H2.04163V2.04165ZM9.33332 5.24998C9.33332 5.81377 8.87629 6.27081 8.31244 6.27081C7.74866 6.27081 7.29163 5.81377 7.29163 5.24998C7.29163 4.68619 7.74866 4.22915 8.31244 4.22915C8.87629 4.22915 9.33332 4.68619 9.33332 5.24998Z" stroke="currentColor" stroke-linecap="square"/>"#,
};

/// Leading 16×16 thumbnail or file/photo icon for an attachment mention row (`editor.tsx:1916-1943`).
pub(crate) fn row_icon(p: &Pal, att: Option<&AttachedItem>, fallback_label: &str) -> El {
    if let Some(att) = att {
        if let Some(px) = &att.preview {
            return el().size(16.0, 16.0).radius(3.0).pixels_fit(px, SurfaceFit::Fill);
        }
        if att.mime == opencode_kit::prompt::DIRECTORY_MIME {
            return icon(rune_theme_opencode::file_icons::folder(&att.filename, false), 16.0).color(p.text);
        }
        if att.mime.starts_with("image/") {
            return icon(&OUTLINE_PHOTO, 14.0).color(p.muted);
        }
        return icon(rune_theme_opencode::file_icons::file(&att.filename), 16.0).color(p.text);
    }
    icon(rune_theme_opencode::file_icons::file(fallback_label), 16.0).color(p.text)
}
