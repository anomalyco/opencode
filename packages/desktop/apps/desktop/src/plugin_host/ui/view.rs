//! Settings › Extensions › Plugins: unified non-bundled GUI plugin rows (with `⋯` menu and
//! enable switch), plus any custom settings sections registered by running plugins.

use opencode_kit::servers::ServerKey;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tx, col, row};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::icons::intern;
use crate::plugin_host::runtime::sidecar;
use crate::plugin_host::{Life, Plugin, Tier, dormant, reload_plugin, toggle};
use crate::settings::GuiPluginRow;

fn listed_in_settings(lp: &Plugin) -> bool {
    lp.tier != Tier::Bundled
}

/// Scoped plugin surface version for the inline Settings `rune::region_with` boundary.
/// Tracks plugin lifecycle, settings pages/rows/tooltips, server auth actions on `Page::Servers`,
/// and console counts / open `plugin-menu-*` popups only while `Page::Extensions` is open.
pub(crate) fn settings_surfaces_version(app: &App) -> u64 {
    use std::hash::{Hash, Hasher};
    use crate::settings::pages::Page;

    let plugins = rune::Tracked::untracked(&app.plugins);
    let pages = app.kernel.slots.untracked(&crate::settings::SETTINGS_PAGES);
    let page = &pages.page;
    let on_extensions = matches!(page, Page::Extensions);
    let on_servers = matches!(page, Page::Servers);
    let on_local_server = pages.server.key.is_sidecar();
    let on_active_server = crate::servers::runtime::same_peer_key(&pages.server.key, crate::servers::runtime::active(app));
    let popup = on_extensions.then(|| rune::Tracked::untracked(&app.popup));
    let mut h = std::hash::DefaultHasher::new();
    (
        crate::plugin_host::epoch(),
        *app.appearance_state.reduced_motion,
        rune::Tracked::version(&app.plugins),
        super::tooltip::slot_version_any(app, &["page:", "page-actions:", "setting:", "server:"]),
        crate::plugin_host::server_sources::version(),
        on_extensions.then(crate::plugin_host::console::version),
        on_local_server,
        on_active_server,
    )
        .hash(&mut h);
    for pl in &plugins.list {
        let c = pl.half.contribs.borrow();
        let has_settings = !c.settings_pages.is_empty() || !c.settings.is_empty() || !c.menu_items.is_empty();
        drop(c);
        (pl.half.id.as_ref(), pl.life.listed(), pl.running(), pl.life.label(), pl.life.why()).hash(&mut h);
        if let Some(popup) = popup
            && listed_in_settings(pl)
        {
            with_prefixed_key("plugin-menu-", &pl.manifest.id, |k| popup.open_at(k)).hash(&mut h);
        }
        if has_settings || on_extensions || on_servers {
            pl.half.surface_version(pl.script()).hash(&mut h);
            for (key, deps) in pl.half.reads.borrow().iter() {
                if key.starts_with("page:")
                    || key.starts_with("page-actions:")
                    || key.starts_with("setting:")
                    || key.starts_with("server:")
                {
                    key.hash(&mut h);
                    for dep in deps {
                        super::surfaces::hash_dep_scoped(app, plugins, dep, &mut h);
                        // Settings › Updates says how far a check someone waits on is.
                        if matches!(dep, crate::plugin_host::cx::Dep::Updater) {
                            crate::updater::progress_revision_untracked(app).hash(&mut h);
                        }
                    }
                }
            }
        }
    }
    if on_servers {
        for c in crate::plugin_host::contributed_servers(app) {
            (
                c.key.as_str(),
                c.rec.state.as_str(),
                crate::plugin_host::servers::authenticating(c.key.as_str()),
                crate::plugin_host::servers::can_authenticate(c.key.as_str()),
            )
                .hash(&mut h);
        }
    }
    h.finish()
}

fn server_scope(s: &App) -> Option<(&ServerKey, &ServerKey, bool, bool, Option<String>)> {
    let server = &s.kernel.slots.get(&crate::settings::SETTINGS_PAGES).server.key;
    let active = crate::servers::runtime::active(s);
    let is_own = server.is_sidecar();
    let is_active = crate::servers::runtime::same_peer_key(server, active);
    if !is_own && !is_active {
        return None;
    }
    let own_base = crate::servers::runtime::own_server().map(|srv| srv.base.trim_end_matches('/').to_owned());
    Some((server, active, is_own, is_active, own_base))
}

