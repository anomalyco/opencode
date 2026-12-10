//! Kernel feature registration and overlay/key handlers for `PluginHost`.

use rune::{KeyEvent, Tx};

use crate::App;
use crate::plugin_host::{
    Overlay, app_half, bump, dialog_view_in, dormant, memory, native, popover_view, requests, runtime,
    services, trust_dialog, ui, window_overlay_slots,
};

/// Esc closes the open plugin popover (stepping back from Site settings view 2 to view 1 first).
pub fn popover_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != rune::Key::Escape || !app.plugins.overlay.is_open() {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(&app.plugins.overlay, Overlay::Popover { plugin, id, .. } if &**plugin == "browser" && id == "site")
        && app.workspace_panes.browser.site_detailed
    {
        app.workspace_panes.browser.site_detailed = false;
        for i in 0..app.plugins.list.len() {
            if app.plugins.list[i].half.is_builtin("browser") {
                let _ = runtime::lifecycle::fire_named(app, i, "Browser.SiteBack", rune_psychoscript::Data::Nil);
            }
        }
        tx.instant();
        return true;
    }
    requests::close_popover(app, tx);
    true
}

/// The pane's passkey notice asks the bundled browser plugin for its import dialog on the page's
/// `site`: chosen already when `choose` (a tab of the person's), and `tab` loads again once cookies
/// came in (official `panel.tsx:603-618`).
pub fn browser_import_site(app: &mut App, site: Option<String>, choose: bool, tab: u64, tx: &mut Tx) {
    let _ = runtime::boot::ensure_plugin_running(app, crate::surfaces::browser::PLUGIN);
    let payload = rune_psychoscript::Data::Map(std::collections::BTreeMap::from([
        ("site".to_owned(), site.map_or(rune_psychoscript::Data::Nil, rune_psychoscript::Data::String)),
        ("choose".to_owned(), rune_psychoscript::Data::Bool(choose)),
        ("tab".to_owned(), rune_psychoscript::Data::String(tab.to_string())),
    ]));
    let mut fired = false;
    for i in 0..app.plugins.list.len() {
        if app.plugins.list[i].half.is_builtin("browser") {
            fired |= runtime::lifecycle::fire_named(app, i, "Browser.ImportSite", payload.clone());
        }
    }
    tx.instant();
    if fired {
        requests::carry_out(app, tx);
    }
}

/// Wakes any deferred or dormant plugin listening to `Updater.StateChanged` (e.g. `updater`
/// when the native updater transitions to `Ready`, `DownloadRequired`, `Installing`, or
/// `Installed`) and delivers the current state immediately to newly-started listeners while
/// stamping `seen` so `watch::poll` does not duplicate-fire on the same tick.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn notify_updater_state_changed(app: &mut App, tx: &mut Tx) {
    const SIGNAL: &str = "Updater.StateChanged";
    let has_waiting = app
        .plugins
        .dormant
        .asleep
        .values()
        .any(|a| a.record.signals.iter().any(|s| s == SIGNAL))
        || app.plugins.boot.later().iter().any(|f| {
            f.tier != crate::plugin_host::Tier::Bundled
                || runtime::sources::signals(&f.manifest.id).contains(&SIGNAL)
        });
    if !has_waiting {
        return;
    }
    let already_running: std::collections::HashSet<String> = app
        .plugins
        .running()
        .map(|(_, p)| p.manifest.id.clone())
        .collect();
    runtime::boot::doze_owed(app);
    runtime::boot::adopt_later_signal(app, SIGNAL);
    dormant::wake_signal(app, SIGNAL);
    let rev = crate::updater::revision_untracked(app);
    let payload = crate::updater::state_data(app);
    let mut fired = false;
    for i in 0..app.plugins.list.len() {
        let Some(vm) = app.plugins.list[i].script().and_then(rune_psychoscript::Script::vm_id) else {
            continue;
        };
        if already_running.contains(&app.plugins.list[i].manifest.id) {
            continue;
        }
        if !app.plugins.list[i].half.signals.borrow().contains_key(&(vm, SIGNAL.to_owned())) {
            continue;
        }
        app.plugins.list[i].half.seen.borrow_mut().insert(SIGNAL.to_owned(), rev);
        fired |= runtime::lifecycle::fire_named(app, i, SIGNAL, payload.clone());
    }
    if fired {
        requests::carry_out(app, tx);
    }
}

