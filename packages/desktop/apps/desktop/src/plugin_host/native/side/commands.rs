//! Adapt the window command registry to the displayed Side Question.
//! Only workspace and application actions may use their ordinary handlers.

use std::hash::{Hash, Hasher};

use rune::Tx;
use serde_json::json;
use opencode_pickers::{Kind, PickerHost, menu};

use super::{Mode, emit, files, find, requests, writable};
use crate::App;
use crate::slash::BuiltinSlashCommand;

/// Keep conversation creation commands in the main editor, even when the
/// server advertises a command with the same `name`.
pub(crate) fn allows_command(name: &str) -> bool {
    !name.eq_ignore_ascii_case("btw") && !name.eq_ignore_ascii_case("fork")
}

/// Check `text` before either Send or Enter can treat a pasted command as
/// ordinary prompt text. A mention of `/btw` inside a sentence is still text.
pub(super) fn allows_draft(text: &str) -> bool {
    crate::slash::parse_slash(text.trim_start()).is_none_or(|(name, _)| allows_command(name))
}

/// Include the displayed draft `key` and its available history in the native
/// list cache `hash` for `app`. Typing does not change the command catalog.
pub(crate) fn command_stamp(app: &App, key: &str, hash: &mut impl Hasher) {
    key.hash(hash);
    if let Some(pane) = find(app, key) {
        let b = &pane.binding;
        (b.mode == Mode::Ready, &b.session, b.reversed, &pane.latest, files::pending(app, key)).hash(hash);
    }
}

/// Restrict the registered `items` to actions that can run from `key` in
/// `app`. For example, changing the directory would disconnect the chat
/// from its parent's resource permissions. History depends on side rows only.
pub(crate) fn catalog(app: &App, key: &str, items: &mut Vec<BuiltinSlashCommand>) {
    let Some(pane) = find(app, key).filter(|p| writable(app, p) && p.binding.mode == Mode::Ready) else {
        items.clear();
        return;
    };
    let saved = pane.binding.session.is_some();
    let ready = !files::pending(app, key);
    items.retain(|item| match item.id {
        "model" | "agent" | "file.open" | "mcp.toggle" | "provider.connect" | "config.reload"
        | "feedback" | "terminal.toggle" | "usage.view" | "session.new" => true,
        "rename" => saved,
        "session.compact" | "session.export" => saved && !pane.binding.reversed && ready,
        _ => false,
    });
    if !ready { return; }
    for (id, available) in [
        ("session.undo", pane.latest.is_some()),
        ("session.redo", pane.binding.reversed),
    ] {
        if !available { continue; }
        let Some(entry) = app.kernel.commands.get(id) else { continue };
        let Some(name) = entry.slash else { continue };
        items.push(BuiltinSlashCommand {
            id, name: name.into(), title: entry.title_for(app).into(),
            description: entry.description_text().unwrap_or_default().into(),
            keys: Vec::new(), args: false, complete: None,
        });
    }
    if pane.latest.is_some() {
        items.push(BuiltinSlashCommand {
            id: "side.revert", name: "revert".into(), title: pane.binding.revert.clone(),
            description: pane.binding.revert.clone(), keys: Vec::new(), args: false, complete: None,
        });
    }
}

/// Dispatch selected command `id` and its `words` to the owner of `key` in
/// window `app`. The input transaction `tx` also owns any new picker or dialog.
pub(crate) fn run(app: &mut App, key: &str, id: &str, words: &str, tx: &mut Tx) {
    let Some(pane) = find(app, key).filter(|p| writable(app, p) && p.binding.mode == Mode::Ready) else { return };
    match id {
        "model" | "agent" => {
            let target = menu::Target::Embedded { scope: key.into(), selection: pane.selection.clone().into() };
            let kind = if id == "model" { Kind::Model } else { Kind::Agent };
            app.open_picker_for(target, kind, menu::Gesture::Keyboard(menu::EntryFocus::First), tx);
        }
        "session.export" => {
            if let Some(session) = &pane.binding.session {
                app.export_session_on(&crate::servers::runtime::current(), session);
            }
        }
        "file.open" | "mcp.toggle" | "provider.connect" | "config.reload" | "feedback"
        | "terminal.toggle" | "usage.view" => app.run_command(id, tx),
        _ => {
            let action = match id {
                "session.new" => "new",
                "session.undo" => "undo",
                "session.redo" => "redo",
                "side.revert" => "revert",
                "session.compact" => "compact",
                "rename" => "rename",
                _ => return,
            };
            emit(app, &pane, json!({"type":"command","action":action,"words":words}));
            requests::carry_out(app, tx);
        }
    }
}
