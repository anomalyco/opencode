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

/// Kernel feature registration for the PsychoScript (JS) plugin host's overlays and idle memory/dormancy rest hook.
pub struct PluginHostFeature;

impl opencode_kernel::Feature<App> for PluginHostFeature {
    fn id(&self) -> &'static str {
        "feature.plugin-host"
    }

    fn register(&self, builder: &mut opencode_kernel::KernelBuilder<App>) {
        builder.register_slot(&services::notifications::PLUGIN_NOTIFICATIONS);
        builder.register_slot(&ui::tooltip::TOOLTIP);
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
        builder.register_slot(&services::timeline::TIMELINE_NAV);
        builder.register_slot(&ui::virtual_list::VIRTUAL_LIST_SCROLL);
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
                    let p = crate::palette::pal(s.dark(cx));
                    window_overlay_slots(s, p)
                }),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.popover")
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = crate::palette::pal(s.dark(cx));
                    popover_view(s, p)
                })
                .above("plugin.window_overlay")
                .with_key(popover_key),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.tooltip")
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = crate::palette::pal(s.dark(cx));
                    ui::tooltip::overlay(s, p)
                })
                .above("plugin.popover")
                .with_key(ui::tooltip::on_key),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.dnd")
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = crate::palette::pal(s.dark(cx));
                    ui::dnd::overlay(s, p)
                })
                .above("plugin.tooltip")
                .with_key(ui::dnd::on_key),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.dialog.standard")
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = crate::palette::pal(s.dark(cx));
                    dialog_view_in(s, p, cx, opencode_plugin_spec::DialogLayer::Standard)
                })
                .above(crate::mcp::SIGN_IN_OVERLAY_ID),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new(ui::inspector::OVERLAY_ID)
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let p = crate::palette::pal(s.dark(cx));
                    ui::inspector::view(s, p, cx)
                })
                .above("dialog.move_recovery")
                .with_key(ui::inspector::key)
                .with_dismiss(ui::inspector::dismiss),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.dialog")
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let p = crate::palette::pal(s.dark(cx));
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
                    let p = crate::palette::pal(s.dark(cx));
                    ui::prompt_dialog::view(s, p, cx)
                })
                .above("plugin.dialog")
                .with_key(ui::prompt_dialog::key)
                .with_dismiss(ui::prompt_dialog::dismiss),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("plugin.trust")
                .with_render(crate::overlays::layer::PLUGIN_TOP, |s, cx| {
                    let p = crate::palette::pal(s.dark(cx));
                    trust_dialog(s, p, cx)
                })
                .above("plugin.tooltip"),
        );
        builder.add_rest("plugin_host.rest", |s, keep| {
            if !s.popup.is_open() {
                crate::popup::context::clear_message_menu_snapshot(s);
            }
            s.plugins.shared.images.borrow_mut().rest();
            s.plugins.session_sweep.borrow_mut().clear();
            s.plugins.last_usage.borrow_mut().retain(|id, _| keep(id));
            s.plugins.panel_listed.borrow_mut().retain(|(_, _, sid), _| sid.is_empty() || keep(sid));
            for p in s.plugins.list.iter() {
                p.half.resources.borrow_mut().retain(|key, _| {
                    let path = key.split_once('\n').map_or(key.as_str(), |(_, p)| p);
                    match path.strip_prefix("/api/session/").and_then(|r| r.split(['/', '?']).next()) {
                        Some(sid) if !sid.is_empty() && !matches!(sid, "active" | "status") => keep(sid),
                        _ => true,
                    }
                });
                let keep_surface = |key: &str| {
                    if key.starts_with("slot:session.")
                        && let Some(sid) = key.split(':').nth(3)
                        && !sid.is_empty()
                    {
                        return keep(sid);
                    }
                    true
                };
                let mut reads = p.half.reads.borrow_mut();
                reads.retain(|key, _| keep_surface(key));
                if reads.len() > 256 {
                    reads.retain(|key, _| !key.starts_with("slot:session.message."));
                }
                drop(reads);
                let mut failed = p.half.failed.borrow_mut();
                failed.retain(|key| keep_surface(key));
                if failed.len() > 256 {
                    failed.retain(|key| !key.starts_with("slot:session.message."));
                }
                drop(failed);
                let mut empty = p.half.empty.borrow_mut();
                let before = empty.len();
                empty.retain(|key| keep_surface(key));
                if empty.len() > 256 {
                    empty.retain(|key| !key.starts_with("slot:session.message."));
                }
                if empty.len() != before {
                    p.half.epoch.set(p.half.epoch.get() + 1);
                }
            }
            if s.tabs.is_empty() && matches!(&*s.route, crate::Route::Home) {
                dormant::sleep_unused(s);
            }
            memory::collect_garbage(s);
            #[cfg(feature = "alloc-sites")]
            memory::publish_vms(s);
        });
    }
}
