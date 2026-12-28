//! Kernel feature registration and overlay/key handlers for `PluginHost`.

mod caches;
mod images;

pub(crate) use caches::surface_key_session;

use rune::{KeyEvent, Tx};

use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::Overlay;
use crate::plugin_host::{
    bump, dialog_view_in, dormant, has_running_slot, has_slot, memory, popover_view, requests,
    runtime, services, trust_dialog, ui, window_overlay_slots,
};

/// Esc closes the open plugin popover (stepping back from Site settings view 2 to view 1 first).
pub fn popover_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != rune::Key::Escape || !app.plugins.overlay.is_open() {
        return false;
    }
    if ui::slots::reconcile_pill_menu(app, tx) {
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
#[cfg(not(target_arch = "wasm32"))]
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
    let already_running: rustc_hash::FxHashSet<String> = app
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
        let Some(vm) = app.plugins.list[i].script().and_then(crate::plugin_host::LiveVm::vm_id) else {
            continue;
        };
        if already_running.contains(&app.plugins.list[i].manifest.id) {
            continue;
        }
        if !app.plugins.list[i].half.has_signal(vm, SIGNAL) {
            continue;
        }
        app.plugins.list[i].half.seen.borrow_mut().insert(SIGNAL.to_owned(), rev);
        fired |= runtime::lifecycle::fire_named(app, i, SIGNAL, payload.clone());
    }
    if fired {
        requests::carry_out(app, tx);
    }
}

fn dialog_key_for(overlay_id: &str, app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != rune::Key::Escape
        || app.plugins.dialog.is_none()
        || rune::Tracked::untracked(&app.composer_ext.attach.store).viewing.is_some()
    {
        return false;
    }
    if app.kernel.overlays.top().is_some_and(|top| top.id != overlay_id) {
        return false;
    }
    requests::dismiss_dialog(app, tx);
    true
}

/// Esc closes the open elevated plugin dialog, telling its plugin (yielding when another overlay sits above it).
pub fn dialog_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    dialog_key_for("plugin.dialog", app, ev, tx)
}