fn belongs_to(lp: &Plugin, is_own: bool, own_base: Option<&str>, target: &str) -> bool {
    match lp.tier {
        Tier::Package => match lp.half.server.as_deref() {
            None => is_own,
            Some(srv) if is_own => own_base == Some(srv.trim_end_matches('/')),
            Some(srv) => srv.trim_end_matches('/') == target,
        },
        _ => true,
    }
}

/// Non-bundled GUI plugin rows for the unified `Settings › Extensions › Plugins` card when
/// Settings is viewing the own local server or the active server. Built-in (`Tier::Bundled`)
/// plugins are always hidden across all channels and lifecycle states.
pub fn gui_plugin_rows(s: &App, p: &Pal) -> Vec<GuiPluginRow> {
    let Some((server, active, is_own, is_active, own_base)) = server_scope(s) else {
        return Vec::new();
    };
    let plugins = &rune::Tracked::untracked(&s.plugins).list;
    if plugins.is_empty() {
        return Vec::new();
    }
    let target = server.as_str().trim_end_matches('/');
    let is_local_sidecar = !cfg!(target_arch = "wasm32") && crate::servers::runtime::is_local_sidecar(server);
    plugins
        .iter()
        .filter(|lp| listed_in_settings(lp) && belongs_to(lp, is_own, own_base.as_deref(), target))
        .map(|lp| {
            let trimmed = lp.manifest.name.trim();
            let name = if trimmed.is_empty() { lp.manifest.id.clone() } else { trimmed.to_owned() };
            let description = lp
                .manifest
                .description
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .map(str::to_owned);
            let server_id = (lp.tier == Tier::Package)
                .then(|| {
                    sidecar::server_id_for(server, &lp.manifest.id).or_else(|| {
                        if is_own {
                            sidecar::server_id_for(&ServerKey::sidecar(), &lp.manifest.id)
                        } else if is_active && active != server {
                            sidecar::server_id_for(active, &lp.manifest.id)
                        } else {
                            None
                        }
                    })
                })
                .flatten();
            let local_dir = (is_local_sidecar && lp.tier != Tier::Package)
                .then(|| lp.origin.dir().map(|d| d.to_string_lossy().into_owned()))
                .flatten();
            let reveal = with_prefixed_key("plugin-", &lp.manifest.id, |k| crate::settings::reveal_of_app(s, k));
            let controls = controls(s, p, lp, &name);
            GuiPluginRow {
                id: lp.manifest.id.clone(),
                server_id,
                local_dir,
                name,
                description,
                error: lp.life.why().map(str::to_owned),
                reveal,
                controls,
            }
        })
        .collect()
}

/// Plugin-registered custom settings sections (`ctx.AddSetting`) shown under
/// `Settings › Extensions › Plugins` when viewing the own local server or the active server.
pub fn settings_section(s: &App, p: &Pal) -> Option<El> {
    let (server, _active, is_own, _is_active, own_base) = server_scope(s)?;
    let plugins = &rune::Tracked::untracked(&s.plugins).list;
    if plugins.is_empty() {
        return None;
    }
    let target = server.as_str().trim_end_matches('/');
    let own: Vec<El> = (0..plugins.len())
        .filter(|&i| belongs_to(&plugins[i], is_own, own_base.as_deref(), target))
        .filter_map(|i| plugin_rows(s, p, i))
        .collect();
    if own.is_empty() {
        return None;
    }
    Some(col().key("plugins-settings").w_full().gap(32.0).children(own))
}

fn controls(s: &App, p: &Pal, lp: &Plugin, name: &str) -> El {
    let id = lp.manifest.id.clone();
    let anchor = format!("plugin-menu-{id}");
    let open = s.popup.open_at(&anchor);
    let can_reload = matches!(lp.life, Life::Running(_) | Life::Errored { .. } | Life::Dormant);
    let menu_id = id.clone();
    let menu_name = name.to_owned();
    let menu_anchor = anchor.clone();
    let more = opencode_ui::popup::dots_menu_button::<App>(
        p,
        anchor,
        format!("{}: {name}", opencode_i18n::t!("common.moreOptions")),
        20.0,
        open,
        move |app: &mut App, tx: &mut Tx| {
            let mut items = Vec::with_capacity(2);
            if can_reload {
                items.push(crate::popup::Item::new("reload", opencode_i18n::t!("rune.plugins.reload")));
            }
            items.push(crate::popup::Item::new("inspect", opencode_i18n::t!("rune.plugins.inspect")));
            let menu = crate::popup::Menu::new(menu_name.clone()).align(opencode_ui::popup::Align::End).gap(4.0).min_width(120.0).items(items).hug();
            let id = menu_id.clone();
            crate::popup::open(app, menu, menu_anchor.clone(), tx, move |app: &mut App, picked, tx| match picked {
                Some("reload") => {
                    tx.instant();
                    // A dormant one starts: what Reload gives a running one, its files' current setup.
                    if app.plugins.find(&id).is_some_and(|i| matches!(app.plugins.list[i].life, Life::Dormant)) {
                        app.plugins.clear_model_badges(&id, None);
                    }
                    if dormant::wake(app, &id, dormant::Why::Use) {
                        return;
                    }
                    if let Some(i) = app.plugins.find(&id) {
                        reload_plugin(app, i);
                    }
                }
                Some("inspect") => super::inspector::open(app, id, tx),
                _ => {}
            });
        },
    );
    let switchable = matches!(lp.life, Life::Running(_) | Life::Reloading(_) | Life::Disabled | Life::Errored { .. } | Life::Dormant);
    let toggle_el = switchable.then(|| {
        // Enabled-but-failed plugins show ON so the switch disables them while Reload retries.
        let on = lp.life.listed() || matches!(lp.life, Life::Errored { .. });
        crate::settings::switch(p, &format!("plugin-switch-{id}"), on)
            .on_press(move |app: &mut App, tx: &mut Tx| toggle(app, &id, tx))
    });
    row().gap(8.0).center_y().child(more).children(toggle_el)
}