/// Esc closes the open plugin dialog, telling its plugin (yielding when another overlay sits above it).
pub fn dialog_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != rune::Key::Escape || app.plugins.dialog.is_none() {
        return false;
    }
    if app.kernel.overlays.top().is_some_and(|top| top.id != "plugin.dialog") {
        return false;
    }
    requests::dismiss_dialog(app, tx);
    true
}

pub fn on_app_before_quit(app: Option<&App>) { app_half::before_quit(app); }
#[cfg(not(target_arch = "wasm32"))]
pub fn finish_app_quit() { app_half::finish_quit(None); }
pub fn on_host_window_closed(remaining: usize) { services::app_meta::push_host_window_closed(remaining); bump(); }
pub fn workspace_removed(server: &str, directory: &str) {
    if !directory.is_empty() { services::app_meta::push_workspace_removed(server.to_owned(), directory.to_owned()); bump(); }
}

fn strip_contrib_id<'a, 'b>(rest: &'a str, ids: impl Iterator<Item = &'b str>) -> Option<&'a str> {
    let mut best: Option<&'a str> = None;
    for id in ids {
        if let Some(after) = rest.strip_prefix(id).and_then(|r| r.strip_prefix(':'))
            && best.is_none_or(|b| after.len() < b.len())
        {
            best = Some(after);
        }
    }
    best
}

/// Extracts the non-empty owning session ID from a session-scoped plugin surface key, matching
/// the longest registered contribution ID so `:` inside a `spec.id` or trailing instance/path
/// (such as Windows drive letters) never mis-parses the session segment. Returns `None` for
/// global surfaces, empty session IDs, or unrecognized keys so callers keep/hash them conservatively.
pub(crate) fn surface_key_session<'a>(
    key: &'a str,
    contribs: &crate::plugin_host::plugin::Contribs,
) -> Option<&'a str> {
    let after = if let Some(rest) = key.strip_prefix("panel:").or_else(|| key.strip_prefix("label:")) {
        strip_contrib_id(rest, contribs.panels.iter().map(|p| p.spec.id.as_str()))?
    } else if let Some(rest) = key.strip_prefix("file:") {
        strip_contrib_id(rest, contribs.file_viewers.iter().map(|f| f.spec.id.as_str()))?
    } else if let Some(rest) = key.strip_prefix("code:") {
        strip_contrib_id(rest, contribs.code_blocks.iter().map(|c| c.spec.id.as_str()))?
    } else if let Some(rest) = key.strip_prefix("slot:") {
        let (slot_name, tail) = rest.split_once(':')?;
        if !slot_name.starts_with("session.") {
            return None;
        }
        let after = strip_contrib_id(
            tail,
            contribs
                .slots
                .iter()
                .filter(|s| s.spec.at.as_str() == slot_name)
                .map(|s| s.spec.id.as_str()),
        )?;
        let sid = match slot_name {
            "session.header" | "session.location.menu" | "session.panel.end" => after,
            "session.panel.new"
            | "session.panel.new.list"
            | "session.message.footer"
            | "session.message.menu" => after.split(':').next()?,
            _ => return None,
        };
        return (!sid.is_empty()).then_some(sid);
    } else {
        return None;
    };
    let sid = after.split(':').next()?;
    (!sid.is_empty()).then_some(sid)
}

/// Maximum memoized `panels::answer` entries retained after session and live-plugin pruning.
const MAX_PANEL_ANSWERS: usize = 512;
/// Maximum memoized `cx::answer` command flag entries retained after live-command pruning.
const MAX_COMMAND_ANSWERS: usize = 512;

fn resource_key_session(key: &str) -> Option<&str> {
    let path = key.split_once('\n').map_or(key, |(_, p)| p);
    let sid = path.strip_prefix("/api/session/").and_then(|r| r.split(['/', '?']).next())?;
    (!sid.is_empty() && !matches!(sid, "active" | "status")).then_some(sid)
}

fn keep_panel_answer(key: &crate::plugin_host::panels::AnswerKey, plugins: &[crate::plugin_host::Plugin], keep: &dyn Fn(&str) -> bool) -> bool {
    plugins.iter().any(|p| {
        p.adopted_script().is_some()
            && key.plugin() == &*p.half.id
            && crate::plugin_host::panels::answer_key_session(key.key()).is_none_or(keep)
    })
}

