//! Cached side-region projection from panel providers and stored per-session tabs.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::host::PanelsHost;
use crate::tabs::{SessionTabs, panel_key, session_tab_pane};
use crate::width::side_wide;
use crate::{PanelSessionCtx, SessionPane};

use super::{ResolvedEntry, ResolvedRegion, SideState, all_panels};

/// Returns the last cached `ResolvedRegion` stored on `side` without re-entering providers or
/// subscribing the caller to `Tracked` reads (`None` before the first build or while borrowed).
pub fn peek_resolved_side_region(side: &SideState) -> Option<Rc<ResolvedRegion>> {
    side.resolved
        .try_borrow()
        .ok()
        .and_then(|c| c.as_ref().and_then(|(_, _, r)| r.clone()))
}

/// The routed session's side region: its tabs from every panel's provider, in strip order.
///
/// Asking every provider (each plugin's `list`) costs a view about 100 us, and views and
/// handlers ask several times a frame: the last answer stands while the plugins' surfaces,
/// untracked inputs (locale, narrow mode, lazy icon packs), and the `Tracked` state it read are as
/// they were, as a region's would. A region that asks gets those reads either way.
pub fn resolve_side_region(host: &dyn PanelsHost) -> Option<Rc<ResolvedRegion>> {
    let mut h = DefaultHasher::new();
    let root_sid = host.panel_session_id();
    let view_sid = host.active_session_id();
    let view_dir = view_sid.and_then(|id| host.session_directory(id));
    let root_dir = if root_sid == view_sid { view_dir } else { root_sid.and_then(|id| host.session_directory(id)) };
    let view_proj = view_sid.and_then(|id| host.session_project_id_str(id));
    let root_proj = if root_sid == view_sid {
        view_proj
    } else {
        root_sid.and_then(|id| host.session_project_id_str(id))
    };
    (
        host.plugin_surfaces_version(),
        opencode_i18n::locale().id(),
        host.narrow(),
        rune_theme_opencode::file_icons::has_registered_pack(),
        rune_theme_opencode::provider_icons::has_registered_pack(),
        root_sid,
        view_sid,
        view_dir,
        root_dir,
        view_proj,
        root_proj,
    )
        .hash(&mut h);
    let key = h.finish();
    {
        let cache = host.side().resolved.borrow();
        if let Some((version, read, region)) = &*cache
            && *version == key
            && !read.changed()
        {
            read.read();
            return region.clone();
        }
    }
    let (region, read) = rune::tracked_reads(|| resolve_side_region_now(host).map(Rc::new));
    let mut cache = host.side().resolved.borrow_mut();
    let keys_changed = match (cache.as_ref().and_then(|(_, _, r)| r.as_deref()), region.as_deref()) {
        (Some(prev), Some(next)) => {
            prev.session_id != next.session_id
                || prev.entries.len() != next.entries.len()
                || prev.entries.iter().zip(&next.entries).any(|(a, b)| a.key != b.key)
        }
        (None, None) => false,
        _ => true,
    };
    *cache = Some((key, read, region.clone()));
    if keys_changed {
        host.side().resolved_gen.set(host.side().resolved_gen.get().wrapping_add(1));
    }
    region
}

fn resolve_side_region_now(host: &dyn PanelsHost) -> Option<ResolvedRegion> {
    // The strip is the root's; its panels list and draw for the routed session, as Desktop's
    // `layout.tabs(panelKey)` beside `panelInput(view)` (`session-layout.ts`, `panels.tsx`).
    let session_id = host.panel_session_id()?.to_owned();
    let view_session = host.active_session_id()?.to_owned();
    Some(resolve_side_region_for(host, session_id, view_session, true))
}