/// The settings rows plugin `i` registered, under its name.
fn plugin_rows(s: &App, p: &Pal, i: usize) -> Option<El> {
    let lp = &rune::Tracked::untracked(&s.plugins).list[i];
    if !lp.running() {
        if !lp.half.contribs.borrow().settings.is_empty() {
            dormant::want_now(s, &lp.manifest.id);
        }
        return None;
    }
    let rows = super::surfaces::setting_rows(s, p, i);
    if rows.is_empty() {
        return None;
    }
    let card = crate::settings::settings_card(p, &format!("plugin-{}-settings", lp.manifest.id), rows.iter().map(|(k, t, d, c)| (k.clone(), t.as_str(), d.clone(), c.clone())));
    Some(crate::settings::section(p, intern(&lp.manifest.name), card))
}

/// Shows a start-failure toast for plugin `i` unless suppressed on the popped-out Settings window
/// or on an unfocused window while another window is open.
pub(crate) fn notify_start_failed(app: &mut App, i: usize) -> bool {
    if app.window.is_settings() {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if crate::windows::focused_main().is_some_and(|(id, _, _)| id != app.window.id) {
        return false;
    }
    let Some(lp) = app.plugins.list.get(i) else {
        return false;
    };
    let id = lp.manifest.id.clone();
    let trimmed = lp.manifest.name.trim();
    let name = if trimmed.is_empty() { id.clone() } else { trimmed.to_owned() };
    crate::status_toast::plugin_start_failed(app, id, &name);
    true
}

/// Opens Settings › Extensions › Plugins on the server owning `plugin_id` and reveals its row,
/// or opens the Plugin Inspector directly for a hidden built-in (`Tier::Bundled`) plugin.
pub(crate) fn open_plugin_settings(app: &mut App, plugin_id: &str, tx: &mut Tx) {
    use crate::settings::pages::{ExtensionsTab, Page};
    use crate::settings::search;

    if app.plugins.find(plugin_id).is_some_and(|i| app.plugins.list[i].tier == Tier::Bundled) {
        super::inspector::open(app, plugin_id.to_owned(), tx);
        return;
    }
    let own = crate::servers::runtime::own_server();
    let default_server = own
        .as_ref()
        .map_or_else(|| crate::servers::runtime::active(app).clone(), |_| ServerKey::sidecar());
    let server = app
        .plugins
        .find(plugin_id)
        .and_then(|i| {
            let lp = &app.plugins.list[i];
            if lp.tier == Tier::Package { lp.half.server.as_deref() } else { None }
        })
        .map_or(default_server, |srv| {
            let norm = srv.trim_end_matches('/');
            if own.as_ref().is_some_and(|s| s.base.trim_end_matches('/') == norm) {
                ServerKey::sidecar()
            } else {
                ServerKey::new(norm)
            }
        });
    crate::settings::reveal_setting(
        app,
        search::Entry {
            id: format!("plugin:{plugin_id}"),
            title: String::new(),
            description: String::new(),
            keywords: String::new(),
            owner: String::new(),
            where_: String::new(),
            page: Page::Extensions,
            target: Some(format!("plugin-{plugin_id}")),
            subtab: Some(ExtensionsTab::Plugins),
            top: false,
            entity: false,
            project: None,
            icon: Page::Extensions.icon(),
            server: Some(server),
        },
        tx,
    );
}
