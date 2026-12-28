//! What a session row draws from its session: the status mark, the project and the server's name.

use std::borrow::Cow;

use opencode_ui::palette::Pal;
use rune::{El, TextStyle};

use super::super::view_model::{NavServer, SessionRow, Status};
use crate::App;

pub(super) const SUB_META: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

/// The sidebar's status dots (`status_dot`), so switching layouts keeps them.
pub(super) fn status_mark(p: &Pal, st: Status) -> Option<El> {
    use session_view::style::{DOT, Dot, status_dot};
    match st {
        // `ActivityRing`'s 14 (`navigation/row.tsx`).
        Status::Working => Some(session_view::style::activity_ring_sized(p, 14.0)),
        Status::Background => Some(session_view::style::background_glyph(p, 14.0)),
        Status::Approval | Status::Question => Some(status_dot(p, Dot::Attention, DOT)),
        Status::Failed => Some(status_dot(p, Dot::Failed, DOT)),
        Status::Unread => Some(status_dot(p, Dot::Unread, DOT)),
        Status::Idle => None,
    }
}

pub(super) fn session_project<'a>(s: &'a App, sr: &SessionRow) -> Option<std::borrow::Cow<'a, opencode_kit::model::Project>> {
    if sr.session.server != *crate::servers::runtime::active(s) {
        return s
            .checkout
            .parked_project_for_dir(&sr.session.server, sr.session.project_id.as_deref(), &sr.session.directory)
            .map(std::borrow::Cow::Owned);
    }
    if let Some(pid) = sr.session.project_id.as_deref().filter(|id| *id != "global")
        && let Some(proj) = s.project(pid)
    {
        return Some(std::borrow::Cow::Borrowed(proj));
    }
    if let Some(si) = s.session_untracked(&sr.session.id) {
        return s.project_for_session(si).map(std::borrow::Cow::Borrowed);
    }
    if let Some(si) = s.inbox_archived().iter().find(|a| a.id == sr.session.id) {
        return s.project_for_session(si).map(std::borrow::Cow::Borrowed);
    }
    None
}

/// Resolves a session's server display label from the collected `NavServer` list, falling back to
/// `servers::registry::label_of` (which yields display name or stripped address;
/// `packages/app/src/shell/navigation/row.tsx:463`).
pub(super) fn server_name<'a>(s: &App, servers: &'a [NavServer], key: &opencode_kit::servers::ServerKey) -> Cow<'a, str> {
    servers
        .iter()
        .find(|srv| srv.key == *key && !srv.name.is_empty())
        .map_or_else(
            || Cow::Owned(crate::servers::registry::label_of(s, key)),
            |srv| Cow::Borrowed(srv.name.as_str()),
        )
}
