//! Rendered Markdown selection quoting: wires Rune's `on_selection_change` and `selection_menu`
//! on the rendered Markdown scroller so selected prose offers the floating Quote toolbar and a
//! Quote item alongside built-in Copy without altering ordinary clipboard copy.

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use rune::{El, PopupItem, PopupMenu, SelectionChange, SelectionMenuContext, TextSelection, Tx};

use super::index::VirtualDoc;
use super::virtualize::format_plain_range;
use crate::{FilesHost, MarkdownSelection};

const COPY_MD_MENU_ID: &str = "md-copy-markdown";
const QUOTE_MENU_ID: &str = "md-quote";
/// Raw source byte cap for materializing a selection spanning unmounted virtualized rows.
const MAX_VIRTUAL_SOURCE_BYTES: usize = 200_000;

/// Attaches selection observation and scoped context-menu quoting to a rendered Markdown scroller.
pub(super) fn attach<H: super::MarkdownHost>(scroll: El, sid: &str, path: &str, scroll_key: &str, scope_key: String, vdoc: Option<Rc<VirtualDoc>>) -> El {
    let (sid_s, path_s, skey_s) = (sid.to_owned(), path.to_owned(), scroll_key.to_owned());
    let (sid_b, path_b, scope_b) = (sid.to_owned(), path.to_owned(), scope_key.clone());
    let (sid_p, path_p, scope_p) = (sid.to_owned(), path.to_owned(), scope_key);
    scroll
        .on_selection_change(move |s: &mut H, change: &SelectionChange, tx: &mut Tx| {
            if let Some(h) = super::as_host_mut(s) {
                handle_selection_change(h, &sid_s, &path_s, &skey_s, vdoc.as_deref(), change, tx);
            }
        })
        .selection_menu(
            move |s: &H, ctx: &SelectionMenuContext, menu: PopupMenu| {
                if ctx.text().trim().is_empty() || !selection_in_scope(ctx, &scope_b) { return menu; }
                let Some(h) = super::as_host(s) else { return menu };
                let enabled = h.can_quote_markdown_selection(&sid_b, &path_b, ctx.text());
                menu.item(PopupItem::new(COPY_MD_MENU_ID, opencode_i18n::t!("rune.message.copyMarkdown")))
                    .item(PopupItem::new(QUOTE_MENU_ID, opencode_i18n::t!("rune.message.quote")).enabled(enabled))
            },
            move |s: &mut H, id: &str, ctx: &SelectionMenuContext, tx: &mut Tx| {
                if ctx.text().trim().is_empty() || !selection_in_scope(ctx, &scope_p) { return; }
                if id == COPY_MD_MENU_ID
                    && let Some(h) = super::as_host(s)
                {
                    let copied = h
                        .files()
                        .sessions
                        .get(&sid_p)
                        .and_then(|ws| ws.docs.get(&path_p))
                        .map(|d| {
                            let body = crate::frontmatter::split(d.text()).body;
                            opencode_kit::markdown_selection::extract(body.as_ref(), ctx.text())
                        })
                        .unwrap_or_else(|| ctx.text().to_owned());
                    tx.copy(copied);
                    return;
                }
                if id == QUOTE_MENU_ID
                    && let Some(h) = super::as_host_mut(s)
                {
                    h.quote_markdown_selection(&sid_p, &path_p, ctx.text(), tx);
                }
            },
        )
}

fn selection_in_scope(ctx: &SelectionMenuContext, scope_key: &str) -> bool {
    let Some(sel) = ctx.selection() else { return false };
    let mut any = false;
    for t in sel.texts().iter().filter(|t| t.is_selected()) {
        any = true;
        if !t.path().split('/').any(|seg| seg == scope_key) { return false; }
    }
    any
}

fn collect_ident_marks(sel: &TextSelection) -> (Vec<(String, Range<usize>)>, Vec<rune::TextMark>) {
    let (mut ident, mut marks) = (Vec::new(), Vec::new());
    for t in sel.texts().iter().filter(|t| t.is_selected()) {
        ident.push((t.path().to_owned(), t.range()));
        marks.push(t.mark());
    }
    (ident, marks)
}