/// Kernel feature registration for the PsychoScript (JS) plugin host's overlays and idle memory/dormancy rest hook.
pub struct PluginHostFeature;

impl PluginHostFeature {
    /// Runs the staggered, time-budgeted active 30-second PsychoScript GC sweep across running
    /// window and app halves (skipped when `input_waiting` is true), shrinking warmed/settled VMs
    /// via `Script::collect_garbage()` and advancing remaining dirty VMs with `Session::gc_step()`.
    pub(crate) fn step_active_gc(s: &mut App, input_waiting: bool) -> bool {
        memory::collect_garbage_active(s, input_waiting)
    }

    /// Inserts every distinct session ID referenced by plugin caches into `out` so quiet 30 s
    /// sweeps evaluate liveness strictly against cached entries rather than cloning every subagent
    /// row across all servers.
    pub(crate) fn collect_cache_session_ids(s: &App, out: &mut std::collections::HashSet<String>) {
        let mut insert = |id: &str| {
            if !id.is_empty() && !out.contains(id) {
                out.insert(id.to_owned());
            }
        };
        let plugins = rune::Tracked::untracked(&s.plugins);
        for id in plugins.last_usage.borrow().keys() {
            insert(id);
        }
        for key in plugins.panel_listed.borrow().keys() {
            insert(key.session());
        }
        for key in plugins.panel_answers.borrow().keys() {
            if let Some(sid) = crate::plugin_host::panels::answer_key_session(key.key()) {
                insert(sid);
            }
        }
        for ((_, sid), _) in plugins.pill_answers.borrow().iter() {
            insert(sid);
        }
        for p in &plugins.list {
            for key in p.half.resources.borrow().keys() {
                if let Some(sid) = resource_key_session(key) {
                    insert(sid);
                }
            }
            let contribs = p.half.contribs.borrow();
            for key in p.half.reads.borrow().keys() {
                if let Some(sid) = surface_key_session(key, &contribs) {
                    insert(sid);
                }
            }
            for key in p.half.failed.borrow().iter() {
                if let Some(sid) = surface_key_session(key, &contribs) {
                    insert(sid);
                }
            }
            for key in p.half.empty.borrow().iter() {
                if let Some(sid) = surface_key_session(key, &contribs) {
                    insert(sid);
                }
            }
        }
    }

    /// Lightweight, non-STW plugin cache pruning shared by the 30-second active sweep
    /// (`full_rest == false`) and full idle rest (`full_rest == true`). Only `full_rest` trims
    /// source-keyed plugin images or wipes `> 256` `slot:session.message.footer:` surface entries;
    /// full all-VM JS GC, VM dormancy, and `session_sweep` clearing remain in `plugin_host.rest`
    /// (active sweeps stagger shrinking GC and step dirty VMs via `Self::step_active_gc`). Returns `true` when any
    /// memo, resource, or surface entry was evicted.
    pub(crate) fn prune_caches(s: &mut App, keep: &dyn Fn(&str) -> bool, full_rest: bool) -> bool {
        let mode = if full_rest { CachePruneMode::FullRest } else { CachePruneMode::Active };
        Self::prune_caches_with_mode(s, keep, mode)
    }

