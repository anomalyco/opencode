//! Removal-selection helper for New navigation
//! (`packages/app/src/shell/navigation/archive.ts`, `opencode#67795`).

use rune::Tx;
use rustc_hash::FxHashMap;

use super::view_model::{ListView, Row};
use crate::App;


/// What UID to select when `uid` leaves the list: the next row at `<= depth`, else the one before.
pub fn next_after_removal(view: &ListView, uid: &str) -> Option<String> {
    let idx = view.order.iter().position(|u| u == uid)?;
    let mut depths: FxHashMap<&str, usize> = FxHashMap::default();
    for sec in &view.sections {
        for row in &sec.rows {
            let d = match row { Row::Draft(_) => 0, Row::Session(s) => s.depth };
            depths.insert(row.uid(), d);
        }
    }
    let depth = depths.get(uid).copied().unwrap_or(0);
    view.order[idx + 1..]
        .iter()
        .find(|u| depths.get(u.as_str()).copied().unwrap_or(0) <= depth)
        .cloned()
        .or_else(|| idx.checked_sub(1).and_then(|i| view.order.get(i).cloned()))
}

/// Lets a sidebar action's row moves (a pin, an archive, a status change) ride the list's
/// springs, unless the action switched the open page away from `before`: that switch, and the
/// list with it, land at once (the 0 ms switch).
pub fn animate_unless_switched(s: &App, before: &crate::Route, tx: &mut Tx) {
    if *s.route == *before {
        tx.animated();
    }
}

/// If `uid` (or one of its subagent descendants) is the currently selected row, moves selection
/// to the next surviving row first.
pub fn select_next_if_current(s: &mut App, uid: &str, tx: &mut Tx) {
    let is_current = s.nav_current().as_deref() == Some(uid)
        || matches!(&*s.route, crate::Route::Session { server, id }
            if !s.settings_open() && s.ancestors(id).any(|anc| super::cached_view(s).0.visible_uid(server, anc) == uid));
    if !is_current {
        return;
    }
    let (_, view) = super::cached_view(s);
    if let Some(next_uid) = next_after_removal(&view, uid) {
        s.nav_select_uid(&next_uid, tx);
    }
}

/// Periodic navigation housekeeping: places the open session (`Placed`) and resurfaces hidden
/// sessions that replied or whose time ran out, their rows moving on the list's springs.
pub fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    // A held key stepping through the list places each session it opens at once, so rows don't
    // fade out from under the keyboard on every step (`OpenMode::RapidRepeat`).
    let placed = crate::session::meta::open::repeating(s) && super::place_open(s);
    let moved = super::list::animate_moves(s, tx, |s, _| {
        let placed = super::place_open(s);
        let replied = super::hide::prune_replied(s);
        let expired = super::hide::show_expired(s);
        placed || replied || expired
    });
    placed || moved
}
