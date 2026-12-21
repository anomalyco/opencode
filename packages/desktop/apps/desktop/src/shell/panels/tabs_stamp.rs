//! Provider and dependency stamps for stored panel tab maintenance.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::{POLL_SURFACES, PollSurfaces, SIDE, fast_keys};
use crate::App;
use opencode_feature_panels::{PanelsHost, SESSION_PANES, SideMenu, SideState, tabs, width::CompactDrag};

/// Hashes only the tab-strip and transient-key fields of `side` belonging to `panel_sid`,
/// excluding open/visibility, focus, close-guard, and resize-only mutations so toggling a pane
/// without changing its tabs preserves `panel_tabs_stamp` while still detecting tab/layout edits
/// and legacy/transient key rekeying inputs.
fn hash_side_tab_state(side: &SideState, panel_sid: Option<&str>, h: &mut DefaultHasher) {
    let Some(sid) = panel_sid else {
        0u8.hash(h);
        return;
    };
    1u8.hash(h);
    if let Some(st) = side.sessions.get(sid) {
        1u8.hash(h);
        let tabs = &st.tab_state.tabs;
        (tabs.active.as_deref(), &tabs.all, &tabs.frozen, tabs.panes.len()).hash(h);
        let (mut sum_a, mut sum_b, mut xor) = (0u64, 0u64, 0u64);
        for (pk, pane) in &tabs.panes {
            let mut ph = DefaultHasher::new();
            (pk.as_str(), *pane as u8).hash(&mut ph);
            let a = ph.finish();
            1u8.hash(&mut ph);
            sum_a = sum_a.wrapping_add(a);
            sum_b = sum_b.wrapping_add(ph.finish());
            xor ^= a;
        }
        (sum_a, sum_b, xor).hash(h);
        for pane in SESSION_PANES {
            tabs.selected.get(&pane).hash(h);
        }
        st.tab_state.preview.hash(h);
    } else {
        0u8.hash(h);
    }
    for entry in &side.adding {
        if entry.session_id == sid {
            (1u8, entry.id.as_str(), entry.pane as u8, entry.over.as_deref()).hash(h);
        }
    }
    0u8.hash(h);
    for pane in SESSION_PANES {
        side.chosen_new_tab.get(&pane).hash(h);
    }
    let (mut c_len, mut c_sum, mut c_xor) = (0usize, 0u64, 0u64);
    for (csid, key) in &side.compact.active {
        if csid == sid {
            c_len += 1;
            let mut ch = DefaultHasher::new();
            key.hash(&mut ch);
            let a = ch.finish();
            c_sum = c_sum.wrapping_add(a);
            c_xor ^= a;
        }
    }
    (c_len, c_sum, c_xor).hash(h);
    for drag in [&side.compact.bottom_drag, &side.compact.chat_drag] {
        match drag {
            CompactDrag::Armed { session_id, panel_key } if session_id == sid => {
                (1u8, panel_key.as_str()).hash(h);
            }
            CompactDrag::Promoted { session_id, panel_key } if session_id == sid => {
                (2u8, panel_key.as_str()).hash(h);
            }
            _ => 0u8.hash(h),
        }
    }
    match &side.menu {
        SideMenu::Tab { key, .. } => (1u8, key.as_str()).hash(h),
        _ => 0u8.hash(h),
    }
}