    /// Explicitly pins every `Dep::Image` owned by currently visible plugin surfaces without
    /// falsely pinning hidden Settings pages or background sessions.
    fn pin_visible_images(
        s: &App,
        plugins: &crate::plugin_host::PluginHost,
        images: &mut opencode_plugin_runtime::images::Images,
    ) {
        let settings_open = s.settings_open();
        let active_page = settings_open
            .then(|| &s.kernel.slots.untracked(&crate::settings::SETTINGS_PAGES).page);
        let popup_open = s.popup.is_open();
        let route = rune::Tracked::untracked(&s.route);
        let on_home = matches!(route, crate::Route::Home);
        let on_draft = matches!(route, crate::Route::Draft(_));
        let active_sid = s.active_session_id();
        let shown_sid = active_sid.and_then(|id| s.displayed_session(id));
        let panel_sid = active_sid.map(|id| s.panel_root(id));
        let shown_panel_sid = shown_sid
            .filter(|&id| Some(id) != active_sid)
            .map(|id| s.panel_root(id));
        let is_active_sid = |sid: &str| {
            active_sid == Some(sid)
                || shown_sid == Some(sid)
                || panel_sid == Some(sid)
                || shown_panel_sid == Some(sid)
        };
        for p in &plugins.list {
            let empty = p.half.empty.borrow();
            let failed = p.half.failed.borrow();
            let contribs = p.half.contribs.borrow();
            let reads = p.half.reads.borrow();
            for (surface, deps) in reads.iter() {
                if !deps.iter().any(|d| matches!(d, crate::plugin_host::cx::Dep::Image(_, _))) {
                    continue;
                }
                let live_slot = !empty.contains(surface.as_str()) && !failed.contains(surface.as_str());
                let keep_visible = if let Some(win_id) = surface.strip_prefix("window:") {
                    crate::plugin_host::aux_windows::is_open_in(s, &p.half.id, win_id)
                } else if let Some(dlg_id) = surface.strip_prefix("dialog:") {
                    plugins.dialog.as_ref().is_some_and(|d| d.plugin == p.half.id && d.id == dlg_id)
                } else if let Some(pop_id) =
                    surface.strip_prefix("popover:").or_else(|| surface.strip_prefix("flyout:"))
                {
                    plugins.overlay.popover_open(&p.half.id, pop_id)
                } else if let Some(pill_id) = surface.strip_prefix("pill:") {
                    plugins.overlay.pill_open(&p.half.id, pill_id)
                } else if surface.starts_with("slot:window.bottom:")
                    || surface.starts_with("slot:window.right:")
                    || surface.starts_with("slot:window.overlay:")
                {
                    live_slot
                } else if surface.starts_with("slot:sidebar.") {
                    !settings_open && live_slot
                } else if surface.starts_with("slot:home.main:") {
                    !settings_open && on_home && live_slot
                } else if surface.starts_with("slot:new-session.composer.after:") {
                    !settings_open && on_draft && live_slot
                } else if surface.starts_with("slot:session.message.menu:") {
                    popup_open && live_slot
                } else if surface.starts_with("panel:")
                    || surface.starts_with("label:")
                    || surface.starts_with("file:")
                    || surface.starts_with("code:")
                    || surface.starts_with("slot:session.")
                {
                    !settings_open
                        && live_slot
                        && surface_key_session(surface, &contribs).is_none_or(is_active_sid)
                } else if let Some(page_id) =
                    surface.strip_prefix("page:").or_else(|| surface.strip_prefix("page-actions:"))
                {
                    live_slot
                        && active_page.is_some_and(|page| {
                            contribs.settings_pages.iter().any(|c| {
                                c.spec.id == page_id
                                    && match &c.spec.page {
                                        Some(host) => host.as_str() == page.id(),
                                        None => matches!(
                                            page,
                                            crate::settings::pages::Page::Plugin(k) if k == c.key
                                        ),
                                    }
                            })
                        })
                } else if surface.starts_with("setting:") {
                    active_page.is_some_and(|page| matches!(page, crate::settings::pages::Page::Extensions))
                } else if surface.starts_with("server:") {
                    active_page.is_some_and(|page| matches!(page, crate::settings::pages::Page::Servers))
                } else if surface.starts_with("cover:") {
                    !settings_open && on_home
                } else {
                    false
                };
                if !keep_visible {
                    continue;
                }
                for dep in deps {
                    if let crate::plugin_host::cx::Dep::Image(plugin, id) = dep {
                        images.pin(plugin, *id);
                    }
                }
            }
        }
        for (_, entry) in plugins.titlebar_answers.borrow().iter() {
            for dep in &entry.deps {
                if let crate::plugin_host::cx::Dep::Image(plugin, id) = dep {
                    images.pin(plugin, *id);
                }
            }
        }
        if !settings_open {
            for ((_, sid), entry) in plugins.pill_answers.borrow().iter() {
                if active_sid.is_none_or(|a| sid == a || Some(sid.as_str()) == shown_sid) {
                    for dep in &entry.deps {
                        if let crate::plugin_host::cx::Dep::Image(plugin, id) = dep {
                            images.pin(plugin, *id);
                        }
                    }
                }
            }
        }
    }

