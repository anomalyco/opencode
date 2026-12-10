//! Bulk actions executed from the sidebar selection bar and bulk context menu
//! (`packages/app/src/shell/titlebar/sidebar-selection.tsx`, `opencode#69476`).

use opencode_i18n::t;
use opencode_kernel::AppOverlays as _;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::App;
use crate::session_menu::preferences::{self, Kind};
use crate::tabs::pins;

use super::model::{HideAction, PinTarget};
use super::{BULK_DELETE_OVERLAY_ID, SIDEBAR_SELECTION, clear, summary};

pub(crate) fn archive_selected(s: &mut App, tx: &mut Tx) {
    let targets = summary(s).archivable;
    if targets.is_empty() {
        return;
    }
    clear(s, tx);
    for target in targets {
        if let Some(nav_uid) = target.items.iter().find_map(|i| i.nav_uid.as_deref()) {
            crate::shell::navigation::archive::select_next_if_current(s, nav_uid, tx);
        }
        if let Some(inbox_key) = target.items.iter().find_map(|i| i.inbox_key.as_deref()) {
            s.on_inbox_row(inbox_key, |s, id| s.archive_session(id, tx));
            continue;
        }
        let id = target.session_id;
        crate::servers::runtime::with_server(s, &target.server, |s| s.archive_session(&id, tx));
    }
}

pub(crate) fn unarchive_selected(s: &mut App, tx: &mut Tx) {
    let targets = summary(s).unarchivable;
    if targets.is_empty() {
        return;
    }
    clear(s, tx);
    for target in targets {
        if target.items.iter().any(|i| i.nav_uid.is_some()) {
            preferences::show_again(s, &target.server, &target.session_id);
        }
        if let Some(inbox_key) = target.items.iter().find_map(|i| i.inbox_key.as_deref()) {
            s.on_inbox_row(inbox_key, |s, id| s.unarchive_session(id));
            continue;
        }
        let id = target.session_id;
        crate::servers::runtime::with_server(s, &target.server, |s| {
            if s.session(&id)
                .or_else(|| s.inbox_archived().iter().find(|a| a.id == id))
                .is_none_or(|i| i.parent.is_none() && i.archived.is_some())
            {
                s.unarchive_session(&id);
            }
        });
    }
}

pub(crate) fn regenerate_selected_titles(s: &mut App, tx: &mut Tx) {
    let targets = summary(s).regenerable;
    if targets.is_empty() {
        return;
    }
    tx.instant();
    for target in targets {
        if !s.kernel.slots.get(&crate::session_menu::MENUS).generating(&target.server, &target.session_id) {
            crate::session_menu::generate_title::regenerate(s, &target.server, &target.session_id);
        }
    }
}

pub(crate) fn mark_selected_read(s: &mut App, tx: &mut Tx) {
    let targets = summary(s).unread;
    if targets.is_empty() {
        return;
    }
    tx.instant();
    for target in targets {
        let id = target.session_id;
        crate::servers::runtime::with_server(s, &target.server, |s| {
            crate::session_menu::unread::read(s, &id);
        });
    }
}

pub(crate) fn mark_selected_unread(s: &mut App, tx: &mut Tx) {
    let targets = summary(s).mark_unread_targets;
    if targets.is_empty() {
        return;
    }
    tx.instant();
    for target in targets {
        let srv = target.server;
        let id = target.session_id;
        crate::servers::runtime::with_server(s, &srv, |s| {
            let root = s.root_of(&id).to_owned();
            crate::session_menu::unread::set(s, &srv, &root, true);
        });
    }
}

pub(crate) fn toggle_pin_selected(s: &mut App, tx: &mut Tx) {
    let info = summary(s);
    if info.pin_targets.is_empty() {
        return;
    }
    clear(s, tx);
    for target in info.pin_targets {
        let Some(pin) = target.items.into_iter().find_map(|i| i.pin) else {
            continue;
        };
        match pin.target {
            PinTarget::Recent(key) => {
                if info.all_pinned {
                    s.project_state.recent.unpin(&key);
                } else if !pin.pinned {
                    s.project_state.recent.pin(key);
                }
            }
            PinTarget::Nav(r) => {
                if info.all_pinned {
                    pins::update(s, |doc| doc.unpin(&r));
                } else if !pin.pinned {
                    pins::update(s, |doc| doc.pin(r));
                }
            }
        }
    }
}

