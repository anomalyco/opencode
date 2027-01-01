//! Queued-row preview and count extraction (`queuedPromptRows`, `opencode#67544`).

use opencode_kit::model::{self, InboxItem, PromptComment};

use super::super::machine::Queue;

/// Preview shown in place of missing prompt text for a queued prompt carrying quotes, plugin
/// notes, or file line comments (`QueuePreview`, `packages/app/src/session/composer/queue-machine.ts:39-41`, `opencode#67544`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Preview {
    Quote { text: String, comment: Option<String> },
    Note { label: String, icon: Option<String>, comment: Option<String> },
    File { path: String, label: String, comment: Option<String> },
}

/// A row of the strip (`QueueRow`, `queue-machine.ts:29-37`, `opencode#67544`).
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub text: String,
    pub preview: Option<Preview>,
    pub quotes: usize,
    pub file_comments: usize,
    pub files: usize,
    pub comments: usize,
    /// Where an app-sent prompt came from (`From canvas`).
    pub source: Option<String>,
    pub pending: bool,
}

impl Row {
    pub(super) fn card_target(&self, ops: Option<&Queue>) -> bool {
        self.files > 0
            && self.text.is_empty()
            && self.preview.is_none()
            && !self.pending
            && !ops.is_some_and(|q| q.editing() == Some(self.id.as_str()) || q.edit_gen(&self.id) != 0)
    }

    /// Timeline destination key when this queued row promotes to a pending/delivered steer:
    /// attachment-only rows (with zero comments of any kind, including `PromptComment::File`)
    /// mount `ui-{id}/attachments` without a `u-{id}/bubble` text bubble (`span.rs`,
    /// `delivery.rs`).
    pub fn steer_target_key(&self) -> String {
        self.timeline_ends().map_or_else(|| format!("u-{}/bubble", self.id), |ends| ends.face)
    }
}

pub(super) type QueueRow = Row;

/// Extracted display fields for one queued prompt row (`queuedPromptRows`, `opencode#67544`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowLabel {
    pub text: String,
    pub preview: Option<Preview>,
    pub quotes: usize,
    pub file_comments: usize,
    pub files: usize,
    pub comments: usize,
    pub source: Option<String>,
}

impl RowLabel {
    pub fn into_row(self, id: String, pending: bool) -> Row {
        Row {
            id,
            text: self.text,
            preview: self.preview,
            quotes: self.quotes,
            file_comments: self.file_comments,
            files: self.files,
            comments: self.comments,
            source: self.source,
            pending,
        }
    }
}

pub(super) fn collapse_ws(s: &str) -> String {
    let mut words = s.split_whitespace();
    let Some(first) = words.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(s.len());
    out.push_str(first);
    for word in words {
        out.push(' ');
        out.push_str(word);
    }
    out
}

/// What a pending steer's bubble says: its words, or its quote/comment/attachment count when it has none.
pub fn pending_label(item: &InboxItem) -> String {
    if !item.text.trim().is_empty() {
        return item.text.clone();
    }
    let files = item.files.len() + opencode_kit::mention::user_path_attachments(&item.id).len();
    let comments = model::user_comments(&item.id);
    let quotes = comments.iter().filter(|c| counts_as_quote(c)).count();
    let file_comments = comments.iter().filter(|c| matches!(c, PromptComment::File(_))).count();
    let counts = format_counts(None, quotes, file_comments, files);
    if !counts.is_empty() {
        return counts;
    }
    comments.iter().find_map(app_note).map(app_note_line).unwrap_or_default()
}

/// An MCP app's provenance or context note, which is metadata on the prompt, not a quote.
fn app_note(c: &PromptComment) -> Option<&model::NoteComment> {
    c.note().filter(|n| n.origin == "mcp-app" && n.comment.trim().is_empty())
}

fn counts_as_quote(c: &PromptComment) -> bool {
    matches!(c, PromptComment::Quote(_) | PromptComment::Note(_)) && app_note(c).is_none()
}

