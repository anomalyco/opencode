//! Bounded per-window untracked cache for `App::panel_root`, invalidated on
//! `(tabs_id, tabs_ver, sessions_lineage_ver, server_key)`.

use std::cell::RefCell;

use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

use crate::App;

const MAX_PANEL_ROOT_CACHE_ENTRIES: usize = 256;

#[derive(Clone, PartialEq, Eq)]
struct PanelRootCacheKey {
    tabs_id: u64,
    tabs_ver: u64,
    sessions_lineage_ver: (u64, u64),
    server_key: ServerKey,
}

#[derive(Clone, Copy)]
enum CachedPanelRoot {
    SelfId,
    TabIndex(usize),
}

#[derive(Default)]
struct PanelRootCacheInner {
    key: Option<PanelRootCacheKey>,
    entries: FxHashMap<Box<str>, CachedPanelRoot>,
}

/// Bounded per-window untracked cache for `App::panel_root`.
#[derive(Default)]
pub(crate) struct PanelRootCache(RefCell<PanelRootCacheInner>);

pub(crate) static PANEL_ROOT_CACHE: Slot<PanelRootCache> = Slot::new();

impl PanelRootCache {
    /// Approximate heap bytes retained by the cache table and boxed session-ID keys.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn retained_bytes(&self) -> usize {
        let cache = self.0.borrow();
        let mut total = cache
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(Box<str>, CachedPanelRoot)>() + 1);
        for k in cache.entries.keys() {
            total = total.saturating_add(k.len());
        }
        total
    }
}

/// Shrinks or clears `PANEL_ROOT_CACHE` with hysteresis on active/maintenance/rest sweeps.
pub(crate) fn trim_panel_root_cache(app: &App, clear_entries: bool) {
    let Some(slot) = app.kernel.slots.try_untracked(&PANEL_ROOT_CACHE) else {
        return;
    };
    let mut cache = slot.0.borrow_mut();
    if clear_entries {
        cache.entries.clear();
        cache.key = None;
    }
    let target = cache.entries.len().max(32);
    if cache.entries.capacity() > target.saturating_mul(2) {
        cache.entries.shrink_to(target);
    }
}

/// Resolves `App::panel_root` using `PANEL_ROOT_CACHE` while preserving `checkout` and `tabs`
/// `Tracked` subscriptions.
pub(super) fn resolve<'a>(app: &'a App, sid: &'a str) -> &'a str {
    let server = crate::servers::runtime::active(app);
    let tabs = &*app.tabs;
    let tab_idx = |id: &str| {
        tabs.iter()
            .position(|t| t.id == id && !t.is_draft() && t.server == *server)
    };
    let held_page_tab = matches!(
        rune::Tracked::untracked(&app.launch).page_tab,
        crate::launch::saved::page_tab::PageTab::Held { .. }
    );
    if held_page_tab {
        if tab_idx(sid).is_some() {
            return sid;
        }
        let root = crate::launch::saved::page_tab::root_of(app, sid);
        return if root != sid && let Some(idx) = tab_idx(root) {
            tabs[idx].id.as_str()
        } else {
            sid
        };
    }
    let tabs_id = rune::Tracked::id(&app.tabs);
    let tabs_ver = rune::Tracked::version(&app.tabs);
    let sessions_lineage_ver = crate::session_cost::sessions_lineage_version(app);
    let cache_slot = app.kernel.slots.try_untracked(&PANEL_ROOT_CACHE);
    if let Some(slot) = cache_slot {
        let mut cache = slot.0.borrow_mut();
        let key_matches = cache.key.as_ref().is_some_and(|k| {
            k.tabs_id == tabs_id
                && k.tabs_ver == tabs_ver
                && k.sessions_lineage_ver == sessions_lineage_ver
                && k.server_key == *server
        });
        if !key_matches {
            cache.entries.clear();
            if cache.entries.capacity() > 64 {
                cache.entries.shrink_to(32);
            }
            cache.key = Some(PanelRootCacheKey {
                tabs_id,
                tabs_ver,
                sessions_lineage_ver,
                server_key: server.clone(),
            });
        } else if let Some(&hit) = cache.entries.get(sid) {
            return match hit {
                CachedPanelRoot::SelfId => sid,
                CachedPanelRoot::TabIndex(idx) => tabs.get(idx).map_or(sid, |t| t.id.as_str()),
            };
        }
    }
    // A tab's own session, the usual page, with no look at its family.
    let (cached, resolved) = if tab_idx(sid).is_some() {
        (CachedPanelRoot::SelfId, sid)
    } else {
        let root = crate::launch::saved::page_tab::root_of(app, sid);
        if root != sid && let Some(idx) = tab_idx(root) {
            (CachedPanelRoot::TabIndex(idx), tabs[idx].id.as_str())
        } else {
            (CachedPanelRoot::SelfId, sid)
        }
    };
    if let Some(slot) = cache_slot {
        let mut cache = slot.0.borrow_mut();
        if cache.entries.len() >= MAX_PANEL_ROOT_CACHE_ENTRIES {
            cache.entries.clear();
            cache.entries.shrink_to(64);
        }
        cache.entries.insert(Box::from(sid), cached);
    }
    resolved
}