/// Esc closes the open standard-layer plugin dialog, telling its plugin (yielding when another overlay sits above it).
pub fn dialog_key_standard(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    dialog_key_for("plugin.dialog.standard", app, ev, tx)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn on_app_before_quit(app: Option<&App>) {
    if let Some(eng) = app.and_then(runtime::engine::ready).or_else(runtime::engine::ready_any) { (eng.app_half_before_quit)(app); }
}
#[cfg(not(target_arch = "wasm32"))]
pub fn finish_app_quit() {
    if let Some(eng) = runtime::engine::ready_any() { (eng.app_half_finish_quit)(); }
}
#[cfg(not(target_arch = "wasm32"))]
pub fn on_host_window_closed(remaining: usize) { services::app_meta::push_host_window_closed(remaining); bump(); }
pub fn workspace_removed(server: &str, directory: &str) {
    if !directory.is_empty() { services::app_meta::push_workspace_removed(server.to_owned(), directory.to_owned()); bump(); }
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
}

impl opencode_kernel::Feature<App> for PluginHostFeature {
    fn id(&self) -> &'static str {
        "feature.plugin-host"
    }

    fn register(&self, builder: &mut opencode_kernel::KernelBuilder<App>) {
        builder.register_slot(&runtime::engine::PSYCHOSCRIPT_ENGINE);
        builder.add_setup("plugin_host.engine_waker", |s, w| {
            rune::split::set_stale_build_waker(w.clone());
            s.kernel.slots.get_or_default_mut_untracked(&runtime::engine::PSYCHOSCRIPT_ENGINE).set_waker(w);
        });
        builder.schedule(crate::tick::stage::INGEST_LOCAL, "plugin_host.engine", |s, _, tx| runtime::engine::poll(s, tx));
        builder.register_slot(&ui::frame_layout::FRAME_LAYOUT);
        builder.add_setup("plugin_host.frame_layout", ui::frame_layout::set_waker);
        builder.register_slot(&services::notifications::PLUGIN_NOTIFICATIONS);
        builder.register_slot(&ui::tooltip::TOOLTIP);
        builder.register_slot(&ui::titlebar_pill::PILL_ATTENTION);
        builder.schedule(crate::tick::stage::REACT_SHELL, "plugin_host.pill_attention", |s, _, tx| {
            ui::titlebar_pill::poll(s, tx)
        });
        builder.register_slot(&ui::dnd::DRAG);
        builder.register_slot(&ui::split_pane::SPLIT_PANE);
        builder.register_slot(&services::ui::LAYOUT_SCROLL);
        builder.register_slot(&ui::panel_scroll::MEDIA_SCROLL);
        builder.register_slot(&crate::popup::context::MESSAGE_MENU_SNAPSHOT);
        builder.register_slot(&ui::prompt_dialog::PROMPT_DIALOG);
        builder.register_slot(&ui::inspector::PLUGIN_INSPECTOR);
        builder.add_setup("plugin_host.inspector", ui::inspector::on_setup);
        builder
            .schedule(crate::tick::stage::REACT_PANELS, "plugin_host.inspector.poll", ui::inspector::poll)
            .after("panels.poll");
        builder.register_slot(&services::app_meta::WINDOW_VISIBILITY);
        #[cfg(not(target_arch = "wasm32"))]
        builder.register_slot(&runtime::lifecycle::WINDOW_DISPOSE);
        builder.register_slot(&runtime::boot::PLUGIN_ROOT_WATCHER);
        builder.register_slot(&runtime::lifecycle::BADGE_SCOPE_STAMP);
        builder.register_slot(&runtime::poll_state::PLUGIN_POLL_STATE);
        builder.register_slot(&runtime::sidecar::SIDECAR_GUI_SYNC);
        builder.register_slot(&memory::GC_CURSOR);
        builder.register_slot(&services::timeline::TIMELINE_NAV);
        builder.register_slot(&services::composer_state::COMPOSER_GHOST);
        builder.register_slot(&services::composer_state::COMPOSER_ATTACHMENTS);
        builder.register_slot(&services::comments::COMMENTS_BRIDGE);
        builder.register_slot(&super::native::sidebar::PLUGIN_PANEL_SIDEBARS);
        builder.register_slot(&super::native::tree::PLUGIN_TREE_HANDLES);
        builder.register_slot(&services::session::owners::SESSION_OWNERS);
        builder.register_slot(&services::mentions::PLUGIN_MENTIONS);
        builder.register_slot(&services::shaders::PLUGIN_SHADERS);
        builder.register_slot(&ui::widgets::CHART_HOVER);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        builder.register_slot(&super::native::custom_diff::CUSTOM_DIFFS);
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
                .with_is_open(|s| {
                    runtime::engine::ready(s).is_some()
                        && has_slot(s, opencode_plugin_spec::SlotName::WindowOverlay)
                })
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    // Read `cx.window_size()` only while a `window.overlay` plugin is running so
                    // vertical window resizes stay isolated on dormant/empty hosts; dormant plugins
                    // still run `window_overlay_slots` to trigger `dormant::want_now`.
                    let dims = if has_running_slot(s, opencode_plugin_spec::SlotName::WindowOverlay) {
                        let (w, h) = cx.window_size();
                        [w, h]
                    } else {
                        [0.0, 0.0]
                    };
                    window_overlay_slots(s, p, dims)
                }),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.popover")
                .with_is_open(|s| runtime::engine::ready(s).is_some() && s.plugins.overlay.is_open())
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    popover_view(s, p)
                })
                .above("plugin.window_overlay")
                .with_key(popover_key),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.tooltip")
                // Gate only on engine readiness so `ui::tooltip::overlay_impl` still clears pending state when closed.
                .with_is_open(|s| runtime::engine::ready(s).is_some())
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    ui::tooltip::overlay(s, p)
                })
                .above("plugin.popover")
                .with_key(ui::tooltip::on_key),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.dnd")
                .with_is_open(|s| runtime::engine::ready(s).is_some())
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    ui::dnd::overlay(s, p)
                })
                .above("plugin.tooltip")
                .with_key(ui::dnd::on_key),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.dialog.standard")
                .with_is_open(|s| runtime::engine::ready(s).is_some() && s.plugins.dialog.is_some())
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    dialog_view_in(s, p, cx, opencode_plugin_spec::DialogLayer::Standard)
                })
                .above(crate::mcp::SIGN_IN_OVERLAY_ID)
                .with_key(dialog_key_standard)
                .with_dismiss(requests::dismiss_dialog),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new(ui::inspector::OVERLAY_ID)
                .with_is_open(|s| runtime::engine::ready(s).is_some() && matches!(s.kernel.slots.get(&ui::inspector::PLUGIN_INSPECTOR).state, ui::inspector::InspectorState::Open(_)))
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
                .with_is_open(|s| runtime::engine::ready(s).is_some() && s.plugins.dialog.is_some())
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
                .with_is_open(|s| runtime::engine::ready(s).is_some() && ui::prompt_dialog::is_open(s))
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
