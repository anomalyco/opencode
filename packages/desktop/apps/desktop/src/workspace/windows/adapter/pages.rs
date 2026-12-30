//! Desktop-only `sync_shown` stamp/snapshot collector and per-window `Pages` prefetch cache table
//! (`OPEN_PAGES`), kept synchronized with `registry::OPEN`.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
use crate::App;

/// Removes any cached `Pages` weak handles for window `id` (on re-registration or removal).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn remove_window(id: &str) {
    native::remove_window(id);
}

/// Records the `(server, session_id)` entries and active servers this window holds in its open
/// tabs (including drafts), active route, and foreground Home/Settings server (plus its `Pages`
/// prefetch cache handle), so another window's `App::rest` or background list trim never evicts
/// sessions or truncates servers live here (no-op on single-window `wasm32`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn sync_shown(_s: &App) {}

/// Visits user message ids held by every OTHER open window's per-window `Pages` prefetch cache
/// and open fork dialog history buffer (no-op on single-window `wasm32`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn visit_other_windows_cached_user_messages(_exclude_id: &str, _visit: &mut impl FnMut(&str)) {}

/// Whether any OTHER open window has an in-flight or unmerged `Pages` worker read.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn any_other_window_page_work_in_flight(_exclude_id: &str) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::cell::RefCell;

    use opencode_feature_history::fork::history::FetchedRef;
    use opencode_feature_windows::host::ShownContent;
    use opencode_feature_windows::{registry, shown};
    use opencode_kit::servers::ServerKey;
    use rune::Tracked;

    use crate::App;
    use crate::servers::runtime::{self, ShownStamp};
    use crate::session_pages::CacheRef;

    thread_local! {
        /// Desktop-only `Pages` prefetch cache weak handles kept synchronized with `registry::OPEN`.
        static OPEN_PAGES: RefCell<Vec<(String, Vec<CacheRef>)>> = const { RefCell::new(Vec::new()) };
        /// Desktop-only open fork dialog weak handles kept synchronized with `registry::OPEN`.
        static OPEN_FORK: RefCell<Vec<(String, FetchedRef)>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn remove_window(id: &str) {
        OPEN_PAGES.with(|p| p.borrow_mut().retain(|(k, _)| k != id));
        OPEN_FORK.with(|f| f.borrow_mut().retain(|(k, _)| k != id));
    }

    /// Records the `(server, session_id)` entries and active servers this window holds in its open
    /// tabs (including drafts), active route, and foreground Home/Settings server (plus its `Pages`
    /// prefetch cache handle).
    pub fn sync_shown(s: &App) {
        let win = Tracked::untracked(&s.window);
        if win.id.is_empty() {
            return;
        }
        let stamp = ShownStamp {
            window: (Tracked::id(&s.window), Tracked::version(&s.window)),
            tabs: (Tracked::id(&s.tabs), Tracked::version(&s.tabs)),
            desired: runtime::desired_stamp(s),
            checkout: (Tracked::id(s.checkout.tracked()), s.checkout.version()),
            swap_gen: runtime::swap_gen(),
            pages: (Tracked::id(&s.pages), Tracked::version(&s.pages)),
            fork: s.kernel.slots.try_tracked(&crate::fork::FORK).map_or((0, 0), |f| (Tracked::id(f), Tracked::version(f))),
            // `windows::register` unconditionally calls `focused(id)`, bumping `FOCUSES` whenever an
            // `Open` entry is replaced with a fresh `reported: false, shown_stamp: 0` record.
            focus_gen: registry::focus_gen(),
            splits: s.kernel.slots.version(&crate::view::splits::SPLITS),
        };
        let slot = s.kernel.slots.try_untracked(&runtime::TURN_STAMP);
        let prev = slot.and_then(|c| c.shown.get());
        if prev == Some(stamp) {
            return;
        }
        let Some(fresh) = shown::is_shown_fresh(&win.id) else {
            return;
        };
        let pages_changed = prev.is_none_or(|p| {
            p.window != stamp.window
                || p.pages != stamp.pages
                || p.checkout != stamp.checkout
                || p.swap_gen != stamp.swap_gen
        });
        let fork_changed = prev.is_none_or(|p| p.window != stamp.window || p.fork != stamp.fork);
        if fresh || fork_changed {
            let next = s.kernel.slots.try_untracked(&crate::fork::FORK).and_then(crate::fork::ForkState::fetched_ref);
            OPEN_FORK.with(|f| {
                let mut f = f.borrow_mut();
                match next {
                    Some(r) => {
                        if let Some((_, entry)) = f.iter_mut().find(|(id, _)| id == &win.id) {
                            *entry = r;
                        } else {
                            f.push((win.id.clone(), r));
                        }
                    }
                    None => f.retain(|(id, _)| id != &win.id),
                }
            });
        }
        let content_changed = prev.is_none_or(|p| {
            p.window != stamp.window
                || p.tabs != stamp.tabs
                || p.desired != stamp.desired
                || p.splits != stamp.splits
                || p.checkout != stamp.checkout
                || p.swap_gen != stamp.swap_gen
        });
        if fresh || pages_changed {
            let needs_pages = OPEN_PAGES.with(|p| {
                p.borrow()
                    .iter()
                    .find(|(id, _)| id == &win.id)
                    .is_none_or(|(_, refs)| !runtime::same_cache_refs(s, refs))
            });
            if needs_pages {
                let refs = runtime::all_cache_refs(s);
                OPEN_PAGES.with(|p| {
                    let mut p = p.borrow_mut();
                    if let Some((_, entry)) = p.iter_mut().find(|(id, _)| id == &win.id) {
                        *entry = refs;
                    } else {
                        p.push((win.id.clone(), refs));
                    }
                });
            }
        }
        let content = (fresh || content_changed).then(|| {
            let desired = runtime::desired(s);
            let checked_out = s.checkout.active_untracked();
            let mut shown_list = Vec::new();
            let mut servers = Vec::new();
            let push_server = |servers: &mut Vec<ServerKey>, srv: &ServerKey| {
                if !servers.iter().any(|k| runtime::same_peer_key(k, srv)) {
                    servers.push(srv.clone());
                }
            };
            push_server(&mut servers, &desired);
            push_server(&mut servers, checked_out);
            for t in Tracked::untracked(&s.tabs) {
                push_server(&mut servers, &t.server);
                if !t.is_draft() {
                    shown_list.push((t.server.clone(), t.id.clone()));
                }
            }
            for id in crate::view::splits::previews(s, checked_out) {
                if !shown_list.iter().any(|(srv, sid)| srv == checked_out && sid == id) {
                    shown_list.push((checked_out.clone(), id.to_owned()));
                }
            }
            let active_session = match Tracked::untracked(&s.route) {
                crate::Route::Session { server, id } => {
                    push_server(&mut servers, server);
                    if !shown_list.iter().any(|(srv, sid)| srv == server && sid == id) {
                        shown_list.push((server.clone(), id.clone()));
                    }
                    Some((server.clone(), id.clone()))
                }
                _ => None,
            };
            ShownContent { active_session, shown: shown_list, servers }
        });
        if shown::apply_shown_update(&win.id, stamp.desired.settings_open || win.is_settings(), content)
            && let Some(c) = slot
        {
            c.shown.set(Some(stamp));
        }
    }

    /// Visits user message ids held by every OTHER open window's per-window `Pages` prefetch cache
    /// and open fork dialog history buffer.
    pub fn visit_other_windows_cached_user_messages(exclude_id: &str, visit: &mut impl FnMut(&str)) {
        OPEN_PAGES.with(|p| {
            for (id, pages) in p.borrow().iter() {
                if id != exclude_id {
                    for cache in pages {
                        cache.visit_user_message_ids(visit);
                    }
                }
            }
        });
        OPEN_FORK.with(|f| {
            for (id, fork_ref) in f.borrow().iter() {
                if id != exclude_id {
                    fork_ref.visit_user_message_ids(visit);
                }
            }
        });
    }

    /// Whether any OTHER open window has an in-flight or unmerged `Pages` worker read.
    pub(crate) fn any_other_window_page_work_in_flight(exclude_id: &str) -> bool {
        OPEN_PAGES.with(|p| {
            p.borrow()
                .iter()
                .filter(|(id, _)| id != exclude_id)
                .flat_map(|(_, pages)| pages.iter())
                .any(CacheRef::has_in_flight_work)
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::any_other_window_page_work_in_flight;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{sync_shown, visit_other_windows_cached_user_messages};
