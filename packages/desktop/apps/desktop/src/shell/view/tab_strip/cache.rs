//! Narrow O(1) gate and per-strip UID/memo cache for [`super`].
//!
//! Avoids allocating `N` `Tab::uid` `String`s and rebuilding/hashing all `N` `TabMeta` structs on
//! commits where none of the strip's inputs changed, while preserving exact reactive subscriptions
//! for the enclosing `titlebar`/`sidebar` region.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use opencode_kernel::Slot;
use rune::{Spring, Tracked};

use super::super::sidebar;
use crate::App;

type CellVer = (u64, u64);
type PalKey = (usize, u64, bool, bool, bool, u16);

const CAP: usize = 16;

#[inline]
pub(super) fn cell_ver<T>(t: &Tracked<T>) -> CellVer {
    (Tracked::id(t), Tracked::version(t))
}

#[inline]
fn slot_ver<T: 'static>(s: &App, slot: &'static Slot<T>) -> CellVer {
    (s.kernel.slots.cell_id(slot), s.kernel.slots.version(slot))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RequestsExtraVer {
    perm_sent: CellVer,
    settings: CellVer,
    sidebar_inbox: CellVer,
}

/// Narrow O(1) gate key covering every input `compute_tab_meta` and `strip_memo_ver` read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct StripGateKey {
    tabs_ver: u64,
    sessions_ver: CellVer,
    session_states_ver: CellVer,
    projects_ver: CellVer,
    new_worktree_ver: CellVer,
    sandboxes_ver: u64,
    checkout_ver: CellVer,
    running_ver: CellVer,
    inboxes_ver: CellVer,
    requests_ver: CellVer,
    pending_ver: CellVer,
    requests_extra: Option<RequestsExtraVer>,
    menus_ver: CellVer,
    menu_owner_idx: Option<usize>,
    prefs_gen: u64,
    unread_gen: u64,
    sel_ver: Option<CellVer>,
    route_ver: CellVer,
    parked_drafts_ver: u64,
    shown_draft_under_settings: bool,
    routed_on_shelf: bool,
    settings_open: bool,
    vertical: bool,
    track_layout: bool,
    viewport_bits: Option<u32>,
    has_trailing: bool,
    keymap_ver: Option<u64>,
    width_lock_bits: Option<u32>,
    sidebar_w_bits: Option<u32>,
    pal_key: PalKey,
    icons_ver: CellVer,
    scale_bits: u32,
    locale_id: &'static str,
    active_index: Option<usize>,
    switching: bool,
    spring_bits: Option<(u32, u32)>,
    show_hints: bool,
    sel_on: bool,
    sel_mod: bool,
    sel_active: bool,
    hide_avatars: bool,
    can_tear: bool,
    touch_controls: bool,
    hover_none: bool,
}

struct StripMemoHit {
    gate: StripGateKey,
    bare: Vec<bool>,
    labels: Vec<Option<String>>,
    previewed: Option<String>,
    shortcuts: Option<Vec<Option<usize>>>,
    strip_ver: u64,
}

struct StripCacheEntry {
    tabs_cell: u64,
    key: String,
    tabs_ver: u64,
    indices: Vec<usize>,
    nav_ids: Rc<[String]>,
    nav_ids_ver: u64,
    order_ver: u64,
    memo: Option<StripMemoHit>,
}

thread_local! {
    static STRIP_CACHE: RefCell<VecDeque<StripCacheEntry>> = const { RefCell::new(VecDeque::new()) };
}