pub(super) fn panel_tabs_stamp(app: &App) -> u64 {
    use crate::plugin_host::ui::{
        panel_cache::{ListedKeyRef, deps_may_reenter},
        surfaces::stamp_surface_deps,
    };
    use rune::Tracked;
    let cache_slot = app.kernel.slots.try_untracked(&fast_keys::PANEL_TABS_STAMP);
    let fast_key = cache_slot.map(|_| fast_keys::capture_panels_poll_fast_key(app));
    if let (Some(slot), Some(fk)) = (cache_slot, fast_key)
        && let Some(cached) = slot.0.get()
        && cached.fast_key == fk
    {
        return cached.stamp;
    }
    let (slots, mut h, active_sid) = (
        &app.kernel.slots,
        DefaultHasher::new(),
        app.active_session_id(),
    );
    let (panel_sid, plugins) = (
        active_sid.map(|id| app.panel_root(id)),
        Tracked::untracked(&app.plugins),
    );
    let side_ver = (slots.cell_id(&SIDE), slots.version(&SIDE));
    let unlisted = matches!(*Tracked::untracked(&app.source), crate::Source::Live { .. })
        && active_sid.is_some_and(|id| app.session_directory(id).is_none_or(str::is_empty));
    let side = slots.untracked(&SIDE);
    let st = panel_sid.and_then(|sid| side.sessions.get(sid));
    let owns_key = |ts: &tabs::SessionTabState, pid: &str| {
        let (m, t) = (
            |k: &str| {
                k.strip_prefix(pid).is_some_and(|r| r.starts_with(':'))
                    && app.side_tab_on_active_server(k)
            },
            &ts.tabs,
        );
        t.all.iter().any(|k| m(k))
            || t.active.as_deref().is_some_and(m)
            || t.selected.values().any(|k| m(k))
            || t.panes.keys().any(|k| m(k))
            || ts.preview.as_deref().is_some_and(m)
    };
    let has_transient = !unlisted
        && st.is_some_and(|st| {
            plugins.listed().any(|(_, p)| {
                p.running()
                    && owns_key(&st.tab_state, &p.manifest.id)
                    && p.half
                        .contribs
                        .borrow()
                        .panels
                        .iter()
                        .any(|c| c.spec.transient == Some(true))
            })
        });
    let sid_meta = |sid: Option<&str>| {
        sid.and_then(|id| app.session_untracked(id))
            .map(|i| (i.directory.as_str(), i.project.as_str()))
    };
    (
        has_transient,
        crate::servers::runtime::active(app),
        panel_sid,
        active_sid,
        unlisted,
        (sid_meta(active_sid), sid_meta(panel_sid)),
        Tracked::id(&app.plugins),
        crate::plugin_host::scope_epoch(crate::plugin_host::SurfaceScope::Panels),
    )
        .hash(&mut h);
    hash_side_tab_state(side, panel_sid, &mut h);
    for (_, p) in plugins.listed() {
        let c = p.half.contribs.borrow();
        if !c.panels.is_empty()
            || c.menu_items
                .iter()
                .any(|m| m.spec.menu == opencode_plugin_spec::MenuName::SessionPanel)
        {
            (
                p.manifest.id.as_str(),
                p.running(),
                p.half.adopted_vm.get(),
                p.half.epoch.get(),
                c.panels.iter().any(|q| q.spec.transient == Some(true)),
            )
                .hash(&mut h);
        }
    }
    crate::surfaces::mcp_apps::panel_version(app).hash(&mut h);
    if !has_transient {
        let stamp = h.finish();
        if let (Some(slot), Some(fk)) = (cache_slot, fast_key) {
            slot.0.set(Some(fast_keys::CachedPanelTabsStamp {
                fast_key: fk,
                stamp,
                static_strip: true,
            }));
        }
        return stamp;
    }
    // Fast path: stamp cached `panel_listed` deps of transient plugins owning a stored key,
    // avoiding `surfaces_version` and coarse `transcripts`/cost churn on streaming frames.
    if let (Some(view_sid), Some(st)) = (active_sid, st) {
        let (mut fast, mut ok, mut all_deps_covered) = (h.clone(), true, true);
        1u8.hash(&mut fast);
        'plugins: for (_, p) in plugins.listed() {
            let pid = p.manifest.id.as_str();
            if !owns_key(&st.tab_state, pid) {
                continue;
            }
            let Some(script) = p.running().then(|| p.adopted_script()).flatten() else {
                if p.half
                    .contribs
                    .borrow()
                    .panels
                    .iter()
                    .any(|q| q.spec.transient == Some(true))
                {
                    (0u8, pid).hash(&mut fast);
                }
                continue;
            };
            let (mut list_panels, mut list_len, mut open_buf, mut open_len) =
                ([([0u8; 64], 0usize); 4], 0usize, [""; 32], 0usize);
            let sver = p.half.surface_version(Some(script));
            {
                let c = p.half.contribs.borrow();
                if !c.panels.iter().any(|q| q.spec.transient == Some(true)) {
                    continue;
                }
                (1u8, pid, sver).hash(&mut fast);
                for q in &c.panels {
                    if q.f("enabled").is_some() {
                        ok = false;
                        break 'plugins;
                    }
                    if q.f("list").is_none() {
                        (2u8, q.spec.id.as_str(), q.spec.enabled != Some(false)).hash(&mut fast);
                        continue;
                    }
                    if q.spec.enabled == Some(false) {
                        (3u8, q.spec.id.as_str()).hash(&mut fast);
                        continue;
                    }
                    let b = q.spec.id.as_bytes();
                    if list_len == list_panels.len() || b.len() > 64 {
                        ok = false;
                        break 'plugins;
                    }
                    list_panels[list_len].0[..b.len()].copy_from_slice(b);
                    list_panels[list_len].1 = b.len();
                    list_len += 1;
                }
                for k in st.tab_state.tabs.all.iter().filter(|_| list_len > 0) {
                    if !app.side_tab_on_active_server(k) {
                        continue;
                    }
                    let Some(kid) = k.strip_prefix(pid).and_then(|r| r.strip_prefix(':')) else {
                        continue;
                    };
                    if c.panels
                        .iter()
                        .any(|q| q.f("list").is_none() && q.spec.id == kid)
                    {
                        continue;
                    }
                    if open_len == open_buf.len() {
                        ok = false;
                        break 'plugins;
                    }
                    open_buf[open_len] = kid;
                    open_len += 1;
                }
            }
            if list_len > 0 && open_len > 0 {
                let mut ah = DefaultHasher::new();
                (sver, &open_buf[..open_len]).hash(&mut ah);
                let (asked, map) = (ah.finish(), plugins.panel_listed.borrow());
                for (buf, len) in &list_panels[..list_len] {
                    let Ok(panel_id) = std::str::from_utf8(&buf[..*len]) else {
                        ok = false;
                        break 'plugins;
                    };
                    let Some(entry) = map.get(&(pid, panel_id, view_sid) as &dyn ListedKeyRef)
                    else {
                        ok = false;
                        break 'plugins;
                    };
                    if entry.asked != asked || deps_may_reenter(&entry.reads) {
                        ok = false;
                        break 'plugins;
                    }
                    let cur = stamp_surface_deps(app, plugins, &entry.reads);
                    let synced = cur == entry.read;
                    let browser_cached = fast_key.is_some_and(|fk| fk.browser_dep.is_some());
                    all_deps_covered &= synced
                        && entry
                            .reads
                            .iter()
                            .all(|d| fast_keys::fast_key_covers_dep(d, browser_cached));
                    (panel_id, asked, cur, synced).hash(&mut fast);
                }
            }
        }
        if ok {
            let stamp = fast.finish();
            if let (Some(slot), Some(fk)) = (cache_slot, fast_key) {
                slot.0
                    .set(all_deps_covered.then_some(fast_keys::CachedPanelTabsStamp {
                        fast_key: fk,
                        stamp,
                        static_strip: false,
                    }));
            }
            return stamp;
        }
    }
    if let Some(slot) = cache_slot {
        slot.0.set(None);
    }
    2u8.hash(&mut h);
    match Tracked::untracked(&app.source) {
        crate::Source::Live {
            server, allow_send, ..
        } => (true, server.base.as_str(), server.is_local(), *allow_send).hash(&mut h),
        crate::Source::Fixture => (false, "", false, false).hash(&mut h),
    }
    let (pa_len, sv) = (
        plugins.panel_answers.borrow().len(),
        crate::plugin_host::surfaces_version(app),
    );
    if !matches!(POLL_SURFACES.get(), PollSurfaces::Off)
        && plugins.panel_answers.borrow().len() == pa_len
    {
        POLL_SURFACES.set(PollSurfaces::Ready(side_ver, sv));
    }
    (
        sv,
        opencode_i18n::I18N.locale(),
        app.narrow(),
        crate::plugin_host::services::servers_version(app),
        crate::updater::revision_untracked(app),
        crate::session_cost::sessions_structural_version(app),
        {
            #[cfg(not(target_arch = "wasm32"))]
            { crate::surfaces::browser::poll_fast::effective_browser_cell(app) }
            #[cfg(target_arch = "wasm32")]
            { (Tracked::id(&app.workspace_panes.browser), Tracked::version(&app.workspace_panes.browser)) }
        },
        crate::session_cost::projects_structural_version(app),
        (Tracked::id(&app.running), Tracked::version(&app.running)),
        (Tracked::id(&app.inboxes), Tracked::version(&app.inboxes)),
        (Tracked::id(&app.settings), Tracked::version(&app.settings)),
        (
            Tracked::id(&app.default_dir),
            Tracked::version(&app.default_dir),
        ),
    )
        .hash(&mut h);
    h.finish()
}
