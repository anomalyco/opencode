//! Settings › Plugins: each plugin with where it runs from, its state, Reload and its switch,
//! then the settings rows each running plugin registered, under its name.

use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tx, col, row, text};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::icons::intern;
use crate::plugin_host::{Life, Plugin, Tier, dormant, reload_plugin, toggle};
use crate::view::UI_MED;

const STABLE: bool = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
    Some(channel) => matches!(channel.as_bytes(), b"stable"),
    None => false,
};

fn show_dev_untracked(app: &App) -> bool {
    !STABLE || (cfg!(feature = "knobs") && rune::Tracked::untracked(&app.diag.knobs).open)
}

fn show_dev(app: &App) -> bool {
    !STABLE || (cfg!(feature = "knobs") && app.diag.knobs.open)
}

fn listed_in_settings(lp: &Plugin, dev: bool) -> bool {
    if dev || lp.tier != Tier::Bundled {
        return true;
    }
    // Keep broken built-ins visible for recovery and previously-disabled built-ins restorable.
    matches!(lp.life, Life::Errored { .. } | Life::Refused(_) | Life::Disabled)
}

/// Scoped plugin surface version for the inline Settings `rune::region_with` boundary.
/// Tracks plugin lifecycle, settings pages/rows/tooltips, server auth actions on `Page::Servers`,
/// and rounded VM memory / console counts only while `Page::Extensions` is open.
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
    let dev = show_dev_untracked(app);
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
        dev,
    )
        .hash(&mut h);
    for pl in &plugins.list {
        let c = pl.half.contribs.borrow();
        let has_settings = !c.settings_pages.is_empty() || !c.settings.is_empty() || !c.menu_items.is_empty();
        drop(c);
        (pl.half.id.as_ref(), pl.life.listed(), pl.running(), pl.life.label(), pl.life.why()).hash(&mut h);
        if on_extensions && dev {
            pl.memory_bytes_split().hash(&mut h);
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

/// Settings › Plugins (`packages/app/src/runtime/plugin/extension-plugins.tsx`): shown only when
/// Settings is viewing the own local server. On `stable` (outside developer/knobs mode), healthy
/// built-in plugins stay hidden so users cannot disable core features (`Updater`, `Terminal`,
/// `Browser`, `Review`), and raw developer telemetry (`Inspect`, VM KB memory) stays hidden.
pub fn settings_section(s: &App, p: &Pal) -> Option<El> {
    let server = &s.kernel.slots.get(&crate::settings::SETTINGS_PAGES).server.key;
    let is_own = server.is_sidecar();
    let is_active = crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s));
    if !is_own && !is_active {
        return None;
    }
    let plugins = &rune::Tracked::untracked(&s.plugins).list;
    if plugins.is_empty() {
        return None;
    }
    let own_base = crate::servers::runtime::own_server().map(|srv| srv.base.trim_end_matches('/').to_owned());
    let target = server.as_str().trim_end_matches('/');
    let belongs = |lp: &Plugin| match lp.tier {
        Tier::Package => match lp.half.server.as_deref() {
            None => is_own,
            Some(srv) if is_own => own_base.as_deref() == Some(srv.trim_end_matches('/')),
            Some(srv) => srv.trim_end_matches('/') == target,
        },
        _ => true,
    };
    let dev = show_dev(s);
    let visible: Vec<&Plugin> = plugins.iter().filter(|lp| listed_in_settings(lp, dev) && belongs(lp)).collect();
    let own: Vec<El> = (0..plugins.len()).filter(|&i| belongs(&plugins[i])).filter_map(|i| plugin_rows(s, p, i)).collect();
    if visible.is_empty() && own.is_empty() {
        return None;
    }
    let mut root = col().key("plugins-settings").w_full().gap(32.0);
    if !visible.is_empty() {
        let rows: Vec<El> = visible
            .iter()
            .map(|lp| {
                let key = format!("plugin-{}", lp.manifest.id);
                let title = format!("{} {}", lp.manifest.name, lp.manifest.version);
                let row = crate::settings::setting(p, &key, &title, &status(lp, dev), controls(p, lp, dev));
                crate::settings::pages::revealed(p, crate::settings::reveal_of_app(s, &key), 20.0, row)
            })
            .collect();
        let list = crate::settings::list(p, "plugins-list", rows);
        root = root.child(crate::settings::section(p, "Plugins", list));
    }
    Some(root.children(own))
}