fn virtual_ident(vrange: &rune::VirtualDocumentCopyRange) -> Vec<(String, Range<usize>)> {
    let (s, e) = (vrange.start(), vrange.end());
    let skey = format!("{}/{}", s.row_key(), s.child_path());
    if s.row_key() == e.row_key() && s.child_path() == e.child_path() {
        vec![(skey, s.byte_offset()..e.byte_offset())]
    } else {
        vec![(skey, s.byte_offset()..usize::MAX), (format!("{}/{}", e.row_key(), e.child_path()), 0..e.byte_offset())]
    }
}

#[inline(never)]
fn handle_selection_change(host: &mut dyn FilesHost, sid: &str, path: &str, scroll_key: &str, vdoc: Option<&VirtualDoc>, change: &SelectionChange, tx: &mut Tx) {
    let vrange = change.virtual_document_selection().filter(|r| r.start() != r.end());
    let event = if let Some(sel) = change.selection() {
        if change.dragging() {
            MarkdownSelection::Dragging
        } else {
            let (mut ident, marks) = collect_ident_marks(sel);
            if let Some(vr) = vrange { ident = virtual_ident(vr); }
            MarkdownSelection::Selected { text: Cow::Borrowed(sel.text()), truncated: sel.truncated(), backward: sel.backward(), ident, marks }
        }
    } else if let Some(vr) = vrange {
        if change.dragging() {
            MarkdownSelection::Dragging
        } else {
            resolve_virtual_selection(host, sid, path, vdoc, vr, tx).unwrap_or(MarkdownSelection::Cleared)
        }
    } else {
        MarkdownSelection::Cleared
    };
    host.on_markdown_selection_change(sid, path, scroll_key, event, tx);
}

fn resolve_virtual_selection(host: &dyn FilesHost, sid: &str, path: &str, vdoc: Option<&VirtualDoc>, vrange: &rune::VirtualDocumentCopyRange, tx: &Tx) -> Option<MarkdownSelection<'static>> {
    let vdoc = vdoc?;
    let (r0, r1) = (vrange.start().row_index(), vrange.end().row_index());
    let (row0, row1) = (vdoc.rows.get(r0)?, vdoc.rows.get(r1)?);
    let pinned = tx.text_selection();
    let ident = virtual_ident(vrange);
    let marks = pinned.map(|s| s.texts().iter().filter(|t| t.is_selected()).map(rune::SelectedText::mark).collect()).unwrap_or_default();
    if (row1.src_end.saturating_sub(row0.src_start) as usize) > MAX_VIRTUAL_SOURCE_BYTES {
        return Some(MarkdownSelection::Selected { text: Cow::Borrowed(""), truncated: true, backward: vrange.backward(), ident, marks });
    }
    let pinned = pinned?;
    let text = if r0 == r1 {
        (!pinned.truncated() && !pinned.text().is_empty()).then(|| pinned.text().to_owned())?
    } else {
        let src = host.files().sessions.get(sid)?.docs.get(path).filter(|d| d.rev == vdoc.doc_rev).and_then(|d| vdoc.body_str(d.text()))?;
        let prefix = format!("mdr-{:016x}-", vdoc.pane_tag);
        let pinned_row = |target: usize| -> String {
            pinned.texts().iter()
                .filter(|t| t.is_selected() && t.path().rsplit('/').find_map(|s| s.strip_prefix(&prefix)?.parse::<usize>().ok()) == Some(target))
                .map(rune::SelectedText::text).collect::<Vec<_>>().join("\n")
        };
        let mid = if r0 + 1 < r1 { format_plain_range(src, vdoc, (r0 + 1)..r1) } else { String::new() };
        [pinned_row(r0), mid, pinned_row(r1)].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n")
    };
    (!text.trim().is_empty()).then(|| MarkdownSelection::Selected { text: Cow::Owned(text), truncated: false, backward: vrange.backward(), ident, marks })
}