/// Resolves `session_id`'s strip and entries for `view_session` without touching the foreground
/// region cache; when `include_launchers` is false, skips launcher enumeration and wide-mode
/// queries so background lookups do not wake dormant plugins or inspect foreground menu state.
pub(super) fn resolve_side_region_for(
    host: &dyn PanelsHost,
    session_id: String,
    view_session: String,
    include_launchers: bool,
) -> ResolvedRegion {
    // A subagent whose own record a launch hasn't read yet works where its root does.
    let directory = host.session_directory(&view_session).or_else(|| host.session_directory(&session_id)).unwrap_or_default().to_owned();
    let project_id = host
        .session_project_id_str(&view_session)
        .filter(|p| !p.is_empty())
        .or_else(|| host.session_project_id_str(&session_id).filter(|p| !p.is_empty()))
        .unwrap_or_default()
        .to_owned();
    let stored = if let Some(s) = host.side().sessions.get(&session_id) {
        &s.tab_state.tabs
    } else {
        SessionTabs::empty()
    };

    let providers = all_panels(host);
    let mut entries = Vec::new();
    let mut launchers = Vec::new();

    for p in providers {
        let open_ids: Vec<String> = stored
            .all
            .iter()
            .filter(|k| host.side_tab_on_active_server(k))
            .filter_map(|k| k.strip_prefix(p.plugin).and_then(|rest| rest.strip_prefix(':')).map(str::to_owned))
            .collect();
        let ctx = PanelSessionCtx {
            plugin: p.plugin,
            session_id: &view_session,
            directory: &directory,
            project_id: &project_id,
            open_ids: &open_ids,
        };
        if include_launchers {
            launchers.extend(p.launcher_entries(host, &ctx).into_iter().map(|(desc, launch)| (p.plugin, desc, launch)));
        }
        for tab in p.list(host, &ctx) {
            let key = panel_key(p.plugin, &tab.id);
            if !host.side_tab_on_active_server(&key) {
                continue;
            }
            let pane = if tab.pinned {
                SessionPane::Side
            } else if stored.all.contains(&key) {
                session_tab_pane(stored, &key)
            } else if let Some(sib) = stored
                .all
                .iter()
                .rev()
                .find(|k| host.side_tab_on_active_server(k) && k.strip_prefix(p.plugin).is_some_and(|rest| rest.starts_with(':')))
            {
                session_tab_pane(stored, sib)
            } else {
                p.default_pane
            };
            let frozen = !tab.pinned && stored.frozen.contains(&key);
            entries.push(ResolvedEntry { key, plugin: p.plugin, tab, provider: p, pane, frozen });
        }
    }
    launchers.sort_by_key(|(_, d, _)| d.order);

    // User-frozen tabs sit outside the scrolling list. Provider pins keep their own rules.
    let mut strip: Vec<ResolvedEntry> = Vec::with_capacity(entries.len());
    for key in &stored.frozen {
        if let Some(entry) = entries.iter().find(|e| e.frozen && e.key == *key) {
            strip.push(entry.clone());
        }
    }
    strip.extend(entries.iter().filter(|e| e.tab.pinned).cloned());
    let unpinned_index: Option<HashMap<&str, usize>> = (entries.len() > 16).then(|| {
        let mut map = HashMap::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            if !entry.tab.pinned {
                map.entry(entry.key.as_str()).or_insert(idx);
            }
        }
        map
    });
    for want_first in [true, false] {
        for key in &stored.all {
            if !host.side_tab_on_active_server(key) {
                continue;
            }
            let found = match &unpinned_index {
                Some(index) => index.get(key.as_str()).map(|&idx| &entries[idx]),
                None => entries.iter().find(|e| e.key == *key && !e.tab.pinned),
            };
            if let Some(entry) = found
                && !entry.frozen
                && entry.tab.first == want_first
            {
                strip.push(entry.clone());
            }
        }
    }
    drop(unpinned_index);

    let active = if let Some(act) = stored.active.as_deref()
        && strip.iter().any(|e| e.key == act)
    {
        Some(act.to_owned())
    } else {
        let mut first_side = None;
        let mut unpinned_normal = None;
        let mut unpinned_first = None;
        let mut pinned = None;
        for e in strip.iter().filter(|e| e.pane != SessionPane::Bottom) {
            if first_side.is_none() {
                first_side = Some(e);
            }
            if e.pane != SessionPane::Side || !e.tab.fallback {
                continue;
            }
            if !e.tab.pinned && !e.tab.first {
                unpinned_normal = Some(e);
                break;
            }
            if !e.tab.pinned && unpinned_first.is_none() {
                unpinned_first = Some(e);
            } else if e.tab.pinned && pinned.is_none() {
                pinned = Some(e);
            }
        }
        unpinned_normal
            .or(unpinned_first)
            .or(pinned)
            .or(first_side)
            .map(|e| e.key.clone())
    };

    let active_pane = active
        .as_deref()
        .and_then(|k| strip.iter().find(|e| e.key == k))
        .map_or(SessionPane::Side, |e| e.pane);
    let wide = include_launchers && side_wide(host);

    ResolvedRegion {
        session_id,
        view_session,
        directory,
        project_id,
        entries,
        strip,
        active,
        active_pane,
        wide,
        launchers,
    }
}
