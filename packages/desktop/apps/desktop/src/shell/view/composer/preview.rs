use super::*;
use crate::restore::{ParkedFile, RESTORE};
use session_view::composer::{ComposerPreview, attachments, preview};

/// Desktop's composer/model.ts:113-120, for both live and parked documents.
pub(super) fn placeholder(shell: bool, follow_up: bool) -> String {
    if shell {
        t!("prompt.placeholder.shell", example = "git status")
    } else if follow_up {
        t!("ui.promptInput.placeholder.followUp", slash = "/", at = "@")
    } else {
        t!("ui.promptInput.placeholder.normal", slash = "/", at = "@")
    }
}

/// Read the whole parked document, including compressed text and inline mentions.
/// Keep decompression out of live edits and streaming timeline rebuilds.
pub(in crate::shell::view) fn parked_composer(s: &App, p: &Pal, id: &str, session: bool) -> El {
    let restore = s.kernel.slots.untracked(&RESTORE);
    let busy = session && s.busy(id);
    let queued = session && s.inbox_for(id).is_some_and(|i| i.queued().next().is_some());
    let shell = s.kernel.slots.get(&crate::add_menu::ADD_MENU).parked().any(|(key, _)| key == id);
    let scope = format!("preview-{id}");
    let inputs = (
        super::super::shell_region_stamp(p), session_view::style::dock_w().to_bits(),
        restore.parked_drafts_version(), session, busy, queued, shell,
        session.then(|| super::super::session::session_chrome_stamp(s, id)),
        crate::plugin_host::composer_surfaces_version(s),
    );
    rune::region_with(format!("{scope}-input"), inputs, || {
        let text = restore.draft_text_owned(id).unwrap_or_default();
        let parts = restore.parked.get(id);
        let edit = parts.map_or_else(|| TextEdit::new(&text), |parts| parts.edit(&text));
        let mut files = Vec::new();
        let mut cards = Vec::new();
        if let Some(parts) = parts {
            cards.extend(parts.quotes.iter().map(|q| session_view::user_parts::comment_card(p, q, q.file().is_none() && q.note().is_none(), false, false)));
            cards.extend(parts.context.iter().map(|c| crate::add_selection::chip(p, c)));
            for file in &parts.files {
                match file {
                    ParkedFile::Loaded { attachment, .. } => files.push(attachment.clone()),
                    ParkedFile::Dehydrated(f) => cards.push(attachments::card(p, &f.name, attachments::type_label(&f.name))),
                }
            }
        }
        let paths = parts.map_or(&[][..], |parts| parts.paths.as_slice());
        let ready = !text.trim().is_empty() || (!shell && parts.is_some_and(|parts| {
            !parts.files.is_empty() || !parts.paths.is_empty() || !parts.quotes.is_empty()
        }));
        let placeholder = if text.is_empty() { placeholder(shell, busy || queued) } else { String::new() };
        let (items, trailing) = toolbar::preview(s, p, &scope, id, session, shell, busy && ready);
        let card = preview(s, p, ComposerPreview {
            scope: &scope, edit: &edit, placeholder, shell, border_underlay: session,
            busy, ready, files: &files, paths, cards, items, trailing,
        });
        let card = if session { card } else { card.max_w(880.0) };
        col().w_full().shrink().min_h(0.0).items_center().child(card)
    })
}
