//! Unloaded-state entrypoints for attachments, slash commands, and suggestions on split `wasm32`.
//!
//! Attachment entrypoints delegate straight to `super::attach_split` (`composer_attachments`)
//! without loading `composer_input`. Cheap no-op paths return immediately; interactive actions
//! capture a `ComposerOrigin` (after `App::sync_history`), queue bounded replay payloads, and kick
//! off their chunk fetch.

#![deny(unsafe_code)]

use std::path::Path;

use opencode_i18n::t;
use rune::{FileHandle, Key, KeyEvent, Tx, WebFile};

use super::attach_split;
use super::lazy::{
    cancel_input_suggest, cancel_suggest, cancel_suggest_and_slash, enqueue_slash, overlay_key,
    poll_commands_for_catalog, prune_slash_if_invalid, queue_suggest, request_load,
    set_awaiting_slash, take_awaiting_slash,
};
use super::pending::{
    CatalogState, PendingSlash, PendingSuggest, can_fetch_catalog, catalog_state_for,
    detect_input_trigger, shell_mode, try_dispatch_slash,
};
use super::vtable::ComposerInputModule;
use super::ready_input_module;
use crate::App;
use crate::send::SubmitMode;
use crate::slash::{CommandRead, SlashHost, parse_slash};
use crate::suggestions::{SUGGEST, SuggestionsHost, machine};

pub(crate) fn attach_path(s: &mut App, path: &Path) { attach_split::attach_path(s, path); }

pub(crate) fn attach_handles(s: &mut App, handles: Vec<FileHandle>) { attach_split::attach_handles(s, handles); }

pub(crate) fn attach_web_files(s: &mut App, files: Vec<WebFile>) { attach_split::attach_web_files(s, files); }

pub(crate) fn upload_clipboard(s: &mut App, name: String, mime: &str, bytes: Vec<u8>) {
    attach_split::upload_clipboard(s, name, mime, bytes);
}

pub(crate) fn stage_incompatible_audio(s: &mut App) -> bool { attach_split::stage_incompatible_audio(s) }

pub(crate) fn pick_attachment(s: &mut App, tx: &mut Tx) { attach_split::pick_attachment(s, tx); }

pub(crate) fn run_slash(s: &mut App, text: &str, mode: SubmitMode, tx: &mut Tx) -> bool {
    let trimmed = text.trim();
    if !trimmed.starts_with('/') {
        return false;
    }
    cancel_suggest(s);
    let pending = PendingSlash::capture_submit(s, trimmed.to_owned(), mode);
    enqueue_slash(s, pending, tx);
    true
}

fn ensure_catalog_ready(s: &mut App, m: ComposerInputModule, tx: &mut Tx) {
    let srv = crate::servers::runtime::active(s).clone();
    let dir = s.composer_directory();
    let (needs_retry, needs_poll) = match SlashHost::slash(s).command_read(&srv, &dir) {
        CommandRead::Failed => (true, true),
        CommandRead::Pending => (false, true),
        CommandRead::Loaded(_) => (false, false),
    };
    if needs_retry {
        s.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.invalidate(&srv, Some(dir.as_str()));
    }
    if needs_poll {
        let _polled = poll_commands_for_catalog(s, m, tx);
    }
}

pub(crate) fn run_slash_ready(
    s: &mut App,
    m: ComposerInputModule,
    text: &str,
    mode: SubmitMode,
    tx: &mut Tx,
) -> bool {
    if ready_input_module(s).is_none() {
        return run_slash(s, text, mode, tx);
    }
    let trimmed = text.trim();
    if !trimmed.starts_with('/') || !can_fetch_catalog(s) {
        return (m.run_slash)(s, text, tx);
    }
    ensure_catalog_ready(s, m, tx);
    let cmd_name = parse_slash(trimmed).map(|(name, _)| name);
    match catalog_state_for(s, cmd_name) {
        CatalogState::Loaded { is_server: true } => false,
        CatalogState::Loaded { is_server: false } => (m.run_slash)(s, text, tx),
        CatalogState::Pending => {
            let pending = PendingSlash::capture_submit(s, trimmed.to_owned(), mode);
            set_awaiting_slash(s, pending);
            true
        }
        CatalogState::Failed => {
            crate::status_toast::fail(s, t!("rune.send.failed"), t!("common.requestFailed"));
            true
        }
    }
}