    /// Active 30-second unpinned source-image trim (`App::on_active_trim`): skips visibility scans
    /// completely when decoded source-keyed plugin images are within `MAX_REST_SOURCE_PIXELS`
    /// (`16 MiB`); otherwise pins visible surfaces and dehydrates excess unpinned encoded sources
    /// down to `16 MiB` while leaving live surfaces, raw RGBA, and VM captures untouched.
    pub(crate) fn trim_source_images_active(s: &mut App) -> bool {
        let plugins = rune::Tracked::untracked(&s.plugins);
        let mut images = plugins.shared.images.borrow_mut();
        if !images.has_excess_source_pixels(opencode_plugin_runtime::images::MAX_REST_SOURCE_PIXELS) {
            return false;
        }
        Self::pin_visible_images(s, plugins, &mut images);
        images.trim_active_sources()
    }

    /// Quiet 5-minute maintenance trim for `plugins.shared.images`: pins every `Dep::Image`
    /// owned by currently visible surfaces (open aux windows, dialogs, popovers, flyouts, pill
    /// menus, non-empty/non-failed window-edge/sidebar/home/draft slots, active session
    /// panels/viewers/code/header/footer surfaces, and the currently active Settings page)
    /// without falsely pinning hidden Settings pages or background sessions, then dehydrates
    /// unpinned decoded pixels down to `16 MiB` (source-keyed) and `2 MiB`/plugin (idle VM-scoped)
    /// while keeping every live `ImageId` handle intact for transparent on-demand re-decode.
    pub(crate) fn trim_images_maintenance(s: &mut App) -> bool {
        let plugins = rune::Tracked::untracked(&s.plugins);
        let mut images = plugins.shared.images.borrow_mut();
        if images.frame_gen() == 0 {
            return false;
        }
        Self::pin_visible_images(s, plugins, &mut images);
        images.trim_maintenance()
    }

    /// Quiet 5-minute maintenance prune: runs active session retention and also drops
    /// `slot:session.message.menu:` entries from `reads` when more than 256 menu entries exist and
    /// no popup/context menu is open. Preserves `failed` (suppresses failing renderers until reload,
    /// `surfaces.rs:33-36`) and `empty` (avoids bumping `half.epoch` and invalidating visible footer
    /// memos); keeps `slot:session.message.footer:` `> 256` wipe and unpinned `images.rest()`
    /// strictly on `full_rest` (pinned image trimming runs in [`Self::trim_images_maintenance`]).
    pub(crate) fn prune_caches_maintenance(s: &mut App, keep: &dyn Fn(&str) -> bool) -> bool {
        Self::prune_caches_with_mode(s, keep, CachePruneMode::QuietMaintenance)
    }