fn filled(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn app_note_line(n: &model::NoteComment) -> String {
    let source = filled(&n.title).unwrap_or(&n.label);
    collapse_ws(&filled(&n.subtitle).map_or_else(|| source.to_owned(), |d| format!("{source} · {d}")))
}

/// Extracts text, optional preview, remaining counts, and file attachment count for a queued prompt.
pub(crate) fn row_label(item: &InboxItem) -> RowLabel {
    let files = item.files.len() + opencode_kit::mention::user_path_attachments(&item.id).len();
    row_label_from_parts(&item.text, &model::user_comments(&item.id), files)
}

pub(crate) fn row_label_from_parts(text: &str, comments: &[PromptComment], files: usize) -> RowLabel {
    let text = collapse_ws(text);
    let quote_count = comments.iter().filter(|c| counts_as_quote(c)).count();
    let file_comment_count = comments.iter().filter(|c| matches!(c, PromptComment::File(_))).count();
    let preview = if text.is_empty() { queue_preview(comments) } else { None };
    let previews_app = matches!(preview, Some(Preview::Note { .. }))
        && comments.iter().find(|c| c.note().is_some()).and_then(app_note).is_some();
    let extra_quotes = quote_count.saturating_sub(usize::from(
        !previews_app && matches!(preview, Some(Preview::Quote { .. } | Preview::Note { .. })),
    ));
    let source = (!text.is_empty())
        .then(|| comments.iter().filter_map(app_note).find_map(|n| filled(&n.title)))
        .flatten()
        .map(collapse_ws);
    let extra_file_comments = file_comment_count.saturating_sub(usize::from(matches!(preview, Some(Preview::File { .. }))));
    RowLabel { text, preview, quotes: extra_quotes, file_comments: extra_file_comments, files, comments: comments.len(), source }
}

fn queue_preview(comments: &[PromptComment]) -> Option<Preview> {
    for c in comments {
        if let PromptComment::Quote(q) = c {
            let quoted = collapse_ws(&q.text);
            if !quoted.is_empty() {
                let comment = q.comment().map(collapse_ws).filter(|s| !s.is_empty());
                return Some(Preview::Quote { text: quoted, comment });
            }
        }
    }
    for c in comments {
        if let Some(n) = app_note(c) {
            return Some(Preview::Note { label: app_note_line(n), icon: Some("cube".to_owned()), comment: None });
        }
        if let PromptComment::Note(n) = c {
            let label = n.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or(&n.label);
            let comment = Some(collapse_ws(&n.comment)).filter(|s| !s.is_empty());
            return Some(Preview::Note { label: collapse_ws(label), icon: n.icon.clone(), comment });
        }
    }
    for c in comments {
        if let PromptComment::File(f) = c {
            let path = f.path.trim();
            let comment = Some(collapse_ws(&f.comment)).filter(|s| !s.is_empty());
            if path.is_empty() && comment.is_none() {
                continue;
            }
            let label = if path.is_empty() {
                String::new()
            } else {
                let base = path.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()).unwrap_or(path);
                let lines = f.lines_label();
                if lines.is_empty() { base.to_owned() } else { format!("{base}{lines}") }
            };
            return Some(Preview::File { path: path.to_owned(), label, comment });
        }
    }
    None
}

pub(super) fn format_counts(preview: Option<&Preview>, quotes: usize, file_comments: usize, files: usize) -> String {
    let quote_preview = matches!(preview, Some(Preview::Quote { .. } | Preview::Note { .. }));
    let file_preview = matches!(preview, Some(Preview::File { .. }));
    let quote_label = (quotes > 0).then(|| {
        if quote_preview {
            opencode_i18n::plural!("session.queue.moreQuotes", quotes)
        } else {
            opencode_i18n::plural!("session.queue.quotes", quotes)
        }
    });
    let comment_label = (file_comments > 0).then(|| {
        if file_preview {
            opencode_i18n::plural!("session.queue.moreComments", file_comments)
        } else {
            opencode_i18n::plural!("session.queue.comments", file_comments)
        }
    });
    let file_label = (files > 0).then(|| opencode_i18n::plural!("session.queue.attachments", files));
    [quote_label, comment_label, file_label].into_iter().flatten().collect::<Vec<_>>().join(", ")
}
