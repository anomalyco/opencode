//! Opening, closing and picking in the command/file/session palette: the mode toggles, the
//! search field's keys, and the thin non-generic row callbacks `view.rs` binds.

use opencode_kit::servers::ServerKey;
use opencode_search::file_rank::parse_path_and_line;
use opencode_ui::keymap::Bind;
use rune::{Key, KeyEvent, Phase, PointerEvent, TextEdit, Tx};

use crate::{
    Action, OVERLAY_ID, RESTORE_TIMEOUT, Restore, SwitcherHost, SwitcherMode, SwitcherPhase, active, entries, move_for, order, quick_open, restore_replied, servers, shown,
    step_list_nav, title_of,
};

/// Opens the switcher in [`SwitcherMode::All`] without an explicit transaction.
pub fn open(host: &mut dyn SwitcherHost) {
    open_mode(host, SwitcherMode::All, None);
}

/// Opens the switcher in `mode`, capturing the currently focused element from `tx` for overlay return focus.
pub fn open_with_tx(host: &mut dyn SwitcherHost, mode: SwitcherMode, tx: &mut Tx) {
    open_mode(host, mode, tx.focused().map(str::to_owned));
}

pub fn open_session_search(host: &mut dyn SwitcherHost, tx: &mut Tx) {
    tx.instant();
    open_with_tx(host, SwitcherMode::Sessions, tx);
}

pub fn open_project_history(host: &mut dyn SwitcherHost, server: ServerKey, project: &opencode_kit::model::Project, tx: &mut Tx) {
    tx.instant();
    let filter = quick_open::ProjectFilter::new(server, project);
    open_filtered(host, SwitcherMode::Sessions, tx.focused().map(str::to_owned), Some(Box::new(filter)));
}

/// Search commands: the palette on commands alone.
pub fn open_command_search(host: &mut dyn SwitcherHost, tx: &mut Tx) {
    tx.instant();
    open_with_tx(host, SwitcherMode::Commands, tx);
}

/// ⌘P, `file.open`: the same palette ⌘K opens over a session (`use-session-commands.tsx`).
pub fn open_file_search(host: &mut dyn SwitcherHost, tx: &mut Tx) {
    tx.instant();
    if let Some(sid) = host.active_session_id().map(str::to_owned) {
        host.ensure_workspace_files(&sid);
    }
    open_with_tx(host, SwitcherMode::All, tx);
}

/// The Inbox's Archived button: session search over archived sessions.
pub fn open_archived_search(host: &mut dyn SwitcherHost, tx: &mut Tx) {
    tx.instant();
    open_with_tx(host, SwitcherMode::Archived, tx);
}

/// Opens or switches the palette to `mode`, notifying `OverlayStack` when opening from closed.
pub fn open_mode(host: &mut dyn SwitcherHost, mode: SwitcherMode, return_focus: Option<String>) {
    open_filtered(host, mode, return_focus, None);
}

fn open_filtered(host: &mut dyn SwitcherHost, mode: SwitcherMode, return_focus: Option<String>, filter: Option<Box<quick_open::ProjectFilter>>) {
    let (was_open, carried_restore) = match host.switcher().phase {
        SwitcherPhase::Open { restore_composer, .. } => {
            if host.switcher().mode == mode {
                return;
            }
            (true, Some(restore_composer))
        }
        // Palette commands opening another palette mode (`sessions.search`, `commands.search`,
        // `file.open`) inherit the closing palette's focus origin (`dialog-machine.ts:20,167-176`,
        // `palette.ts:210-219`, `titlebar.tsx:512-527`, `shell.tsx:197-207`).
        SwitcherPhase::Dispatching { restore_composer } => (false, Some(restore_composer)),
        SwitcherPhase::Closed => (false, None),
    };
    let shell_restore = host.before_switcher_open();
    let restore_composer = carried_restore.unwrap_or(shell_restore);
    let now = host.clock();
    {
        let sw = host.switcher_mut();
        sw.phase = SwitcherPhase::Open { restore_composer, pointer: None };
        sw.mode = mode;
        *sw.order.get_mut() = Default::default();
        sw.search = TextEdit::new("");
        sw.search.focused = true;
        sw.active.clear();
        sw.loaded.clear();
        sw.reset_searches();
        sw.filter = filter;
        *sw.prefetched.get_mut() = None;
    }
    let remotes = servers::open(host);
    {
        let sw = host.switcher_mut();
        sw.remotes = remotes;
        sw.shown.step(shown::Event::Opened { now });
    }
    crate::history::start(host);
    if !was_open {
        host.on_overlay_opened(OVERLAY_ID, return_focus);
    }
}

