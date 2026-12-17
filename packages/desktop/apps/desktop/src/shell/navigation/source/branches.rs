//! Memoized active-server git branch directory collection for New navigation rows
//! (`packages/app/src/shell/navigation/sidebar.tsx`, `opencode#69105`).

use std::rc::{Rc, Weak};

use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

use super::super::view_model::{ListView, Row};
use crate::App;

pub(super) struct BranchSyncMark {
    view: Weak<ListView>,
    server: ServerKey,
    branches_id: (u64, u64),
    live: bool,
    enabled: bool,
}

/// The owning server connection for a rendered row's server key, if it has a live endpoint.
/// Remote entries stay scoped to their own Server handle: metadata is fetched through that
/// server, never by reading another machine's directory path locally.
fn owner_server(s: &App, key: &ServerKey) -> Option<opencode_kit::client::Server> {
    #[cfg(target_arch = "wasm32")]
    let _ = s;
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(server) = crate::servers::runtime::live_server_for_key(s, key) {
        return Some(server);
    }
    crate::servers::runtime::listed()
        .into_iter()
        .find(|entry| entry.key == *key && !entry.signed_out)
        .map(|entry| entry.server)
        .or_else(|| key.is_sidecar().then(crate::servers::runtime::own_server).flatten())
}

/// Directories of rendered New navigation session rows that need git branches loaded when the
/// active row layout displays `RowItem::Branch`
/// (`packages/app/src/shell/navigation/sidebar.tsx`, `opencode#69105`). Enabled navigation
/// coordinates owner-server lookups for every rendered row's server while keeping the active-only
/// directory path and hover-prefetch guard unchanged when off.
///
/// Stateful per-window memoization for `inbox_model::poll`: remembers the last synced
/// `Weak<ListView>` + server/branches identity in `SessionCache`. On repeated polls of the same
/// snapshot, returns `Vec::new()` when `branches` is quiet, or a single empty-string sentinel
/// (`vec![String::new()]`, skipped by `Branches::needs_observe`) when `!branches.is_quiet(...)`
/// so `inbox_model::poll` still calls `sync_branches` to drain landed results and retries without
/// re-cloning every row directory.
pub(crate) fn branch_dirs(s: &App) -> Vec<String> {
    use opencode_feature_settings::new_navigation::NavMode;
    use opencode_feature_settings::row_layout::RowItem;
    if s.settings.new_navigation.mode != NavMode::Sessions {
        return Vec::new();
    }
    let shows_branch = s
        .settings
        .new_navigation
        .shown_layout()
        .is_some_and(|l| [&l.line1, &l.line2, &l.line3].into_iter().any(|lane| lane.contains(&RowItem::Branch)));
    if !shows_branch {
        return Vec::new();
    }
    let enabled = s.settings.new_navigation.enabled;
    let nav_state = s.kernel.slots.untracked(&super::super::NEW_NAV);
    let server = crate::servers::runtime::active(s);
    let branches = rune::Tracked::untracked(&s.sidebar_inbox.branches);
    let source = rune::Tracked::untracked(&s.source);
    // Read the already-cached `ListView` from the last rendered sidebar frame rather than
    // triggering a full multi-server `super::cached_view(s)` projection inside `poll.react_shell`.
    let Some(view) = nav_state.view_cache.borrow().as_ref().map(|c| Rc::clone(&c.list)) else {
        return if branches.is_quiet(server, source, *s.clock) {
            Vec::new()
        } else {
            vec![String::new()]
        };
    };
    let branches_id = (rune::Tracked::id(&s.sidebar_inbox.branches), branches.version().0);
    let live = matches!(source, crate::Source::Live { .. });
    let mut cache = nav_state.session_cache.borrow_mut();
    let already_synced = cache.last_branch_sync.as_ref().is_some_and(|prev| {
        prev.view.strong_count() > 0
            && std::ptr::eq(prev.view.as_ptr(), Rc::as_ptr(&view))
            && prev.server == *server
            && prev.branches_id == branches_id
            && prev.live == live
            && prev.enabled == enabled
    });
    if already_synced {
        // Keep `inbox_model::poll` pumping `sync_branches` while background branch loads,
        // retries, or landed results are pending, without cloning every row directory.
        return if branches.is_quiet(server, source, *s.clock) {
            Vec::new()
        } else {
            vec![String::new()]
        };
    }
    cache.last_branch_sync = Some(BranchSyncMark {
        view: Rc::downgrade(&view),
        server: server.clone(),
        branches_id,
        live,
        enabled,
    });
    drop(cache);
    if enabled {
        let mut by_server: FxHashMap<ServerKey, Vec<String>> = FxHashMap::default();
        for section in &view.sections {
            for row in &section.rows {
                if let Row::Session(sr) = row {
                    by_server
                        .entry(sr.session.server.clone())
                        .or_default()
                        .push(sr.session.directory.to_string());
                }
            }
        }
        for (key, dirs) in by_server {
            if let Some(handle) = owner_server(s, &key) {
                branches.request_owner_dirs(&key, handle, dirs);
            }
        }
        return if branches.is_quiet(server, source, *s.clock) {
            Vec::new()
        } else {
            vec![String::new()]
        };
    }
    view.sections
        .iter()
        .flat_map(|sec| sec.rows.iter())
        .filter_map(|r| match r {
            Row::Session(sr) if sr.session.server == *server => Some(sr.session.directory.to_string()),
            _ => None,
        })
        .collect()
}