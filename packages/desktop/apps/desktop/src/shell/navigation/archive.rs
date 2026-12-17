//! Auto-archive sweep and removal-selection helper for New navigation
//! (`packages/app/src/shell/navigation/archive.ts`, `opencode#67795`).

use std::rc::Rc;

use opencode_feature_settings::new_navigation::{AutoArchive, NavMode};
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

/// Whether this window has finished loading enough state for a safe auto-archive sweep:
/// the active server has landed its first reads and has an open write queue, and stored tabs,
/// settings and any imported profile seed have settled.
fn window_ready(s: &App) -> bool {
    let active = crate::servers::runtime::active(s);
    matches!(
        rune::Tracked::untracked(&s.launch).phase(active.as_str()),
        Some(crate::launch::Phase::Connected)
    ) && matches!(
        rune::Tracked::untracked(&s.source),
        crate::Source::Live { requests: Some(_), writes: Some(_), .. }
    ) && crate::storage::is_ready()
        && !crate::storage::seed_deferred()
}

/// Sidebar auto-archive is a production preference independent of the navigation experiment.
fn sweep_eligible(s: &App) -> bool {
    s.settings.new_navigation.auto_archive != AutoArchive::Never
        && s.settings.new_navigation.mode == NavMode::Sessions
        && s.persists()
        && window_ready(s)
}

#[cfg(target_arch = "wasm32")]
fn other_open(s: &App) -> Option<Vec<(ServerKey, String)>> {
    crate::windows::web_archive::other_open(s)
}

#[cfg(not(target_arch = "wasm32"))]
fn other_open(s: &App) -> Option<Vec<(ServerKey, String)>> {
    crate::windows::archive_safety::other_open(s)
}

/// Parses a nav key (`<server>\0<id>`) into the owning server and session id. Draft keys are
/// ignored; a malformed non-draft key returns false so the caller can fail closed.
fn push_keep_pair(pairs: &mut Vec<(ServerKey, String)>, key: &str) -> bool {
    if let Some((server, id)) = key.split_once('\0') {
        if server.is_empty() || id.is_empty() {
            return false;
        }
        pairs.push((ServerKey::new(server), id.to_owned()));
        return true;
    }
    key.starts_with("draft:")
}

/// Walks `id`'s true parent chain from the owning server's SessionInfo (and remembered parent
/// state), inserting every ancestor key into `keep`. Returns false when the chain cannot be
/// resolved to a root or a known-missing session, so that server's candidates can be skipped.
fn resolve_chain_on_server(s: &App, server: &ServerKey, id: &str, keep: &mut FxHashSet<String>) -> bool {
    let mut chain: Vec<String> = Vec::with_capacity(4);
    let mut cur = id.to_owned();
    for _ in 0..32 {
        if chain.iter().any(|seen| seen == &cur) {
            return false;
        }
        chain.push(cur.clone());
        keep.insert(nav_key(server, &cur));
        let (has_info, parent) = match s.session_untracked(&cur) {
            Some(info) => (true, info.parent.as_deref().filter(|p| !p.is_empty()).map(str::to_owned)),
            None => (
                false,
                crate::session_state::known_parent_here(s, &cur)
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned),
            ),
        };
        match parent {
            Some(parent) => {
                if parent == cur || chain.iter().any(|seen| seen == &parent) {
                    return false;
                }
                keep.insert(nav_key(server, &parent));
                cur = parent;
            }
            None => {
                return has_info
                    || crate::session_state::is_missing(s, &cur)
                    || s.inbox_archived().iter().any(|a| a.id.as_str() == cur.as_str());
            }
        }
    }
    false
}

/// Fallback for a server checkout that is unavailable: resolve the chain from the collected
/// projection. False means that projection did not reach a root for this key.
fn resolve_chain_from_projection(
    by_key: &FxHashMap<&str, &NavSession>,
    server: &ServerKey,
    id: &str,
    keep: &mut FxHashSet<String>,
) -> bool {
    let mut chain: Vec<String> = Vec::with_capacity(4);
    let mut cur = id.to_owned();
    for _ in 0..32 {
        if chain.iter().any(|seen| seen == &cur) {
            return false;
        }
        chain.push(cur.clone());
        let key = nav_key(server, &cur);
        keep.insert(key.clone());
        let Some(session) = by_key.get(key.as_str()) else { return false };
        let Some(parent_id) = session.parent_id.as_deref().filter(|p| !p.is_empty()) else { return true };
        let parent = parent_id.to_owned();
        if parent == cur || chain.iter().any(|seen| seen == &parent) {
            return false;
        }
        keep.insert(nav_key(server, &parent));
        cur = parent;
    }
    false
}