pub(crate) fn pick_command_ready(
    s: &mut App,
    m: ComposerInputModule,
    id: &str,
    menu: bool,
    tx: &mut Tx,
) {
    if ready_input_module(s).is_none() {
        return;
    }
    if !id.starts_with("builtin.") || !can_fetch_catalog(s) {
        (m.pick_command)(s, id, menu, tx);
        return;
    }
    let loaded = {
        let srv = crate::servers::runtime::active(s);
        let dir = s.composer_directory();
        matches!(SlashHost::slash(s).command_read(srv, &dir), CommandRead::Loaded(_))
    };
    if loaded {
        (m.pick_command)(s, id, menu, tx);
        return;
    }
    let no_arg_name = (m.slash_list)(s)
        .into_iter()
        .find(|item| item.id == id && item.builtin.is_some() && !item.args)
        .map(|item| item.name);
    let Some(name) = no_arg_name else {
        (m.pick_command)(s, id, menu, tx);
        return;
    };
    ensure_catalog_ready(s, m, tx);
    match catalog_state_for(s, Some(name.as_str())) {
        CatalogState::Loaded { is_server: false } => (m.pick_command)(s, id, menu, tx),
        CatalogState::Loaded { is_server: true } => (m.pick_command)(s, &name, menu, tx),
        CatalogState::Pending => {
            let pending = PendingSlash::capture_pick(s, id.to_owned(), name, menu);
            set_awaiting_slash(s, pending);
        }
        CatalogState::Failed => {
            crate::status_toast::fail(s, t!("rune.send.failed"), t!("common.requestFailed"));
        }
    }
}

pub(crate) fn poll_awaiting_slash(s: &mut App, m: ComposerInputModule, tx: &mut Tx) -> bool {
    if ready_input_module(s).is_none() {
        return false;
    }
    let Some(slash) = take_awaiting_slash(s) else { return false };
    let (acted, keep) = try_dispatch_slash(s, m, slash, tx);
    if let Some(remaining) = keep {
        set_awaiting_slash(s, remaining);
        return acted;
    }
    true
}

pub(crate) fn suggest_input(s: &mut App, tx: &mut Tx) {
    prune_slash_if_invalid(s);
    let closed = s
        .kernel
        .slots
        .try_untracked(&SUGGEST)
        .is_none_or(|sg| matches!(sg.state, machine::Popover::Closed));
    let Some(trigger) = detect_input_trigger(s, false) else {
        if !closed {
            request_load(s, false, Some(tx));
        } else {
            cancel_input_suggest(s);
        }
        return;
    };
    queue_suggest(s, Some(trigger), |origin| PendingSuggest::Input { origin, trigger }, tx);
}

pub(crate) fn open_commands(s: &mut App, tx: &mut Tx) {
    if !shell_mode(s, false) {
        queue_suggest(s, None, |origin| PendingSuggest::OpenCommands { origin }, tx);
    }
}

pub(crate) fn open_context(s: &mut App, tx: &mut Tx) {
    if !shell_mode(s, false) {
        queue_suggest(s, None, |origin| PendingSuggest::OpenContext { origin }, tx);
    }
}