pub(super) struct LookupHit {
    pub nav_ids: Rc<[String]>,
    pub nav_ids_ver: u64,
    pub order_ver: u64,
    pub strip_ver: Option<u64>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn gate_key(
    s: &App,
    tabs_ver: u64,
    menu_owner_idx: Option<usize>,
    routed_on_shelf: bool,
    settings_open: bool,
    vertical: bool,
    track_layout: bool,
    viewport_bits: Option<u32>,
    has_trailing: bool,
    keymap_ver: Option<u64>,
    width_lock_bits: Option<u32>,
    sidebar_w_bits: Option<u32>,
    pal_key: PalKey,
    icons_ver: CellVer,
    scale_bits: u32,
    locale_id: &'static str,
    active_index: Option<usize>,
    switching: bool,
    spring: Option<Spring>,
    show_hints: bool,
    sel_on: bool,
    sel_mod: bool,
    sel_active: bool,
    hide_avatars: bool,
    can_tear: bool,
    touch_controls: bool,
    hover_none: bool,
) -> StripGateKey {
    let reqs_non_empty = !Tracked::untracked(&s.requests).is_empty();
    StripGateKey {
        tabs_ver,
        sessions_ver: crate::session_cost::sessions_structural_version(s),
        session_states_ver: cell_ver(&s.services.session_states),
        projects_ver: cell_ver(&s.projects),
        new_worktree_ver: slot_ver(s, &crate::new_worktree::NEW_WORKTREE),
        sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
        checkout_ver: cell_ver(s.checkout.tracked()),
        running_ver: cell_ver(&s.running),
        inboxes_ver: cell_ver(&s.inboxes),
        requests_ver: cell_ver(&s.requests),
        pending_ver: cell_ver(&s.pending),
        requests_extra: reqs_non_empty.then(|| RequestsExtraVer {
            perm_sent: slot_ver(s, &crate::permission::PERMISSION_SENT),
            settings: cell_ver(&s.settings),
            sidebar_inbox: cell_ver(s.sidebar_inbox.state_tracked()),
        }),
        menus_ver: slot_ver(s, &crate::session_menu::MENUS),
        menu_owner_idx,
        prefs_gen: crate::session_menu::preferences::current_generation(),
        unread_gen: crate::session_menu::unread::current_generation(),
        sel_ver: sel_on.then(|| slot_ver(s, &sidebar::selection::SIDEBAR_SELECTION)),
        route_ver: cell_ver(&s.route),
        parked_drafts_ver: if vertical { s.kernel.slots.untracked(&crate::restore::RESTORE).parked_drafts_version() } else { 0 },
        shown_draft_under_settings: vertical && settings_open
            && s.kernel.slots.untracked(&crate::restore::RESTORE).shown.as_deref().is_some_and(|sh| !sh.starts_with("draft_"))
            && !Tracked::untracked(&s.composer).text.trim().is_empty(),
        routed_on_shelf,
        settings_open,
        vertical,
        track_layout,
        viewport_bits,
        has_trailing,
        keymap_ver,
        width_lock_bits,
        sidebar_w_bits,
        pal_key,
        icons_ver,
        scale_bits,
        locale_id,
        active_index,
        switching,
        spring_bits: spring.map(|sp| (sp.duration.to_bits(), sp.bounce.to_bits())),
        show_hints,
        sel_on,
        sel_mod,
        sel_active,
        hide_avatars,
        can_tear,
        touch_controls,
        hover_none,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn lookup(
    tabs_cell: u64,
    key: &str,
    tabs_ver: u64,
    indices: &[usize],
    gate: Option<StripGateKey>,
    bare: &[bool],
    labels: &[Option<String>],
    previewed: Option<&str>,
    shortcuts: Option<&[Option<usize>]>,
) -> Option<LookupHit> {
    STRIP_CACHE.with_borrow(|entries| {
        let e = entries.iter().find(|e| {
            e.tabs_cell == tabs_cell
                && e.key.as_str() == key
                && e.tabs_ver == tabs_ver
                && e.indices.as_slice() == indices
        })?;
        let strip_ver = gate.and_then(|g| {
            e.memo
                .as_ref()
                .filter(|m| {
                    m.gate == g
                        && m.bare.as_slice() == bare
                        && m.labels.as_slice() == labels
                        && m.previewed.as_deref() == previewed
                        && m.shortcuts.as_deref() == shortcuts
                })
                .map(|m| m.strip_ver)
        });
        Some(LookupHit {
            nav_ids: Rc::clone(&e.nav_ids),
            nav_ids_ver: e.nav_ids_ver,
            order_ver: e.order_ver,
            strip_ver,
        })
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn store(
    tabs_cell: u64,
    key: &str,
    tabs_ver: u64,
    indices: &[usize],
    nav_ids: &Rc<[String]>,
    nav_ids_ver: u64,
    order_ver: u64,
    ids_from_cache: bool,
    gate: Option<StripGateKey>,
    strip_ver: Option<u64>,
    bare: &[bool],
    labels: &[Option<String>],
    previewed: Option<&str>,
    shortcuts: Option<&[Option<usize>]>,
) {
    let memo = gate.zip(strip_ver).map(|(g, ver)| StripMemoHit {
        gate: g,
        bare: bare.to_vec(),
        labels: labels.to_vec(),
        previewed: previewed.map(str::to_owned),
        shortcuts: shortcuts.map(|v| v.to_vec()),
        strip_ver: ver,
    });
    STRIP_CACHE.with_borrow_mut(|entries| {
        if let Some(e) = entries.iter_mut().find(|e| e.tabs_cell == tabs_cell && e.key.as_str() == key) {
            if !ids_from_cache {
                e.tabs_ver = tabs_ver;
                e.indices.clear();
                e.indices.extend_from_slice(indices);
                e.nav_ids = Rc::clone(nav_ids);
                e.nav_ids_ver = nav_ids_ver;
                e.order_ver = order_ver;
            }
            e.memo = memo;
        } else {
            if entries.len() >= CAP {
                entries.pop_front();
            }
            entries.push_back(StripCacheEntry {
                tabs_cell,
                key: key.to_owned(),
                tabs_ver,
                indices: indices.to_vec(),
                nav_ids: Rc::clone(nav_ids),
                nav_ids_ver,
                order_ver,
                memo,
            });
        }
    });
}

/// Preserves the exact reactive subscriptions `compute_tab_meta` would establish on a full pass so
/// enclosing `titlebar`/`sidebar` regions still invalidate on status, project, or server updates.
pub(super) fn subscribe_hit(s: &App, tabs_len: usize) {
    if tabs_len == 0 {
        return;
    }
    let _ = &*s.checkout;
    let _ = &*s.projects;
    let _ = s.kernel.slots.get(&crate::new_worktree::NEW_WORKTREE);
    let _ = &*s.running;
    let _ = &*s.inboxes;
    let _ = &*s.requests;
    let _ = &*s.pending;
    if !s.requests.is_empty() {
        let _ = s.kernel.slots.get(&crate::permission::PERMISSION_SENT);
        let _ = &*s.settings;
        let _ = &*s.sidebar_inbox;
    }
}

/// Evicts stale-window tab-strip cache entries and shrinks excess capacity on single-window idle
/// rest or periodic maintenance while keeping `active_tabs_cell` warm.
pub(crate) fn rest_trim(active_tabs_cell: u64) {
    STRIP_CACHE.with(|cell| {
        if let Ok(mut entries) = cell.try_borrow_mut() {
            entries.retain_mut(|e| {
                if e.tabs_cell != active_tabs_cell {
                    return false;
                }
                if e.indices.capacity() > e.indices.len().saturating_mul(2).saturating_add(8) {
                    e.indices.shrink_to_fit();
                }
                if let Some(m) = &mut e.memo {
                    if m.bare.capacity() > m.bare.len().saturating_mul(2).saturating_add(8) {
                        m.bare.shrink_to_fit();
                    }
                    if m.labels.capacity() > m.labels.len().saturating_mul(2).saturating_add(8) {
                        m.labels.shrink_to_fit();
                    }
                    if let Some(s) = &mut m.shortcuts
                        && s.capacity() > s.len().saturating_mul(2).saturating_add(8)
                    {
                        s.shrink_to_fit();
                    }
                }
                true
            });
            entries.shrink_to_fit();
        }
    });
}

/// Owned heap bytes retained by the tab-strip TLS UID/memo cache, deduplicating shared
/// `Rc<[String]>` nav-id slices.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    STRIP_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else { return 0 };
        let mut seen_nav = std::collections::HashSet::new();
        entries.iter().fold(
            entries.capacity().saturating_mul(size_of::<StripCacheEntry>()),
            |acc, e| {
                let mut total = acc
                    .saturating_add(e.key.capacity())
                    .saturating_add(e.indices.capacity().saturating_mul(size_of::<usize>()));
                if !e.nav_ids.is_empty()
                    && seen_nav.insert(Rc::as_ptr(&e.nav_ids).cast::<()>().addr())
                {
                    total = total
                        .saturating_add(e.nav_ids.len().saturating_mul(size_of::<String>()))
                        .saturating_add(
                            e.nav_ids
                                .iter()
                                .fold(0usize, |a, s| a.saturating_add(s.capacity())),
                        );
                }
                if let Some(m) = &e.memo {
                    total = total
                        .saturating_add(m.bare.capacity().saturating_mul(size_of::<bool>()))
                        .saturating_add(
                            m.labels
                                .capacity()
                                .saturating_mul(size_of::<Option<String>>()),
                        )
                        .saturating_add(m.labels.iter().fold(0usize, |a, l| {
                            a.saturating_add(l.as_ref().map_or(0, String::capacity))
                        }))
                        .saturating_add(m.previewed.as_ref().map_or(0, String::capacity))
                        .saturating_add(m.shortcuts.as_ref().map_or(0, |v| {
                            v.capacity().saturating_mul(size_of::<Option<usize>>())
                        }));
                }
                total
            },
        )
    })
}