/// Closes the switcher; `restore` gives the composer back its focus if it had it.
pub fn close(host: &mut dyn SwitcherHost, restore: bool) {
    let restore_composer = match host.switcher().phase {
        SwitcherPhase::Open { restore_composer, .. } => restore_composer,
        SwitcherPhase::Closed | SwitcherPhase::Dispatching { .. } => return,
    };
    {
        let sw = host.switcher_mut();
        sw.phase = SwitcherPhase::Closed;
        sw.search.focused = false;
        sw.search.cancel_composition();
        sw.active.clear();
        sw.loaded.clear();
        sw.loaded.shrink_to_fit();
        *sw.order.get_mut() = order::Order::Fresh;
        sw.shown = shown::Shown::default();
        *sw.prefetched.get_mut() = None;
        sw.reset_searches();
        sw.remotes.clear();
        sw.remotes.shrink_to_fit();
    }
    host.after_switcher_close(restore && restore_composer);
    host.on_overlay_closed(OVERLAY_ID);
}

/// Executes a selected palette entry action.
pub fn run_action(host: &mut dyn SwitcherHost, action: Action, tx: &mut Tx) {
    let back = match host.switcher().phase {
        SwitcherPhase::Open { restore_composer, .. } => restore_composer,
        SwitcherPhase::Closed | SwitcherPhase::Dispatching { .. } => return,
    };
    // One pick at a time: Enter or a click while a session restores does nothing.
    if matches!(host.switcher().restore, Restore::Restoring { .. }) {
        return;
    }
    if let Action::More = action {
        tx.instant();
        return crate::history::more(host);
    }
    if let Action::Filter(project) = action {
        let sw = host.switcher_mut();
        sw.filter = project;
        sw.fetch.cancel();
        sw.sessions = Default::default();
        for remote in &mut sw.remotes {
            remote.reset_query();
        }
        crate::history::start(host);
        return quick_open::toggle_filter(host, tx);
    }
    // Another server's session: the window works against its server from here on, and it
    // opens (or restores) there as one of its own.
    if let Action::RemoteSession { server, id } = action {
        let found = host.switcher().remotes.iter().find(|r| r.server == server).and_then(|r| r.session(&id).cloned());
        host.switch_server(&server);
        if let Some(info) = found.filter(|_| host.session(&id).is_none()) {
            host.switcher_mut().loaded.push(info);
        }
        return run_action(host, Action::Session(id), tx);
    }
    let restore = host.switcher().mode == SwitcherMode::Archived;
    let line = parse_path_and_line(host.switcher().query()).1;
    // An archived session is restored first, and opens once the server has
    // (`session-search-machine.ts`): the dialog waits for it.
    if let (true, Action::Session(id)) = (restore, &action) {
        let due = tx.clock() + RESTORE_TIMEOUT;
        let fallback = host.switcher().loaded.iter().find(|s| s.id == *id).cloned().map(Box::new);
        host.switcher_mut().restore = Restore::Restoring { session: id.clone(), due, fallback };
        tx.wake_at(due);
        let stage = host.is_stage();
        if !host.unarchive_session(id.clone()) || stage {
            restore_replied(host, id.clone(), stage, "", tx);
        }
        return;
    }
    // A session only its messages matched opens with Find on the query, so what matched
    // lights in its timeline (a draft's words are in its composer).
    let q = host.switcher().query().trim().to_owned();
    let find = match &action {
        Action::Session(id) => found_message(host, id, &q),
        _ => None,
    };
    let pending_session = if let Action::Session(id) = &action
        && !restore
        && host.session(id).is_none()
    {
        host.switcher().loaded.iter().find(|s| s.id == *id).cloned()
    } else {
        None
    };
    close(host, false);
    if let Some(s) = pending_session {
        host.push_session(s);
    }
    match action {
        Action::Session(_) if restore => {}
        Action::Session(id) => {
            host.open_session(&id, find.as_deref().map(|m| (q.as_str(), m)), tx);
        }
        Action::RemoteSession { .. } | Action::Filter(_) | Action::More => {}
        Action::Project { server, directory } => host.open_project(&server, &directory, tx),
        Action::Command(id) => {
            host.switcher_mut().phase = SwitcherPhase::Dispatching { restore_composer: back };
            host.run_command(id, tx);
            if matches!(host.switcher().phase, SwitcherPhase::Dispatching { .. }) {
                host.switcher_mut().phase = SwitcherPhase::Closed;
            }
            // A command that moves focus itself keeps it (`Tx::return_focus` yields to it);
            // otherwise the keyboard goes back to the prompt it came from, rather than to
            // nothing (in a browser, focus said nothing after Toggle review).
            if back {
                tx.return_focus("prompt", tx.focus_visible());
            }
        }
        // `path:line` (or `path#L12`) opens the file at that line.
        // Keyboard focus follows into the file, onto its line, so a reader lands in what
        // opened rather than on the window.
        Action::File(path) => {
            host.open_workspace_file(&path, false, line, tx);
            tx.focus_when_shown(format!("cl{}", line.unwrap_or(1).max(1)), tx.focus_visible());
        }
        Action::Setting(id) => {
            host.reveal_setting(&id, tx);
        }
    }
}

