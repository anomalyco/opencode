//! Auto-archive sweep and removal-selection helper for New navigation
//! (`packages/app/src/shell/navigation/archive.ts`, `opencode#67795`).

use std::rc::Rc;

use opencode_feature_settings::new_navigation::AutoArchive;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rustc_hash::{FxHashMap, FxHashSet};

use super::groups::nav_key;
use super::view_model::{ListView, NavSession, Row, Status};
use crate::App;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// `AUTO_ARCHIVE_INTERVAL` (`model.ts`): 15 minutes between periodic auto-archive sweeps.
const AUTO_ARCHIVE_INTERVAL_S: f64 = 15.0 * 60.0;

fn auto_archive_days(setting: AutoArchive) -> Option<i64> {
    match setting {
        AutoArchive::Never => None,
        AutoArchive::Days7 => Some(7),
        AutoArchive::Days30 => Some(30),
    }
}

/// Roots inactive for longer than `auto_archive` whose entire family is idle and not pinned, open, or selected.
pub fn auto_archive_candidates(
    sessions: &[Rc<NavSession>],
    auto_archive: AutoArchive,
    now_ms: i64,
    keep: &FxHashSet<String>,
) -> Vec<(ServerKey, String)> {
    let Some(days) = auto_archive_days(auto_archive) else { return Vec::new() };
    let cutoff = now_ms.saturating_sub(days.saturating_mul(DAY_MS));
    // Keyed by borrowed `(server, parent id)`; a session's own `key` is `nav_key(server, id)`
    // (`source::collect_input`), so looking up `(server, id)` finds the same children without
    // allocating one `nav_key` per subagent.
    let mut children: FxHashMap<(&str, &str), Vec<usize>> = FxHashMap::default();
    for (i, s) in sessions.iter().enumerate() {
        if let Some(pid) = s.parent_id.as_deref() {
            children.entry((s.server.as_str(), pid)).or_default().push(i);
        }
    }
    let mut out = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut seen: FxHashSet<&str> = FxHashSet::default();
    for (idx, root) in sessions.iter().enumerate() {
        if root.parent_id.is_some() || root.archived {
            continue;
        }
        stack.clear();
        stack.push(idx);
        seen.clear();
        let mut eligible = true;
        while let Some(cur) = stack.pop() {
            let s = &sessions[cur];
            if !seen.insert(&s.key) {
                continue;
            }
            if s.activity >= cutoff
                || matches!(s.status, Status::Approval | Status::Question | Status::Working)
                || keep.contains(&*s.key)
            {
                eligible = false;
                break;
            }
            if let Some(kids) = children.get(&(s.server.as_str(), s.id.as_str())) {
                stack.extend(kids.iter().copied());
            }
        }
        if eligible {
            out.push((root.server.clone(), root.id.to_string()));
        }
    }
    out
}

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
            if !s.settings_open() && s.ancestors(id).any(|anc| crate::tabs::session_uid(server, anc) == uid));
    if !is_current {
        return;
    }
    let (_, view) = super::cached_view(s);
    if let Some(next_uid) = next_after_removal(&view, uid) {
        s.nav_select_uid(&next_uid, tx);
    }
}

/// Periodic navigation housekeeping: resurfaces replied hidden sessions and runs auto-archive.
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut changed = super::hide::prune_replied(s);
    let setting = s.settings.new_navigation.auto_archive;
    if setting == AutoArchive::Never || !s.persists() {
        return changed;
    }
    let nav = s.kernel.slots.untracked(&super::NEW_NAV);
    if nav.last_auto_archive.get().is_some_and(|last| now >= last && now - last < AUTO_ARCHIVE_INTERVAL_S) {
        return changed;
    }
    nav.last_auto_archive.set(Some(now));
    let input = super::cached_or_collect_input(s);
    let mut keep: FxHashSet<String> = input.pins.iter().cloned().collect();
    if let Some(sel) = &input.selected {
        keep.insert(sel.clone());
    }
    for t in &s.tabs {
        if !t.is_draft() {
            keep.insert(nav_key(&t.server, &t.id));
        }
    }
    let candidates = auto_archive_candidates(&input.sessions, setting, *s.now_ms, &keep);
    for (srv, id) in candidates {
        crate::servers::runtime::with_server(s, &srv, |s| s.archive_session(&id, tx));
        changed = true;
    }
    changed
}