fn status(lp: &Plugin, dev: bool) -> String {
    let source = match lp.half.provenance.borrow().as_deref().filter(|s| !s.is_empty()) {
        Some(prov) => format!("{} ({prov})", lp.tier.label()),
        None => lp.tier.label().to_owned(),
    };
    let mut meta = if dev {
        format!("{source} · JS {} · {}", lp.manifest.contract, lp.life.label())
    } else {
        format!("{source} · {}", lp.life.label())
    };
    if dev {
        let mem = lp.memory_bytes();
        if mem > 0 {
            meta.push_str(" · ");
            meta.push_str(&format_memory(mem));
        }
    }
    let mut parts = vec![meta];
    parts.extend(lp.manifest.description.clone().filter(|d| !d.is_empty()));
    if !opencode_plugin_runtime::capabilities::is_privileged_tier(lp.tier) {
        let declared = opencode_plugin_runtime::capabilities::CapabilitySet::declared(&lp.manifest);
        if declared.is_empty() {
            parts.push(opencode_i18n::t!("rune.plugins.capabilities.readOnly").to_owned());
        } else {
            let list = opencode_plugin_runtime::capabilities::summary(declared);
            parts.push(opencode_i18n::t!("rune.plugins.capabilities.list", list = &list));
        }
    }
    parts.extend(lp.life.why().map(str::to_owned));
    if dev || lp.tier != Tier::Bundled {
        parts.push(lp.origin.describe());
    }
    parts.join("\n")
}

fn format_memory(bytes: usize) -> String {
    let kb = (bytes as f64 / 1024.0).round() as u64;
    if kb >= 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", kb.max(1))
    }
}

fn controls(p: &Pal, lp: &Plugin, dev: bool) -> El {
    let id = lp.manifest.id.clone();
    // On stable outside dev mode, built-ins cannot be disabled, but a previously-disabled one keeps
    // its OFF switch so the user can restore it.
    let allow_toggle = dev || lp.tier != Tier::Bundled || matches!(lp.life, Life::Disabled);
    let switchable = allow_toggle
        && matches!(lp.life, Life::Running(_) | Life::Reloading(_) | Life::Disabled | Life::Errored { .. } | Life::AwaitingTrust | Life::Dormant);
    let toggle = switchable.then(|| {
        let id = id.clone();
        // Enabled-but-failed plugins show ON so the switch disables them while Reload retries.
        let on = lp.life.listed() || matches!(lp.life, Life::Errored { .. });
        crate::settings::switch(p, &format!("plugin-switch-{id}"), on).on_press(move |app: &mut App, tx: &mut Tx| toggle(app, &id, tx))
    });
    let inspect = dev.then(|| {
        let id = id.clone();
        let label = opencode_i18n::t!("rune.plugins.inspect");
        with_prefixed_key("plugin-inspect-", &id, |k| row().key(k))
            .role("button")
            .label(label)
            .h(28.0)
            .px(10.0)
            .center()
            .radius(6.0)
            .border(0.5, p.border)
            .hover(p.hover)
            .press(p.pressed)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                super::inspector::open(app, id.clone(), tx);
            })
            .child(text(label).font(UI_MED).color(p.text))
    });
    let reload = matches!(lp.life, Life::Running(_) | Life::Errored { .. } | Life::Dormant).then(|| {
        let label = opencode_i18n::t!("rune.plugins.reload");
        with_prefixed_key("plugin-reload-", &id, |k| row().key(k))
            .role("button")
            .label(label)
            .h(28.0)
            .px(10.0)
            .center()
            .radius(6.0)
            .border(0.5, p.border)
            .hover(p.hover)
            .press(p.pressed)
            .on_press(move |app: &mut App, tx: &mut Tx| {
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
            })
            .child(text(label).font(UI_MED).color(p.text))
    });
    row().gap(8.0).center_y().children(inspect).children(reload).children(toggle)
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

/// Opens Settings › Extensions › Plugins on the server owning `plugin_id` and reveals its row.
pub(crate) fn open_plugin_settings(app: &mut App, plugin_id: &str, tx: &mut Tx) {
    use opencode_kit::servers::ServerKey;
    use crate::settings::pages::{ExtensionsTab, Page};
    use crate::settings::search;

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
