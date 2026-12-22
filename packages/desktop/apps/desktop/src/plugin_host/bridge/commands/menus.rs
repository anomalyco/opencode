//! Host-menu plugin item query and execution helpers (`session.panel`, `server.add`, `server.row`,
//! `session.message`), split out of `bridge/commands.rs` to stay below the 800-line file cap.

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::cell::Cell;

use opencode_plugin_runtime::js::{Data, JsFn, map};
use rune::Tx;

use super::{Life, Tier, cx, dormant, eval_bool, intern, panels, spawn, wake_and_find_fn};
use crate::App;
use crate::plugin_host::bridge::command_flags;

pub type MenuItem = (&'static str, String, Option<String>, Option<String>, i64);

/// Plugin menu items of host menu `menu` (`session.panel`, `server.add`, `server.row`), as
/// `(key, title, description, icon, order)`.
pub fn menu_items(app: &App, menu: &str) -> Vec<MenuItem> {
    app.plugins
        .listed()
        .flat_map(|(_, p)| {
            p.half
                .contribs
                .borrow()
                .menu_items
                .iter()
                .filter(|c| c.spec.menu.as_str() == menu)
                .map(|c| {
                    (
                        c.key,
                        c.spec.title.clone(),
                        c.spec.description.clone(),
                        c.spec.icon.clone(),
                        c.spec.order.unwrap_or(0),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Plugin `session.panel` items for session `session`: those whose `when` takes it, each
/// `opened` and with its `detail` as that session answers them.
pub fn panel_menu_items(app: &App, i: usize, session: &str) -> Vec<crate::panels::PanelLauncherDesc> {
    let p = &rune::Tracked::untracked(&app.plugins).list[i];
    let plugin_id = p.manifest.id.as_str();
    let dormant_bundled = p.tier == Tier::Bundled && matches!(p.life, Life::Dormant);
    // A dormant plugin's item that answers `when` waits for it to start unless a native bundled
    // predicate handles it; the rest show from its record.
    let asleep_fn = |key: &str, name: &str| dormant::recorded_fn(app, plugin_id, "menu_items", key, name);
    let items: Vec<_> = p
        .half
        .contribs
        .borrow()
        .menu_items
        .iter()
        .filter(|c| {
            c.spec.menu == opencode_plugin_spec::MenuName::SessionPanel
                && (!asleep_fn(c.key, "when")
                    || (dormant_bundled
                        && command_flags::evaluate_panel_menu(app, plugin_id, c.key, "when", session)
                            == Some(true)))
        })
        .map(|c| (c.key, c.spec.clone(), c.f("when").cloned(), c.f("opened").cloned(), c.f("detail").cloned()))
        .collect();
    let session_arg = [Data::String(session.to_owned())];
    items
        .into_iter()
        .filter(|(key, _, when, _, _)| {
            when.as_ref().is_none_or(|f| {
                panels::answer(app, i, &format!("when:{key}:{session}"), f, &session_arg) == Some(Data::Bool(true))
            })
        })
        .map(|(key, s, _, opened, detail)| {
            let ask = |what: &str, f: &JsFn| panels::answer(app, i, &format!("{what}:{key}:{session}"), f, &session_arg);
            let opened = match opened.as_ref() {
                Some(f) => ask("opened", f) == Some(Data::Bool(true)),
                None if dormant_bundled && asleep_fn(key, "opened") => {
                    command_flags::evaluate_panel_menu(app, plugin_id, key, "opened", session) == Some(true)
                }
                None => false,
            };
            let detail = match detail.as_ref().and_then(|f| ask("detail", f)) {
                Some(Data::String(d)) => Some(d),
                _ => s.description.clone(),
            };
            let icon = crate::plugin_host::icons::resolve(plugin_id, s.icon.as_deref().unwrap_or("plus"));
            crate::panels::PanelLauncherDesc::new(intern(&s.id), s.title, icon, s.order.unwrap_or(0) as i32)
                .description(detail)
                .command(s.keybind.as_deref().map(intern))
                .opened(opened)
        })
        .collect()
}

/// One evaluated `session.message` plugin menu item for a timeline message.
pub struct MessageMenuItem {
    pub key: &'static str,
    pub title: String,
    pub icon: Option<rune::IconSource>,
    pub enabled: bool,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[derive(Clone, Copy)]
struct MessageMenuHooks {
    items: fn(&App, &str, &str, &str, &str) -> Vec<MessageMenuItem>,
    run: fn(&mut App, &str, &str, &str, &str, &str, &mut Tx) -> bool,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
thread_local! {
    static HOOKS: Cell<Option<MessageMenuHooks>> = const { Cell::new(None) };
}

/// Installs the live `session.message` menu evaluation and dispatch hooks from `psychoscript`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline(never)]
pub(in crate::plugin_host) fn install_message_menu_hooks() {
    HOOKS.set(Some(MessageMenuHooks {
        items: message_menu_items_impl,
        run: run_message_menu_item_impl,
    }));
}

fn message_ctx_data(session: &str, message_id: &str, role: &str, text: &str) -> Data {
    map([
        ("sessionId", Data::String(session.to_owned())),
        ("messageId", Data::String(message_id.to_owned())),
        ("role", Data::String(role.to_owned())),
        ("text", Data::String(text.to_owned())),
    ])
}

/// Plugin `session.message` menu items offered for `(session, message_id, role, text)`.
pub fn message_menu_items(app: &App, session: &str, message_id: &str, role: &str, text: &str) -> Vec<MessageMenuItem> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        message_menu_items_impl(app, session, message_id, role, text)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(hooks) = HOOKS.get() {
            return (hooks.items)(app, session, message_id, role, text);
        }
        // `adopted_script()` can only be `Some` after `load_psychoscript_engine` installs `HOOKS`;
        // while unloaded, still request wake for any dormant plugin declaring `session.message`.
        for (_, p) in app.plugins.listed() {
            let running = p.running();
            debug_assert!(!running, "message_menu_items called before psychoscript hooks installed");
            if running {
                continue;
            }
            let has_item = p
                .half
                .contribs
                .borrow()
                .menu_items
                .iter()
                .any(|c| c.spec.menu == opencode_plugin_spec::MenuName::SessionMessage);
            if has_item {
                dormant::want_now(app, &p.manifest.id);
            }
        }
        Vec::new()
    }
}

fn message_menu_items_impl(app: &App, session: &str, message_id: &str, role: &str, text: &str) -> Vec<MessageMenuItem> {
    let args = [Data::String(message_id.to_owned()), message_ctx_data(session, message_id, role, text)];
    let mut out = Vec::new();
    for (i, p) in app.plugins.listed() {
        let entries: Vec<_> = p
            .half
            .contribs
            .borrow()
            .menu_items
            .iter()
            .filter(|c| c.spec.menu == opencode_plugin_spec::MenuName::SessionMessage)
            .map(|c| (c.key, c.spec.clone(), c.f("when").cloned(), c.f("enabled").cloned()))
            .collect();
        if entries.is_empty() {
            continue;
        }
        if !p.running() {
            dormant::want_now(app, &p.manifest.id);
            continue;
        }
        let Some(script) = app.plugins.list[i].adopted_script() else { continue };
        let plugin_id = app.plugins.list[i].manifest.id.as_str();
        for (key, spec, when, enabled_fn) in entries {
            if let Some(f) = when
                && !cx::enter(app, || eval_bool(script, &f, &args, false))
            {
                continue;
            }
            let enabled = enabled_fn.is_none_or(|f| cx::enter(app, || eval_bool(script, &f, &args, true)));
            let icon = spec.icon.as_deref().map(|name| crate::plugin_host::icons::resolve(plugin_id, name));
            out.push((spec.order.unwrap_or(0), MessageMenuItem { key, title: spec.title, icon, enabled }));
        }
    }
    out.sort_by_key(|(order, _)| *order);
    out.into_iter().map(|(_, item)| item).collect()
}

/// Plugin `server.row` menu items offered for `server_key`, as `(key, title, enabled)`.
pub fn server_row_menu_items(app: &App, server_key: &str) -> Vec<(String, String, bool)> {
    let args = [Data::String(server_key.to_owned())];
    let mut out = Vec::new();
    for (i, p) in app.plugins.listed() {
        let entries: Vec<_> = p
            .half
            .contribs
            .borrow()
            .menu_items
            .iter()
            .filter(|c| c.spec.menu == opencode_plugin_spec::MenuName::ServerRow)
            .map(|c| (c.key, c.spec.clone(), c.f("when").cloned(), c.f("enabled").cloned()))
            .collect();
        if entries.is_empty() {
            continue;
        }
        if !p.running() {
            dormant::want_now(app, &p.manifest.id);
            continue;
        }
        let Some(script) = app.plugins.list[i].adopted_script() else { continue };
        for (key, spec, when, enabled_fn) in entries {
            if let Some(f) = when
                && !cx::enter(app, || eval_bool(script, &f, &args, false))
            {
                continue;
            }
            let enabled = enabled_fn.is_none_or(|f| cx::enter(app, || eval_bool(script, &f, &args, true)));
            out.push((spec.order.unwrap_or(0), (key.to_owned(), spec.title, enabled)));
        }
    }
    out.sort_by_key(|(order, _)| *order);
    out.into_iter().map(|(_, item)| item).collect()
}

fn find_menu_fn(app: &mut App, key: &str, name: &str) -> Option<(usize, JsFn)> {
    crate::plugin_host::runtime::boot::adopt_later_for_menu(app, key);
    wake_and_find_fn(
        app,
        |c| c.menu_items.iter().any(|c| c.key == key),
        |c| c.menu_items.iter().find(|c| c.key == key)?.f(name).cloned(),
    )
}

/// Runs plugin `session.message` menu item `key` for `(session, message_id, role, text)`.
pub fn run_message_menu_item(
    app: &mut App,
    key: &str,
    session: &str,
    message_id: &str,
    role: &str,
    text: &str,
    tx: &mut Tx,
) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        run_message_menu_item_impl(app, key, session, message_id, role, text, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        // `plugin-msg:*` entries are only emitted once `message_menu_items` runs with `HOOKS` installed.
        HOOKS.get().is_some_and(|hooks| (hooks.run)(app, key, session, message_id, role, text, tx))
    }
}

fn run_message_menu_item_impl(
    app: &mut App,
    key: &str,
    session: &str,
    message_id: &str,
    role: &str,
    text: &str,
    tx: &mut Tx,
) -> bool {
    let Some((i, f)) = find_menu_fn(app, key, "run") else { return false };
    spawn(
        app,
        i,
        &f,
        &[Data::String(message_id.to_owned()), message_ctx_data(session, message_id, role, text)],
        tx,
    );
    true
}

/// Runs plugin menu item `key` for `target`; false when it isn't one.
pub fn run_menu_item(app: &mut App, key: &str, target: &str, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    let wake_owner = crate::plugin_host::runtime::psbc_web::menu_owner_before_wake(app, key);
    let Some((i, f)) = find_menu_fn(app, key, "run") else {
        #[cfg(target_arch = "wasm32")]
        return crate::plugin_host::runtime::psbc_web::queue_menu_item_if_loading(app, wake_owner, key, target);
        #[cfg(not(target_arch = "wasm32"))]
        return false;
    };
    let args = if target.is_empty() { Vec::new() } else { vec![Data::String(target.to_owned())] };
    spawn(app, i, &f, &args, tx);
    true
}

/// Runs menu item `key`'s `hover`, when it has one, for `target`.
pub fn hover_menu_item(app: &mut App, key: &str, target: &str, tx: &mut Tx) {
    if let Some((owner, _)) = key.split_once('.')
        && rune::Tracked::untracked(&app.plugins).dormant.asleep.contains_key(owner)
        && !dormant::recorded_fn(app, owner, "menu_items", key, "hover")
    {
        return;
    }
    if let Some((i, f)) = find_menu_fn(app, key, "hover") {
        spawn(app, i, &f, &[Data::String(target.to_owned())], tx);
    }
}

/// Plugin `session.row` menu items offered for `session_id`, as `(key, title, enabled, icon)`.
pub fn session_row_menu_items(app: &App, session_id: &str) -> Vec<(String, String, bool, Option<rune::IconSource>)> {
    let args = [Data::String(session_id.to_owned())];
    let mut out = Vec::new();
    for (i, p) in app.plugins.listed() {
        let entries: Vec<_> = p
            .half
            .contribs
            .borrow()
            .menu_items
            .iter()
            .filter(|c| c.spec.menu == opencode_plugin_spec::MenuName::SessionRow)
            .map(|c| (c.key, c.spec.clone(), c.f("when").cloned(), c.f("enabled").cloned()))
            .collect();
        if entries.is_empty() {
            continue;
        }
        if !p.running() {
            dormant::want_now(app, &p.manifest.id);
            continue;
        }
        let Some(script) = app.plugins.list[i].adopted_script() else { continue };
        let pid = app.plugins.list[i].manifest.id.as_str();
        for (key, spec, when, enabled_fn) in entries {
            if let Some(f) = when
                && !cx::enter(app, || eval_bool(script, &f, &args, false))
            {
                continue;
            }
            let enabled = enabled_fn.is_none_or(|f| cx::enter(app, || eval_bool(script, &f, &args, true)));
            let icon = spec.icon.as_deref().map(|n| crate::plugin_host::icons::resolve(pid, n));
            out.push((spec.order.unwrap_or(0), (key.to_owned(), spec.title, enabled, icon)));
        }
    }
    out.sort_by_key(|(order, _)| *order);
    out.into_iter().map(|(_, item)| item).collect()
}

/// Plugin `composer.add` menu items honoring `when`, `enabled`, and stable `order` sorting.
pub fn composer_add_menu_items(app: &App) -> Vec<(String, String, bool, Option<rune::IconSource>)> {
    let mut out = Vec::new();
    for (i, p) in app.plugins.listed() {
        let entries: Vec<_> = p
            .half
            .contribs
            .borrow()
            .menu_items
            .iter()
            .filter(|c| c.spec.menu == opencode_plugin_spec::MenuName::ComposerAdd)
            .map(|c| (c.key, c.spec.clone(), c.f("when").cloned(), c.f("enabled").cloned()))
            .collect();
        if entries.is_empty() {
            continue;
        }
        if !p.running() {
            dormant::want_now(app, &p.manifest.id);
            continue;
        }
        let Some(script) = app.plugins.list[i].adopted_script() else { continue };
        let pid = app.plugins.list[i].manifest.id.as_str();
        for (key, spec, when, enabled_fn) in entries {
            if let Some(f) = when
                && !cx::enter(app, || eval_bool(script, &f, &[], false))
            {
                continue;
            }
            let enabled = enabled_fn.is_none_or(|f| cx::enter(app, || eval_bool(script, &f, &[], true)));
            let icon = spec.icon.as_deref().map(|n| crate::plugin_host::icons::resolve(pid, n));
            out.push((spec.order.unwrap_or(0), (key.to_owned(), spec.title, enabled, icon)));
        }
    }
    out.sort_by_key(|(order, _)| *order);
    out.into_iter().map(|(_, item)| item).collect()
}

/// Checks whether a running `AddLinkHandler` matches `href` and reports `exists(link)`.
/// Returns `None` when no matching handler supplies an `exists` callback.
pub fn link_handler_exists(app: &App, href: &str) -> Option<bool> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mut handlers: Vec<(usize, i64, JsFn, Option<JsFn>)> = plugins
        .running()
        .flat_map(|(i, p)| {
            p.half
                .contribs
                .borrow()
                .link_handlers
                .iter()
                .filter_map(|c| {
                    Some((i, c.spec.priority.unwrap_or(0), c.f("match")?.clone(), c.f("exists").cloned()))
                })
                .collect::<Vec<_>>()
        })
        .collect();
    if handlers.is_empty() {
        return None;
    }
    handlers.sort_by_key(|h| -h.1);
    let args = [map([("href", Data::String(href.to_owned()))])];
    for (i, _, matches, exists) in handlers {
        let Some(script) = plugins.list[i].adopted_script() else { continue };
        if eval_bool(script, &matches, &args, false) {
            return exists.map(|f| eval_bool(script, &f, &args, false));
        }
    }
    None
}