pub(crate) fn history_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let (up, down) = (ev.key == Key::Up, ev.key == Key::Down);
    if !(up || down)
        || ev.mods.alt
        || ev.mods.ctrl
        || ev.mods.cmd
        || !s.composer.focused
        || !s.has_composer()
        || SuggestionsHost::history_key_blocked(s)
        || s.composer.anchor != s.composer.focus
        || s.composer.is_composing()
    {
        return false;
    }
    let shell = shell_mode(s, true);
    let scope = s.active_session_id().map(str::to_owned);
    let has_entries = !s.kernel.slots.get(&crate::prompt_history::PROMPTS).entries(scope.as_deref(), shell).is_empty();
    let (open, browsing) = {
        let st = &s.kernel.slots.get(&SUGGEST).state;
        (st.is_open(), matches!(st, machine::Popover::Browsing { .. }))
    };
    if ev.mods.shift {
        if !up || open || !has_entries || !s.composer.text.is_empty() {
            return false;
        }
        let event = ev.clone();
        queue_suggest(s, None, |origin| PendingSuggest::HistoryKey { origin, event: Box::new(event), popover: true }, tx);
        return true;
    }
    if open
        || (!browsing && !up)
        || !has_entries
        || !session_view::composer::history::can_step(up, s.composer.text.len(), s.composer.focus, browsing)
    {
        return false;
    }
    let event = ev.clone();
    queue_suggest(s, None, |origin| PendingSuggest::HistoryKey { origin, event: Box::new(event), popover: false }, tx);
    true
}

pub(crate) fn suggest_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        return overlay_key(s, ev, tx);
    }
    if s.kernel.slots.get(&SUGGEST).state.is_open() {
        request_load(s, false, Some(tx));
    }
    false
}

pub(crate) fn suggest_unloaded(s: &mut App, event: machine::Event<'_>, tx: &mut Tx) -> bool {
    match event {
        machine::Event::Close | machine::Event::Dismiss => {
            cancel_suggest(s);
            let is_dismiss = matches!(event, machine::Event::Dismiss);
            let should_step = s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| {
                if is_dismiss {
                    !matches!(sg.state, machine::Popover::Closed | machine::Popover::Browsing { .. })
                } else {
                    !matches!(sg.state, machine::Popover::Closed)
                }
            });
            if should_step {
                let _step = machine::step(&mut s.kernel.slots.get_mut(&SUGGEST).state, event);
            }
        }
        machine::Event::HistoryReset => {
            cancel_suggest_and_slash(s);
            if s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| !matches!(sg.state, machine::Popover::Closed)) {
                let _step = machine::step(&mut s.kernel.slots.get_mut(&SUGGEST).state, machine::Event::HistoryReset);
            }
        }
        machine::Event::DraftEdited => {
            if s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| matches!(sg.state, machine::Popover::Browsing { .. })) {
                let _step = machine::step(&mut s.kernel.slots.get_mut(&SUGGEST).state, machine::Event::DraftEdited);
            }
        }
        machine::Event::CommandsOpen { .. } => open_commands(s, tx),
        machine::Event::ContextOpen { .. } => open_context(s, tx),
        other => {
            if !machine::is_noop(&s.kernel.slots.get(&SUGGEST).state, &other) {
                request_load(s, false, Some(tx));
            }
        }
    }
    false
}

pub(crate) fn refresh_suggestions(s: &mut App, tx: &mut Tx) {
    let needs = s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| {
        sg.state.commands().is_some() || sg.state.directory().is_some() || sg.state.is_history()
    });
    if needs {
        request_load(s, false, Some(tx));
    }
}

pub(super) fn suggest_drop_unloaded(s: &mut App) {
    if s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| !matches!(sg.state, machine::Popover::Closed)) {
        let _step = machine::step(&mut s.kernel.slots.get_mut(&SUGGEST).state, machine::Event::HistoryReset);
    }
    SuggestionsHost::close_mention_search(s);
    SuggestionsHost::close_directory_search(s);
}

pub(super) fn suggest_edited_unloaded(s: &mut App) {
    if s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| matches!(sg.state, machine::Popover::Browsing { .. })) {
        let _step = machine::step(&mut s.kernel.slots.get_mut(&SUGGEST).state, machine::Event::DraftEdited);
    }
}