    fn prune_caches_with_mode(s: &mut App, keep: &dyn Fn(&str) -> bool, mode: CachePruneMode) -> bool {
        let popup_open = s.popup.is_open();
        if !popup_open {
            crate::popup::context::clear_message_menu_snapshot(s);
        }
        let full_rest = mode == CachePruneMode::FullRest;
        let prune_menu_reads = mode == CachePruneMode::QuietMaintenance && !popup_open;
        let plugins = rune::Tracked::untracked(&s.plugins);
        if full_rest {
            plugins.shared.images.borrow_mut().rest();
        }
        let clear_code_node =
            full_rest && !s.any_other_live_window() && rune::Tracked::untracked(&s.tabs).is_empty();
        let mut pruned = ui::code_node::trim_cache(clear_code_node);
        {
            let mut last_usage = plugins.last_usage.borrow_mut();
            let before = last_usage.len();
            last_usage.retain(|id, _| keep(id));
            pruned |= last_usage.len() != before;
            shrink_map_slack(&mut last_usage);
        }
        {
            let mut panel_listed = plugins.panel_listed.borrow_mut();
            let before = panel_listed.len();
            panel_listed.retain(|key, _| key.session().is_empty() || keep(key.session()));
            pruned |= panel_listed.len() != before;
            shrink_map_slack(&mut panel_listed);
        }
        {
            let mut panel_answers = plugins.panel_answers.borrow_mut();
            let before = panel_answers.len();
            if before > 0 {
                panel_answers.retain(|key, _| keep_panel_answer(key, &plugins.list, keep));
                if panel_answers.len() > MAX_PANEL_ANSWERS {
                    panel_answers.clear();
                }
                pruned |= panel_answers.len() != before;
            }
            shrink_map_slack(&mut panel_answers);
        }
        {
            let mut pill_answers = plugins.pill_answers.borrow_mut();
            let before = pill_answers.len();
            pill_answers.retain(|((_, sid), _)| sid.is_empty() || keep(sid));
            if pill_answers.len() != before {
                pruned = true;
                crate::plugin_host::services::timeline::invalidate_reader_cache();
            }
            shrink_vec_slack(&mut pill_answers);
        }
        {
            let mut command_answers = plugins.command_answers.borrow_mut();
            let before = command_answers.len();
            if before > 0 {
                let mut live_cmds = std::collections::HashSet::new();
                for p in &plugins.list {
                    if p.adopted_script().is_some() {
                        for c in &p.half.contribs.borrow().commands {
                            live_cmds.insert(c.key);
                        }
                    }
                }
                command_answers.retain(|key, _| match key.strip_prefix("command:").and_then(|r| r.rsplit_once(':')) {
                    Some((cmd_key, _)) => live_cmds.contains(cmd_key),
                    None => true,
                });
                if command_answers.len() > MAX_COMMAND_ANSWERS {
                    command_answers.clear();
                }
                pruned |= command_answers.len() != before;
            }
            shrink_map_slack(&mut command_answers);
        }
        for p in plugins.list.iter() {
            let mut resources = p.half.resources.borrow_mut();
            let res_before = resources.len();
            resources.retain(|key, _| resource_key_session(key).is_none_or(keep));
            pruned |= resources.len() != res_before;
            shrink_map_slack(&mut resources);
            drop(resources);
            let contribs = p.half.contribs.borrow();
            let keep_surface = |key: &str| surface_key_session(key, &contribs).is_none_or(keep);
            let mut reads = p.half.reads.borrow_mut();
            let reads_before = reads.len();
            reads.retain(|key, _| keep_surface(key));
            if full_rest && reads.len() > 256 {
                reads.retain(|key, _| !key.starts_with("slot:session.message."));
            } else if prune_menu_reads
                && reads.len() > 256
                && reads.keys().filter(|k| k.starts_with("slot:session.message.menu:")).count() > 256
            {
                reads.retain(|key, _| !key.starts_with("slot:session.message.menu:"));
            }
            if reads.len() != reads_before {
                pruned = true;
                crate::plugin_host::services::timeline::invalidate_reader_cache();
            }
            shrink_map_slack(&mut reads);
            drop(reads);
            let mut failed = p.half.failed.borrow_mut();
            let failed_before = failed.len();
            failed.retain(|key| keep_surface(key));
            if full_rest && failed.len() > 256 {
                failed.retain(|key| !key.starts_with("slot:session.message."));
            }
            pruned |= failed.len() != failed_before;
            shrink_set_slack(&mut failed);
            drop(failed);
            let mut empty = p.half.empty.borrow_mut();
            let before = empty.len();
            empty.retain(|key| keep_surface(key));
            if full_rest && empty.len() > 256 {
                empty.retain(|key| !key.starts_with("slot:session.message."));
            }
            if empty.len() != before {
                pruned = true;
                p.half.epoch.set(p.half.epoch.get().wrapping_add(1));
            }
            shrink_set_slack(&mut empty);
        }
        pruned
    }
}

fn shrink_map_slack<K: Eq + std::hash::Hash, V>(map: &mut std::collections::HashMap<K, V>) {
    if map.is_empty() {
        if map.capacity() > 0 {
            map.shrink_to_fit();
        }
    } else if map.capacity() > map.len().saturating_mul(2).max(16) {
        map.shrink_to(map.len().max(16));
    }
}

fn shrink_set_slack<T: Eq + std::hash::Hash>(set: &mut std::collections::HashSet<T>) {
    if set.is_empty() {
        if set.capacity() > 0 {
            set.shrink_to_fit();
        }
    } else if set.capacity() > set.len().saturating_mul(2).max(16) {
        set.shrink_to(set.len().max(16));
    }
}