pub(crate) fn toggle_mute_selected(s: &mut App, tx: &mut Tx) {
    let info = summary(s);
    if info.mute_targets.is_empty() {
        return;
    }
    tx.instant();
    let next_muted = !info.all_muted;
    for target in info.mute_targets {
        preferences::update(s, Kind::Muted, &target.server, &target.session_id, next_muted);
    }
}

pub(crate) fn hide_selected(s: &mut App, tx: &mut Tx) {
    let actions = summary(s).hide_items;
    if actions.is_empty() {
        return;
    }
    clear(s, tx);
    for action in actions {
        match action {
            HideAction::Recent { server, session_id } => {
                preferences::update(s, Kind::Hidden, &server, &session_id, true);
            }
            HideAction::UntilReply { server, session_id, uid, activity } => {
                crate::shell::navigation::archive::select_next_if_current(s, &uid, tx);
                preferences::hide_until_reply(s, &server, &session_id, activity);
            }
        }
    }
}

pub(crate) fn close_selected_tabs(s: &mut App, tx: &mut Tx) {
    let tabs = summary(s).tabs;
    if tabs.is_empty() {
        return;
    }
    clear(s, tx);
    s.close_tabs_bulk(&tabs, tx);
}

pub(crate) fn confirm_delete_selected(s: &mut App, tx: &mut Tx) {
    let targets: Vec<(ServerKey, String)> = summary(s)
        .sessions
        .into_iter()
        .map(|t| (t.server, t.session_id))
        .collect();
    if targets.is_empty() {
        return;
    }
    s.kernel.slots.get_mut(&SIDEBAR_SELECTION).confirm_delete = Some(targets);
    tx.instant();
    s.on_overlay_opened(BULK_DELETE_OVERLAY_ID, None);
}

pub(crate) fn cancel_delete(s: &mut App, tx: &mut Tx) {
    if s.kernel.slots.untracked(&SIDEBAR_SELECTION).confirm_delete.is_none() {
        return;
    }
    s.kernel.slots.get_mut(&SIDEBAR_SELECTION).confirm_delete = None;
    tx.animated();
    s.on_overlay_closed(BULK_DELETE_OVERLAY_ID);
}

pub(crate) fn execute_delete_selected(s: &mut App, tx: &mut Tx) {
    let Some(targets) = s.kernel.slots.get_mut(&SIDEBAR_SELECTION).confirm_delete.take() else {
        return;
    };
    s.on_overlay_closed(BULK_DELETE_OVERLAY_ID);
    clear(s, tx);

    let mut gone = Vec::new();
    for (server, id) in targets {
        let recent_key = super::super::state::key(server.as_str(), &id);
        s.project_state.recent.unpin(&recent_key);
        let hidden = crate::servers::runtime::with_server(s, &server, |s| {
            s.record_inbox_shown();
            let mut tree = vec![id.clone()];
            let mut at = 0;
            while at < tree.len() {
                let parent = tree[at].clone();
                tree.extend(
                    s.sessions
                        .iter()
                        .filter(|x| x.parent.as_deref() == Some(parent.as_str()))
                        .map(|x| x.id.to_string()),
                );
                at += 1;
            }
            let mut hidden: Vec<_> = s
                .sessions
                .iter()
                .filter(|x| tree.iter().any(|tid| tid == &x.id))
                .cloned()
                .collect();
            s.sessions.retain(|x| !tree.iter().any(|tid| tid == &x.id));
            if let Some(arch) = s.sidebar_inbox.archives.get_mut(&server) {
                for a in &arch.list {
                    if tree.iter().any(|tid| tid == &a.id) && !hidden.iter().any(|h| h.id == a.id) {
                        hidden.push(a.clone());
                    }
                }
                arch.list.retain(|a| !tree.iter().any(|tid| tid == &a.id));
            }
            s.hide_home_project_sessions(&server, &tree);
            s.session_search.invalidate();
            hidden
        });
        gone.push((server, id, hidden.unwrap_or_default()));
    }
    if gone.is_empty() {
        return;
    }
    let n = gone.len();
    let label = if n == 1 {
        t!("rune.undo.sessionDeleted").to_owned()
    } else {
        t!("rune.undo.sessionsDeleted", count = n)
    };
    crate::undo::offer(s, &label, crate::undo::Undoable::DeletedMany(gone));
    tx.animated();
}