/// Resolves ancestors for every kept session (pins, selection, local tabs/route, open sessions
/// in sibling windows) from its owning server's SessionInfo, falling back to the projection.
/// Servers whose kept keys cannot be resolved are skipped for this sweep; other servers still
/// archive.
fn close_keep_families(
    s: &mut App,
    sessions: &[Rc<NavSession>],
    keep: &mut FxHashSet<String>,
    pairs: &[(ServerKey, String)],
) -> FxHashSet<ServerKey> {
    let by_key: FxHashMap<&str, &NavSession> = sessions.iter().map(|s| (&*s.key, &**s)).collect();
    let mut by_server: FxHashMap<ServerKey, Vec<String>> = FxHashMap::default();
    for (server, id) in pairs {
        by_server.entry(server.clone()).or_default().push(id.clone());
    }
    let mut blocked = FxHashSet::default();
    for (server, ids) in by_server {
        let server_results = crate::servers::runtime::with_server_no_snap(s, &server, |s| {
            ids.iter()
                .map(|id| resolve_chain_on_server(s, &server, id, &mut *keep))
                .collect::<Vec<_>>()
        });
        let results = server_results.unwrap_or_else(|| vec![false; ids.len()]);
        let mut unresolved = false;
        for (id, resolved) in ids.iter().zip(results) {
            if !resolved && !resolve_chain_from_projection(&by_key, &server, id, &mut *keep) {
                unresolved = true;
            }
        }
        if unresolved {
            blocked.insert(server);
        }
    }
    blocked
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
            // Old unread/failed rows stay eligible; pending requests, running families and
            // approval/question attention keep the whole family.
            if s.activity >= cutoff
                || s.running_children > 0
                || s.request_since.is_some()
                || s.run_since.is_some()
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
    // Publish this window's open rows in every mode/setting (even while ineligible) so sibling
    // web tabs can protect them; the same eligibility gates the sweep and web sweeper election.
    let eligible = sweep_eligible(s);
    #[cfg(target_arch = "wasm32")]
    crate::windows::web_archive::sync(s, eligible);
    let mut changed = super::hide::prune_replied(s);
    let setting = s.settings.new_navigation.auto_archive;
    if !eligible {
        return changed;
    }
    let nav = s.kernel.slots.untracked(&super::NEW_NAV);
    if nav.last_auto_archive.get().is_some_and(|last| now >= last && now - last < AUTO_ARCHIVE_INTERVAL_S) {
        return changed;
    }
    // Native: None while another window is deferred, spawning, or registered but unreported.
    // Web: None until the shared open-sessions store is ready to decide which tab sweeps.
    let Some(other_windows) = other_open(s) else { return changed };
    nav.last_auto_archive.set(Some(now));
    let input = super::cached_or_collect_input(s);
    let mut keep: FxHashSet<String> = input.pins.iter().cloned().collect();
    let mut keep_pairs: Vec<(ServerKey, String)> = Vec::new();
    let mut malformed = false;
    for key in &input.pins {
        malformed |= !push_keep_pair(&mut keep_pairs, key);
    }
    if let Some(sel) = &input.selected {
        keep.insert(sel.clone());
        malformed |= !push_keep_pair(&mut keep_pairs, sel);
    }
    if let crate::Route::Session { server, id } = rune::Tracked::untracked(&s.route) {
        keep.insert(nav_key(server, id));
        keep_pairs.push((ServerKey::new(server.as_str()), id.clone()));
    }
    for t in &s.tabs {
        if !t.is_draft() {
            keep.insert(nav_key(&t.server, &t.id));
            keep_pairs.push((t.server.clone(), t.id.to_string()));
        }
    }
    for (srv, id) in other_windows {
        keep.insert(nav_key(&srv, &id));
        keep_pairs.push((srv, id));
    }
    // Internal nav keys always carry their server; a malformed one cannot be attributed to a
    // family, so fail closed for this sweep instead of archiving blind.
    if malformed {
        return changed;
    }
    let blocked_servers = close_keep_families(s, &input.sessions, &mut keep, &keep_pairs);
    let candidates = auto_archive_candidates(&input.sessions, setting, *s.now_ms, &keep);
    for (srv, id) in candidates {
        if blocked_servers.contains(&srv) {
            continue;
        }
        // Parked servers whose first reads have not connected still have stale/no snapshots.
        if !matches!(
            rune::Tracked::untracked(&s.launch).phase(srv.as_str()),
            Some(crate::launch::Phase::Connected)
        ) {
            continue;
        }
        if crate::servers::runtime::with_server(s, &srv, |s| s.archive_session(&id, tx)).is_some() {
            changed = true;
        }
    }
    changed
}