/// ⌘K and ⇧⌘P toggle "Search everything", ⇧⌘F "Search sessions" and ⌘P,
/// over a session, "Search everything" again; while open, the list's keys.
pub fn key(host: &mut dyn SwitcherHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if Bind::CommandSearch.matches_tx(ev, tx) {
        if host.switcher().is_open() && host.switcher().mode == SwitcherMode::Commands {
            close(host, true);
        } else {
            open_command_search(host, tx);
        }
        return true;
    }
    if Bind::FileOpen.matches_tx(ev, tx) && host.active_session_id().is_some() && !host.settings_open() {
        if host.switcher().is_open() && host.switcher().mode == SwitcherMode::All {
            tx.instant();
            close(host, true);
        } else {
            open_file_search(host, tx);
        }
        return true;
    }
    if quick_open::key(host, ev, tx) {
        return true;
    }
    for (bind, mode) in [(Bind::Palette, SwitcherMode::All), (Bind::SessionSearch, SwitcherMode::Sessions)] {
        if !bind.matches_tx(ev, tx) {
            continue;
        }
        if host.switcher().is_open() && host.switcher().mode == mode {
            close(host, true);
        } else if mode == SwitcherMode::All {
            open_file_search(host, tx);
        } else {
            tx.instant();
            open_with_tx(host, mode, tx);
        }
        return true;
    }
    host.switcher().is_open() && nav(host, ev, tx)
}

/// The search field's keys: moves, Enter picks, Escape closes.
pub fn nav(host: &mut dyn SwitcherHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if host.switcher().search.is_composing() {
        return false;
    }
    if let Some(mv) = move_for(ev) {
        let rows = entries(host);
        let lit = active(host, &rows);
        if let Some((i, key)) = step_list_nav(&rows, lit.as_deref(), mv, "switcher-scroll", "palette-row-", |e| &e.key, |e| e.group, tx) {
            host.switcher_mut().activate(key);
            if let Action::Session(id) = &rows[i].action {
                prefetch(host, id);
            }
        }
        return true;
    }
    match ev.key {
        Key::Enter if !ev.mods.shift => {
            let rows = entries(host);
            if let Some(key) = active(host, &rows)
                && let Some(entry) = rows.into_iter().find(|e| e.key == key)
            {
                run_action(host, entry.action, tx);
            }
            true
        }
        Key::Tab if host.switcher().mode == SwitcherMode::Sessions && host.project_filter_enabled() => {
            quick_open::toggle_filter(host, tx);
            true
        }
        Key::Escape if host.switcher().session_editor.is_some() => {
            quick_open::toggle_filter(host, tx);
            true
        }
        Key::Escape => {
            tx.instant();
            close(host, true);
            true
        }
        _ => false,
    }
}

/// The message to open session `id` at from palette full-text results for `query`.
fn found_message(host: &dyn SwitcherHost, id: &str, query: &str) -> Option<String> {
    let q = query.trim();
    let fold = opencode_search::SearchFold::for_query(q);
    let rows = host.palette_fulltext_rows();
    let row = rows.iter().find(|r| r.session == id)?;
    let titled = host.session(id).is_some_and(|s| fold.fold(&title_of(s)).contains(&fold.fold(q)));
    row.message.clone().filter(|_| !titled)
}

// --- Thin non-generic callback helpers invoked by `view.rs` ---

pub(crate) fn nav_or_shortcut(host: &mut dyn SwitcherHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // ⌘O first: the window's `quick.open` would only open the palette it's already in.
    quick_open::key(host, ev, tx) || nav(host, ev, tx) || host.handle_shortcut(ev, tx)
}

pub(crate) fn row_key(host: &mut dyn SwitcherHost, action: &Action, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let press = matches!(ev.key, Key::Enter) || ev.key == Key::Text(" ".into());
    if press && !ev.mods.cmd && !ev.mods.alt && !ev.mods.shift {
        run_action(host, action.clone(), tx);
    }
    press
}

pub(crate) fn row_pointer_move(host: &mut dyn SwitcherHost, key: &str, ev: PointerEvent, tx: &mut Tx) {
    if !host.switcher_mut().point(key, [ev.window_x, ev.window_y]) {
        return tx.live_only();
    }
    tx.instant();
    if let Some(id) = key.strip_prefix("session:").filter(|id| !id.contains(':')) {
        prefetch(host, id);
    }
}

/// Prefetches session `id`, the lit row's, once while it stays lit: the keys, the pointer and
/// the dialog's view all ask, and every view the list's scroll runs asks again.
pub(crate) fn prefetch(host: &dyn SwitcherHost, id: &str) {
    let mut last = host.switcher().prefetched.borrow_mut();
    if last.as_deref() == Some(id) {
        return;
    }
    *last = Some(id.to_owned());
    drop(last);
    host.prefetch_session(id);
}

pub(crate) fn row_drag(host: &mut dyn SwitcherHost, id: &str, phase: Phase) {
    if phase == Phase::Down {
        prefetch(host, id);
    }
}

pub(crate) fn unhide_and_close(host: &mut dyn SwitcherHost, server: &ServerKey, id: &str, tx: &mut Tx) {
    tx.instant();
    host.unhide_session(server, id);
    close(host, true);
}
