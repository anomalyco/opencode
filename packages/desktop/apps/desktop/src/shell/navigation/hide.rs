//! Hide-until-reply tracking and automatic resurfacing on reply
//! (`packages/app/src/shell/navigation/hide.ts`, `opencode#67795`).

use super::view_model::{NavSession, Status};
use crate::{App, Route};

/// Whether `(server, id)` is currently placed in Recent's Hidden section (`Zone::Hidden`),
/// including subagents inheriting a hidden ancestor.
pub(crate) fn is_hidden_pin(s: &App, server: &opencode_kit::servers::ServerKey, id: &str) -> bool {
    use crate::session_menu::preferences as prefs;
    if s.nav_surface() != crate::tabs::actions::NavSurface::Sessions {
        return false;
    }
    let _ = s.kernel.slots.get(&crate::session_menu::MENUS);
    if !prefs::has_hidden() {
        return false;
    }
    if !s.settings.new_navigation.subagents
        && !prefs::hidden(server, id)
        && prefs::hidden_until(server, id).is_none()
        && prefs::hidden_at(server, id).is_none()
    {
        return false;
    }
    let (_, view) = super::cached_view(s);
    view.hidden_pins.iter().any(|(srv, sid)| srv == server && sid.as_str() == id)
}

/// The agent replied after `hidden_at`: a request arrived, or activity moved on and it is no longer
/// working. Activity is the session's last idle time, which only advances when an execution
/// terminates, unlike `time.updated` which also moves on metadata updates such as permission syncs.
pub fn replied_since(session: &NavSession, hidden_at: i64) -> bool {
    session.request_since.is_some_and(|t| t > hidden_at)
        || (session.activity > hidden_at && session.status != Status::Working)
}

pub fn is_hidden_until_reply(session: &NavSession, hidden_at: Option<i64>) -> bool {
    hidden_at.is_some_and(|at| !replied_since(session, at))
}

/// Shows `(server, id)` in the list again, however long it was hidden for.
pub fn unhide(s: &mut App, server: &opencode_kit::servers::ServerKey, id: &str) {
    crate::session_menu::preferences::update(s, crate::session_menu::preferences::Kind::Hidden, server, id, false);
    crate::session_menu::preferences::show_again(s, server, id);
}

/// Clears `hiddenUntilReply` for sessions that have replied and marks them unread unless selected.
pub fn prune_replied(s: &mut App) -> bool {
    if !crate::session_menu::preferences::has_hidden_until_reply() {
        return false;
    }
    let stamp = super::reply_prune_stamp(s);
    let nav = s.kernel.slots.untracked(&super::NEW_NAV);
    if nav.reply_prune_stamp.get() == Some(stamp) {
        return false;
    }
    nav.reply_prune_stamp.set(Some(stamp));
    let input = super::cached_or_collect_input(s);
    let mut resurfaced = Vec::new();
    for ses in &input.sessions {
        if let Some(at) = ses.hidden_at
            && replied_since(ses, at)
        {
            let unread = matches!(ses.status, Status::Unread | Status::Failed);
            resurfaced.push((ses.server.clone(), ses.id.clone(), at, unread));
        }
    }
    if resurfaced.is_empty() {
        return false;
    }
    let selected = match &*s.route {
        Route::Session { server, id } => Some((server.clone(), id.clone())),
        _ => None,
    };
    for (srv, id, at, unread) in resurfaced {
        crate::shell::sidebar_sync::replied(&srv, &id, at);
        crate::session_menu::preferences::show_again(s, &srv, &id);
        // The mark reaches every app on the server, so it goes only where the reply itself doesn't
        // show unread: another app may be reading that reply right now.
        // Compare by reference: no per-session `String` clones just to test equality.
        if !unread && selected.as_ref().is_none_or(|(sel_srv, sel_id)| *sel_srv != srv || *sel_id != id) {
            crate::session_menu::unread::set(s, &srv, &id, true);
        }
    }
    let next_stamp = super::reply_prune_stamp(s);
    s.kernel.slots.untracked(&super::NEW_NAV).reply_prune_stamp.set(Some(next_stamp));
    true
}

/// Shows again the sessions whose timed hide ran out (`hidden_until`, minute by minute as the
/// list reads it); `true` when one came back.
pub fn show_expired(s: &mut App) -> bool {
    let now = s.now_minute_ms();
    crate::session_menu::preferences::timed_hide_due(now) && crate::session_menu::preferences::show_expired(s, now)
}
