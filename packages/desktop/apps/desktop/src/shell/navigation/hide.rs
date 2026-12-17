//! Hide-until-reply tracking and automatic resurfacing on reply
//! (`packages/app/src/shell/navigation/hide.ts`, `opencode#67795`).

use opencode_kit::servers::ServerKey;

use super::view_model::{NavSession, Status};
use crate::{App, Route};

/// Re-read the owning server at click time, including for a cached bulk selection.
pub(crate) fn live_activity(s: &mut App, server: &ServerKey, id: &str, fallback: i64) -> i64 {
    crate::servers::runtime::with_server(s, server, |s| {
        s.session_untracked(id)
            .or_else(|| s.inbox_archived().iter().find(|a| a.id == id))
            .map(|i| super::source::session_activity(&s.recent_page, i, s.settings.new_navigation.enabled))
    })
    .flatten()
    .unwrap_or(fallback)
}

pub(crate) fn restore(s: &mut App, server: &ServerKey, id: &str) {
    if s.settings.new_navigation.enabled {
        crate::session_menu::preferences::restore(s, server, id);
    } else {
        crate::session_menu::preferences::show_again(s, server, id);
    }
}

/// The agent replied after `hidden_at`: a request arrived, or activity moved on and it is no longer working.
pub fn replied_since(session: &NavSession, hidden_at: i64) -> bool {
    session.request_since.is_some_and(|t| t > hidden_at)
        || (session.activity > hidden_at && session.status != Status::Working)
}

pub fn is_hidden_until_reply(session: &NavSession, hidden_at: Option<i64>) -> bool {
    hidden_at.is_some_and(|at| !replied_since(session, at))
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
    let enabled = s.settings.new_navigation.enabled;
    let selected = enabled.then(|| super::source::resolve_selected(s)).flatten();
    let mut resurfaced = Vec::new();
    for ses in &input.sessions {
        if let Some(at) = ses.hidden_at
            && replied_since(ses, at)
            && !(enabled && ses.archived)
            && !s.sidebar_inbox.moves.pending(&ses.server, &ses.id)
        {
            let mark = if enabled {
                ses.parent_id.is_none() && !ses.archived && !ses.hidden && selected.as_deref() != Some(ses.key.as_ref())
            } else {
                !matches!(&*s.route, Route::Session { server, id } if *server == ses.server && id == ses.id.as_str())
            };
            resurfaced.push((ses.server.clone(), ses.id.clone(), mark));
        }
    }
    if resurfaced.is_empty() {
        return false;
    }
    for (srv, id, mark) in resurfaced {
        crate::session_menu::preferences::show_again(s, &srv, &id);
        if mark {
            crate::session_menu::unread::set(s, &srv, &id, true);
        }
    }
    let next_stamp = super::reply_prune_stamp(s);
    s.kernel.slots.untracked(&super::NEW_NAV).reply_prune_stamp.set(Some(next_stamp));
    true
}
