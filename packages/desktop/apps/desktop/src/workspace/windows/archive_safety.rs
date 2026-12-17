//! Native cross-window readiness and open-family snapshot for auto-archive.

use opencode_kit::servers::ServerKey;

use super::{OPEN, life, open, pending_saved_ids};
use crate::App;

/// Whether another window is deferred, spawning, or registered but has not reported its open
/// tabs and active route yet. Sweeping before it reports could archive a session it restores.
fn other_window_unready(exclude_id: &str) -> bool {
    open::rest_ids().iter().any(|id| id != exclude_id)
        || pending_saved_ids().iter().any(|id| id != exclude_id)
        || OPEN.with(|o| {
            o.borrow()
                .iter()
                .any(|w| w.id != exclude_id && w.life != life::Life::Kept && !w.reported)
        })
}

/// Every `(server, session_id)` open in a tab or active route of another live window, or `None`
/// when another window's open state is not ready yet and the sweep must wait.
pub(crate) fn other_open(s: &App) -> Option<Vec<(ServerKey, String)>> {
    let id = rune::Tracked::untracked(&s.window).id.as_str();
    if other_window_unready(id) {
        return None;
    }
    Some(super::shown::other_windows_all_shown_scoped(id))
}
