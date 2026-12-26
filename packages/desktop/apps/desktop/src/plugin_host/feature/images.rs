//! Pin visible plugin images before trimming decoded pixels.

use super::{PluginHostFeature, surface_key_session};
use crate::App;

impl PluginHostFeature {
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
                    || surface.starts_with("slot:window.left:")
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
}