fn shrink_vec_slack<T>(vec: &mut Vec<T>) {
    if vec.is_empty() {
        if vec.capacity() > 0 {
            vec.shrink_to_fit();
        }
    } else if vec.capacity() > vec.len().saturating_mul(2).max(16) {
        vec.shrink_to(vec.len().max(16));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CachePruneMode {
    Active,
    QuietMaintenance,
    FullRest,
}

impl opencode_kernel::Feature<App> for PluginHostFeature {
    fn id(&self) -> &'static str {
        "feature.plugin-host"
    }

    fn register(&self, builder: &mut opencode_kernel::KernelBuilder<App>) {
        builder.register_slot(&services::notifications::PLUGIN_NOTIFICATIONS);
        builder.register_slot(&ui::tooltip::TOOLTIP);
        builder.register_slot(&ui::titlebar_pill::PILL_ATTENTION);
        builder.schedule(crate::tick::stage::REACT_SHELL, "plugin_host.pill_attention", |s, _, tx| {
            ui::titlebar_pill::poll(s, tx)
        });
        builder.register_slot(&ui::dnd::DRAG);
        builder.register_slot(&ui::split_pane::SPLIT_PANE);
        builder.register_slot(&services::ui::LAYOUT_SCROLL);
        builder.register_slot(&crate::popup::context::MESSAGE_MENU_SNAPSHOT);
        builder.register_slot(&ui::prompt_dialog::PROMPT_DIALOG);
        builder.register_slot(&ui::inspector::PLUGIN_INSPECTOR);
        builder.add_setup("plugin_host.inspector", ui::inspector::on_setup);
        builder
            .schedule(crate::tick::stage::REACT_PANELS, "plugin_host.inspector.poll", ui::inspector::poll)
            .after("panels.poll");
        builder.register_slot(&services::app_meta::WINDOW_VISIBILITY);
        builder.register_slot(&runtime::lifecycle::WINDOW_DISPOSE);
        builder.register_slot(&runtime::lifecycle::BADGE_SCOPE_STAMP);
        builder.register_slot(&runtime::poll_state::PLUGIN_POLL_STATE);
        builder.register_slot(&memory::GC_CURSOR);
        builder.register_slot(&services::timeline::TIMELINE_NAV);
        builder.register_slot(&services::composer_state::COMPOSER_GHOST);
        builder.register_slot(&services::composer_state::COMPOSER_ATTACHMENTS);
        builder.register_slot(&services::comments::COMMENTS_BRIDGE);
        builder.register_slot(&native::custom_diff::CUSTOM_DIFFS);
        builder.add_visibility("plugin_host.visibility", |s, shown, _tx| {
            if services::app_meta::step_visibility(s, services::app_meta::VisibilityEvent::OsShown(shown)) {
                bump();
                if let Some(w) = &s.plugins.waker {
                    w();
                }
            }
        });
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.window_overlay")
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    window_overlay_slots(s, p)
                }),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.popover")
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    popover_view(s, p)
                })
                .above("plugin.window_overlay")
                .with_key(popover_key),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.tooltip")
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    ui::tooltip::overlay(s, p)
                })
                .above("plugin.popover")
                .with_key(ui::tooltip::on_key),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.dnd")
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    ui::dnd::overlay(s, p)
                })
                .above("plugin.tooltip")
                .with_key(ui::dnd::on_key),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.dialog.standard")
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    dialog_view_in(s, p, cx, opencode_plugin_spec::DialogLayer::Standard)
                })
                .above(crate::mcp::SIGN_IN_OVERLAY_ID),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new(ui::inspector::OVERLAY_ID)
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    ui::inspector::view(s, p, cx)
                })
                .above("dialog.move_recovery")
                .with_key(ui::inspector::key)
                .with_dismiss(ui::inspector::dismiss),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.dialog")
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    dialog_view_in(s, p, cx, opencode_plugin_spec::DialogLayer::Elevated)
                })
                .above(ui::inspector::OVERLAY_ID)
                .with_key(dialog_key)
                .after_key(ui::prompt_dialog::OVERLAY_ID)
                .with_dismiss(requests::dismiss_dialog),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new(ui::prompt_dialog::OVERLAY_ID)
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    ui::prompt_dialog::view(s, p, cx)
                })
                .above("plugin.dialog")
                .with_key(ui::prompt_dialog::key)
                .with_dismiss(ui::prompt_dialog::dismiss),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.trust")
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    trust_dialog(s, p, cx)
                })
                .above("plugin.tooltip"),
        );
        builder.add_rest("plugin_host.rest", |s, keep| {
            let _ = Self::prune_caches(s, keep, true);
            rune::Tracked::untracked(&s.plugins).session_sweep.borrow_mut().clear();
            if s.tabs.is_empty() && matches!(&*s.route, crate::Route::Home) {
                dormant::sleep_unused(s);
            }
            memory::collect_garbage(s);
            memory::reset_gc_cursor(s);
            #[cfg(feature = "alloc-sites")]
            memory::publish_vms(s);
        });
    }
}
