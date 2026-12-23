//! Opening, closing and picking in the command/file/session palette: the mode toggles, the
//! search field's keys, and the thin non-generic row callbacks `view.rs` binds.

use opencode_kit::servers::ServerKey;
use opencode_search::file_rank::parse_path_and_line;
use opencode_ui::keymap::Bind;
use rune::{Key, KeyEvent, Mods, Phase, PointerEvent, TextEdit, Tx};

use crate::{
    Action, OVERLAY_ID, OpenFrame, RESTORE_TIMEOUT, Restore, SwitcherHost, SwitcherMode, SwitcherPhase, active, entries, move_for, order, quick_open, restore_replied_on, servers,
    shown, step_list_nav, title_of,
};

/// Opens the switcher in [`SwitcherMode::All`] without an explicit transaction.
pub fn open(host: &mut dyn SwitcherHost) {
    open_mode(host, SwitcherMode::All, None);
}

/// Opens the switcher in `mode`, capturing the currently focused element from `tx` for overlay return focus.
pub fn open_with_tx(host: &mut dyn SwitcherHost, mode: SwitcherMode, tx: &mut Tx) {
    let return_focus = tx.focused().map(str::to_owned);
    open_mode_inner(host, mode, return_focus, Some(tx));
}

pub fn open_session_search(host: &mut dyn SwitcherHost, tx: &mut Tx) {
    tx.instant();
    if host.unified_search()
        && let Some(sid) = host.active_session_id().map(str::to_owned)
    {
        host.ensure_workspace_files(&sid);
    }
    open_with_tx(host, SwitcherMode::Sessions, tx);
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

fn cancel_defer_wakes(tx: Option<&mut Tx>, remote: bool, open: bool) {
    let Some(tx) = tx else {
        return;
    };
    if remote {
        tx.cancel_wake(servers::REMOTE_SEEDS_WAKE_KEY);
    }
    if open {
        tx.cancel_wake(crate::search_index::OPEN_DEFER_WAKE_KEY);
    }
}

/// Opens or switches the palette to `mode`, notifying `OverlayStack` when opening from closed.
pub fn open_mode(host: &mut dyn SwitcherHost, mode: SwitcherMode, return_focus: Option<String>) {
    open_mode_inner(host, mode, return_focus, None);
}

fn open_mode_inner(host: &mut dyn SwitcherHost, mode: SwitcherMode, return_focus: Option<String>, mut tx: Option<&mut Tx>) {
    let unified = host.unified_search();
    let want_cmd = unified && mode == SwitcherMode::Commands;
    let target_mode = if unified && matches!(mode, SwitcherMode::All | SwitcherMode::Commands | SwitcherMode::QuickOpen) {
        SwitcherMode::Sessions
    } else {
        mode
    };
    let (was_open, carried) = match &host.switcher().phase {
        SwitcherPhase::Open { restore_composer, restore_focus, .. } => {
            if unified && mode == SwitcherMode::QuickOpen {
                crate::scope::open_pick(host, tx);
                return;
            }
            let sw = host.switcher();
            let in_cmd = sw.is_command_mode(unified);
            if sw.mode == target_mode && sw.pick.is_none() && in_cmd == want_cmd {
                return;
            }
            // In unified mode, stay in `Sessions` and toggle the leading `>` so remote snapshots stay intact.
            if unified && sw.mode == target_mode && target_mode == SwitcherMode::Sessions {
                let now = tx.as_ref().map_or_else(|| host.clock(), |t| t.clock());
                let prev_pick = host.switcher_mut().pick.take();
                if want_cmd {
                    crate::scope::set_input(host.switcher_mut(), ">", 1);
                } else if in_cmd {
                    crate::scope::set_input(host.switcher_mut(), "", 0);
                } else if let Some(pick) = prev_pick {
                    let restored = if pick.saved.trim_start().starts_with('>') { "" } else { pick.saved.as_str() };
                    crate::scope::set_input(host.switcher_mut(), restored, restored.len());
                }
                crate::scope::reset_list(host, now, tx.as_deref_mut());
                return;
            }
            (true, Some((*restore_composer, restore_focus.clone())))
        }
        // Palette commands opening another palette mode (`sessions.search`, `commands.search`,
        // `file.open`) inherit the closing palette's focus origin (`dialog-machine.ts:20,167-176`,
        // `palette.ts:210-219`, `titlebar.tsx:512-527`, `shell.tsx:197-207`).
        SwitcherPhase::Dispatching { restore_composer, restore_focus } => (false, Some((*restore_composer, restore_focus.clone()))),
        SwitcherPhase::Closed => (false, None),
    };
    let shell_origin = host.before_switcher_open(return_focus);
    let (restore_composer, restore_focus) = carried.unwrap_or(shell_origin);
    let restore_focus = restore_focus.filter(|k| !crate::is_switcher_input(k));
    let now = host.clock();
    let open_frame = host.view_runs();
    let actual_mode = target_mode;
    let initial_pick = (unified && mode == SwitcherMode::QuickOpen)
        .then(|| crate::scope::Pick { return_to: None, target: SwitcherMode::Sessions, saved: String::new() });
    {
        let sw = host.switcher_mut();
        let prev_pick = sw.pick.take();
        let was_cmd = sw.is_command_mode(unified);
        sw.phase = SwitcherPhase::Open { restore_composer, restore_focus: restore_focus.clone(), pointer: None };
        sw.mode = actual_mode;
        sw.pick = initial_pick;
        *sw.order.get_mut() = Default::default();
        if want_cmd {
            crate::scope::set_input(sw, ">", 1);
        } else if !was_open || !unified || was_cmd {
            sw.search = TextEdit::new("");
        } else if let Some(pick) = prev_pick {
            let restored = if pick.saved.trim_start().starts_with('>') { "" } else { pick.saved.as_str() };
            crate::scope::set_input(sw, restored, restored.len());
        }
        if !was_open {
            sw.filter = None;
        }
        sw.search.focused = true;
        sw.active.clear();
        sw.loaded.clear();
        sw.reset_searches();
        *sw.prefetched.get_mut() = None;
    }
    let (remotes, remote_seeds) = servers::open(host, open_frame);
    let (cancel_remote_wake, cancel_open_wake) = {
        let sw = host.switcher_mut();
        let prev_remote_armed = matches!(sw.remote_seeds, servers::RemoteSeeds::RecentArmed { .. });
        let prev_open_armed = matches!(sw.open_frame, OpenFrame::PendingArmed { .. });
        sw.remotes = remotes;
        sw.remote_seeds = remote_seeds;
        sw.open_frame = if actual_mode == SwitcherMode::Commands || want_cmd {
            OpenFrame::Ready
        } else {
            OpenFrame::PendingUnarmed { view_run: open_frame }
        };
        sw.shown.step(shown::Event::Opened { now });
        (prev_remote_armed, prev_open_armed)
    };
    cancel_defer_wakes(tx, cancel_remote_wake, cancel_open_wake);
    if !was_open {
        host.on_overlay_opened(OVERLAY_ID, restore_focus);
    }
}

/// Closes the switcher; `restore` gives the composer back its focus if it had it.
pub fn close(host: &mut dyn SwitcherHost, restore: bool) {
    close_inner(host, restore, None);
}

/// Closes the switcher and, when `restore` is set, returns focus to the composer or the
/// non-composer control focused before it opened.
pub fn close_with_tx(host: &mut dyn SwitcherHost, restore: bool, tx: &mut Tx) {
    close_inner(host, restore, Some(tx));
}

fn close_inner(host: &mut dyn SwitcherHost, restore: bool, mut tx: Option<&mut Tx>) {
    if !host.switcher().is_open() {
        return;
    }
    let (restore_composer, restore_focus, cancel_remote_wake, cancel_open_wake) = {
        let sw = host.switcher_mut();
        let SwitcherPhase::Open { restore_composer, restore_focus, .. } = std::mem::take(&mut sw.phase) else {
            return;
        };
        sw.search.focused = false;
        sw.search.cancel_composition();
        sw.filter = None;
        sw.pick = None;
        sw.active.clear();
        sw.loaded.clear();
        sw.loaded.shrink_to_fit();
        *sw.order.get_mut() = order::Order::Fresh;
        sw.shown = shown::Shown::default();
        *sw.prefetched.get_mut() = None;
        sw.reset_searches();
        sw.remotes.clear();
        sw.remotes.shrink_to_fit();
        let cancel_remote_wake = matches!(sw.remote_seeds, servers::RemoteSeeds::RecentArmed { .. });
        sw.remote_seeds = servers::RemoteSeeds::Ready;
        let cancel_open_wake = matches!(sw.open_frame, OpenFrame::PendingArmed { .. });
        sw.open_frame = OpenFrame::Ready;
        (restore_composer, restore_focus, cancel_remote_wake, cancel_open_wake)
    };
    cancel_defer_wakes(tx.as_deref_mut(), cancel_remote_wake, cancel_open_wake);
    host.after_switcher_close(restore && restore_composer);
    host.on_overlay_closed(OVERLAY_ID);
    if restore
        && !restore_composer
        && let Some(key) = restore_focus
        && let Some(tx) = tx
    {
        tx.return_focus(key, tx.focus_visible());
    }
}

/// Executes a selected palette entry action.
pub fn run_action(host: &mut dyn SwitcherHost, action: Action, tx: &mut Tx) {
    let (back, back_focus) = match &host.switcher().phase {
        SwitcherPhase::Open { restore_composer, restore_focus, .. } => (*restore_composer, restore_focus.clone()),
        SwitcherPhase::Closed | SwitcherPhase::Dispatching { .. } => return,
    };
    // One pick at a time: Enter or a click while a session restores does nothing.
    if matches!(host.switcher().restore, Restore::Restoring { .. }) {
        return;
    }
    // A picked project (or All projects) updates the filter and returns to the dialog.
    if host.unified_search() {
        match action {
            Action::Project { server, id, .. } => {
                return crate::scope::choose(host, Some(crate::scope::ProjectFilter { server, id }), tx);
            }
            Action::AllProjects => return crate::scope::choose(host, None, tx),
            _ => {}
        }
    }
    let restore = host.switcher().mode == SwitcherMode::Archived;
    // An archived session is restored on its own server first, and opens once that server has
    // (`session-search-machine.ts`): the dialog waits without switching the active server early.
    if restore {
        let target = match &action {
            Action::Session(id) => Some((
                host.active_server(),
                id.clone(),
                host.switcher().loaded.iter().find(|s| s.id == *id).cloned().map(Box::new),
            )),
            Action::RemoteSession { server, id } => Some((
                server.clone(),
                id.clone(),
                host.switcher().remotes.iter().find(|r| r.server == *server).and_then(|r| r.session(id).cloned()).map(Box::new),
            )),
            _ => None,
        };
        if let Some((target_server, id, fallback)) = target {
            let due = tx.clock() + RESTORE_TIMEOUT;
            host.switcher_mut().restore = Restore::Restoring { server: target_server.clone(), session: id.clone(), due, fallback };
            tx.wake_at(due);
            let stage = host.is_stage();
            if !host.unarchive_session_on(&target_server, id.clone()) || stage {
                restore_replied_on(host, &target_server, id, stage, "", tx);
            }
            return;
        }
    }
    // Another server's session: the window works against its server from here on, and it
    // opens there as one of its own.
    if let Action::RemoteSession { server, id } = action {
        let found = host.switcher().remotes.iter().find(|r| r.server == server).and_then(|r| r.session(&id).cloned());
        host.switch_server(&server);
        if let Some(info) = found.filter(|_| host.session(&id).is_none()) {
            let sw = host.switcher_mut();
            sw.loaded.push(info);
            sw.loaded_rev = sw.loaded_rev.wrapping_add(1);
        }
        return run_action(host, Action::Session(id), tx);
    }
    let line = parse_path_and_line(host.switcher().query()).1;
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
    close_with_tx(host, false, tx);
    if let Some(s) = pending_session {
        host.push_session(s);
    }
    match action {
        Action::Session(_) if restore => {}
        Action::Session(id) => {
            host.open_session(&id, find.as_deref().map(|m| (q.as_str(), m)), tx);
        }
        Action::RemoteSession { .. } => {}
        Action::NewSession { server, directory } => host.open_project(&server, &directory, tx),
        // Without the unified dialog a project starts a new session there, as Quick Open did.
        Action::Project { server, directory, .. } => host.open_project(&server, &directory, tx),
        Action::AllProjects => {}
        Action::Command(id) => {
            host.switcher_mut().phase = SwitcherPhase::Dispatching { restore_composer: back, restore_focus: back_focus.clone() };
            host.run_command(id, tx);
            if matches!(host.switcher().phase, SwitcherPhase::Dispatching { .. }) {
                host.switcher_mut().phase = SwitcherPhase::Closed;
            }
            // A command that moves focus itself keeps it (`Tx::return_focus` yields to it);
            // otherwise the keyboard goes back to the prompt or trigger it came from, rather than
            // to nothing (in a browser, focus said nothing after Toggle review).
            if back {
                tx.return_focus("prompt", tx.focus_visible());
            } else if let Some(key) = back_focus {
                tx.return_focus(key, tx.focus_visible());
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
    let unified = host.unified_search();
    if Bind::CommandSearch.matches_tx(ev, tx) || (unified && Bind::Palette.matches_secondary_tx(ev, tx)) {
        let sw = host.switcher();
        let already = sw.is_open() && sw.pick.is_none() && if unified { sw.is_command_mode(true) } else { sw.mode == SwitcherMode::Commands };
        if already {
            close_with_tx(host, true, tx);
        } else {
            open_command_search(host, tx);
        }
        return true;
    }
    if Bind::FileOpen.matches_tx(ev, tx) && host.active_session_id().is_some() && !host.settings_open() {
        let sw = host.switcher();
        let already = sw.is_open()
            && sw.pick.is_none()
            && if unified { sw.mode == SwitcherMode::Sessions && !sw.is_command_mode(true) } else { sw.mode == SwitcherMode::All };
        if already {
            tx.instant();
            close_with_tx(host, true, tx);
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
        let sw = host.switcher();
        if unified {
            if sw.is_open() && sw.mode == SwitcherMode::Sessions && sw.pick.is_none() && !sw.is_command_mode(true) {
                close_with_tx(host, true, tx);
            } else {
                open_session_search(host, tx);
            }
        } else if sw.is_open() && sw.mode == mode && sw.pick.is_none() {
            close_with_tx(host, true, tx);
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
    if ev.key == Key::Tab && !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo) && crate::scope::picking(host) {
        if !ev.mods.shift {
            run_active(host, tx);
        }
        return true;
    }
    if let Some(mv) = move_for(ev, tx) {
        servers::ensure_full_if_queried(host, tx);
        let rows = entries(host);
        let lit = active(host, &rows);
        if let Some((i, key)) = step_list_nav(&rows, lit.as_deref(), mv, "switcher-scroll", "sw-", |e| &e.key, |e| e.group, tx) {
            host.switcher_mut().activate(key);
            if let Action::Session(id) = &rows[i].action {
                prefetch(host, id);
            }
        }
        return true;
    }
    match ev.key {
        Key::Enter if !ev.mods.shift => {
            run_active(host, tx);
            true
        }
        // Backspace in an empty field searches every project again.
        Key::Backspace if ev.mods == Mods::NONE && host.switcher().search.text.is_empty() && !crate::scope::picking(host) && crate::scope::active(host).is_some() => {
            crate::scope::set(host, None, tx);
            true
        }
        Key::Escape => {
            tx.instant();
            if host.unified_search() {
                if host.switcher().pick.is_some() {
                    crate::scope::cancel_pick(host, tx);
                    return true;
                }
                if crate::scope::dismiss_inline(host, tx) {
                    return true;
                }
            }
            close_with_tx(host, true, tx);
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

fn run_active(host: &mut dyn SwitcherHost, tx: &mut Tx) {
    servers::ensure_full_if_queried(host, tx);
    let rows = entries(host);
    if let Some(key) = active(host, &rows)
        && let Some(entry) = rows.into_iter().find(|e| e.key == key)
    {
        run_action(host, entry.action, tx);
    }
}

pub(crate) fn clear_query(host: &mut dyn SwitcherHost, tx: &mut Tx) {
    crate::scope::set_input(host.switcher_mut(), "", 0);
    tx.instant();
    tx.scroll_to_y("switcher-scroll", 0.0);
    tx.focus("switcher-input", false);
}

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
    close_with_tx(host, true, tx);
}
