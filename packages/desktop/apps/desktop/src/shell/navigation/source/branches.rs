//! Memoized active-server git branch directory collection for New navigation rows
//! (`packages/app/src/shell/navigation/sidebar.tsx`, `opencode#69105`).

use std::rc::{Rc, Weak};

use opencode_kit::servers::ServerKey;

use super::super::view_model::{ListView, Row};
use crate::App;

pub(super) struct BranchSyncMark {
    view: Weak<ListView>,
    server: ServerKey,
    branches_id: (u64, u64),
    live: bool,
}

/// Directories of rendered New navigation session rows on the active server that need git branches
/// loaded when the active row layout displays `RowItem::Branch`
/// (`packages/app/src/shell/navigation/sidebar.tsx`, `opencode#69105`).
///
/// Stateful per-window memoization for `inbox_model::poll`: returns `(has_candidate, uncached_dirs)`
/// and remembers the last synced `Weak<ListView>` + server/branches identity in `SessionCache`. On
/// repeated polls of the same snapshot (or before a `ListView` exists), returns
/// `(!branches.is_quiet(...), Vec::new())` with zero heap allocations so `inbox_model::poll` still
/// calls `sync_branches` to drain landed results and retries without allocating a sentinel or
/// re-cloning row directories. On a new snapshot, filters via `needs_observe` before cloning each
/// directory and keeps `has_candidate` true while `!branches.is_quiet(...)`.
pub(crate) fn branch_dirs(s: &App, needs_observe: impl Fn(&ServerKey, &str) -> bool) -> (bool, Vec<String>) {
    use opencode_feature_settings::row_layout::RowItem;
    if !s.settings.new_navigation.recent_list() {
        return (false, Vec::new());
    }
    let shows_branch = s
        .settings
        .new_navigation
        .shown_layout()
        .is_some_and(|l| [&l.line1, &l.line2, &l.line3].into_iter().any(|lane| lane.contains(&RowItem::Branch)));
    if !shows_branch {
        return (false, Vec::new());
    }
    let nav_state = s.kernel.slots.untracked(&super::super::NEW_NAV);
    let server = crate::servers::runtime::active(s);
    let branches = rune::Tracked::untracked(&s.sidebar_inbox.branches);
    let source = rune::Tracked::untracked(&s.source);
    // Read the already-cached `ListView` from the last rendered sidebar frame rather than
    // triggering a full multi-server `super::cached_view(s)` projection inside `poll.react_shell`.
    let Some(view) = nav_state.view_cache.borrow().as_ref().map(|c| Rc::clone(&c.list)) else {
        return (!branches.is_quiet(server, source, *s.clock), Vec::new());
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
    });
    if already_synced {
        // Keep `inbox_model::poll` pumping `sync_branches` while background branch loads,
        // retries, or landed results are pending, without cloning every row directory.
        return (!branches.is_quiet(server, source, *s.clock), Vec::new());
    }
    cache.last_branch_sync = Some(BranchSyncMark {
        view: Rc::downgrade(&view),
        server: server.clone(),
        branches_id,
        live,
    });
    drop(cache);
    let uncached_dirs: Vec<String> = view
        .sections
        .iter()
        .flat_map(|sec| sec.rows.iter())
        .filter_map(|r| match r {
            Row::Session(sr) if sr.session.server == *server && needs_observe(server, sr.session.directory.as_str()) => {
                Some(sr.session.directory.to_string())
            }
            _ => None,
        })
        .collect();
    let has_candidate = !uncached_dirs.is_empty() || !branches.is_quiet(server, source, *s.clock);
    (has_candidate, uncached_dirs)
}