//! The native menu bar (macOS), as Desktop builds it from `DESKTOP_MENU` (`desktop-menu.ts`,
//! `native/menu.ts`): the app menu's plugin items after About (the Updater's Check for Updates), then Settings, Reload
//! Webview and Export Logs; File; Edit's Delete among the standard items; View; Go; and Help.
//! Rune's standard Edit and Window items and the app menu's About, Hide and Quit stay AppKit's.
//! An item a command binds shows the keys the command has now, so a change in Settings >
//! Shortcuts reaches the menu bar at once; the app's first frame puts the saved changes there
//! too. A language switch rebuilds it the same way, retitling these items and, through Rune's
//! labels (`language::label`), its menus and standard Edit items.

use std::sync::Mutex;

use opencode_i18n::t;
use rune::{AppHandle, MenuItem, Tx};

use crate::App;
use crate::app_menu::{Act, EditKey, run};
use crate::keymap::Bind;

static HANDLES: Mutex<Vec<AppHandle<App>>> = Mutex::new(Vec::new());

/// `item` with `bind`'s first chord as its key equivalent, none while the command is unbound.
pub fn keyed(item: MenuItem<App>, bind: Bind) -> MenuItem<App> {
    match bind.shortcut() {
        Some(keys) => item.key_equivalent(keys),
        None => item,
    }
}

/// `keyed` for a built-in plugin's command.
fn keyed_plugin(item: MenuItem<App>, bind: crate::keymap::PluginBind) -> MenuItem<App> {
    match bind.shortcut() {
        Some(keys) => item.key_equivalent(keys),
        None => item,
    }
}

/// `keyed`, but showing Desktop's accelerator `chord` while the command still answers to it
/// (New Session's ⌘N, where the command's first chord is ⌘T).
fn keyed_as(item: MenuItem<App>, bind: Bind, chord: &str) -> MenuItem<App> {
    let wanted = chord.parse::<rune::Chord>().ok().map(|c| c.to_string());
    if bind.keybind().chords().iter().any(|c| Some(c.to_string()) == wanted)
        && let Ok(keys) = chord.parse()
    {
        return item.key_equivalent(keys);
    }
    keyed(item, bind)
}

/// `item` with Desktop's fixed accelerator `keys`, for an action no command binds.
fn fixed(item: MenuItem<App>, keys: &str) -> MenuItem<App> {
    match keys.parse() {
        Ok(keys) => item.key_equivalent(keys),
        Err(_) => item,
    }
}

fn items_in(app: Option<&App>) -> Vec<MenuItem<App>> {
    let all_plugins = crate::plugin_host::menubar_items_in(app);
    let (app_plugins, other_plugins): (Vec<_>, Vec<_>) =
        all_plugins.iter().partition(|e| e.menu == "app");
    [
        self::app(&app_plugins, &all_plugins),
        file(),
        edit(),
        crate::find::menu_items(),
        view(),
        crate::history::menu_items(),
        go(),
        help(),
        other_plugins
            .iter()
            .map(|e| build_plugin_native_item(e, &all_plugins))
            .collect(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The app menu after About: plugin items with `after` omitted or `"about"` (the Updater's Check
/// for Updates, Desktop's `MenubarItem { menu: "app", after: "about" }`), then Settings, Reload
/// Webview, Restart, and Export Logs, followed by any remaining app-menu plugin items whose
/// `after` targets one of those built-in items.
fn app(
    app_plugins: &[&crate::plugin_host::contrib::MenubarEntry],
    all_plugins: &[crate::plugin_host::contrib::MenubarEntry],
) -> Vec<MenuItem<App>> {
    let (before_settings, after_builtin): (Vec<_>, Vec<_>) = app_plugins.iter().copied().partition(|e| {
        e.after
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .is_none_or(|a| a.eq_ignore_ascii_case("about"))
    });
    before_settings
        .into_iter()
        .map(|e| build_plugin_native_item(e, all_plugins))
        .chain([
            keyed(MenuItem::new(t!("desktop.menu.settings"), |s: &mut App, tx: &mut Tx| run(s, Act::Settings, tx)).id("App/Settings"), Bind::Settings).keys_first(),
            MenuItem::new(t!("desktop.menu.reloadWebview"), |s: &mut App, tx: &mut Tx| run(s, Act::Reload, tx)).id("App/ReloadWebview"),
            MenuItem::new(t!("desktop.menu.restart"), |_: &mut App, tx: &mut Tx| {
                crate::background_notice::mark_relaunch();
                tx.relaunch();
            })
            .id("App/Restart"),
            MenuItem::new(t!("desktop.menu.exportLogs"), |s: &mut App, tx: &mut Tx| run(s, Act::ExportLogs, tx)).id("App/ExportLogs"),
        ])
        .chain(after_builtin.into_iter().map(|e| build_plugin_native_item(e, all_plugins)))
        .collect()
}

fn build_plugin_native_item(
    entry: &crate::plugin_host::contrib::MenubarEntry,
    all_plugins: &[crate::plugin_host::contrib::MenubarEntry],
) -> MenuItem<App> {
    let key = entry.key;
    let mut item = MenuItem::with_action(entry.title.clone(), move |s: &mut App, tx: &mut Tx| {
        crate::plugin_host::run_menubar(s, key, tx);
    })
    .id(format!("Plugin/{key}"))
    .enabled(entry.enabled);
    if let Some(menu) = native_submenu_title(entry.menu) {
        item = item.menu(menu);
    }
    if let Some(after) = entry.after.as_deref().filter(|a| !a.is_empty())
        && let Some(native_target) = resolve_native_after(entry.menu, after, all_plugins)
    {
        item = item.after(native_target);
    }
    if let Some(bind) = entry.bind.as_deref()
        && let Ok(keys) = bind.parse()
    {
        item = item.key_equivalent(keys).keys_first();
    }
    item
}

fn resolve_native_after(
    menu: &str,
    after: &str,
    all_plugins: &[crate::plugin_host::contrib::MenubarEntry],
) -> Option<String> {
    let lower = after.to_ascii_lowercase();
    if menu == "app" && lower == "about" {
        return None;
    }
    if let Some(sib) = all_plugins.iter().find(|p| {
        p.menu == menu
            && (p.key.eq_ignore_ascii_case(after)
                || p.key.rsplit_once('.').is_some_and(|(_, short)| short.eq_ignore_ascii_case(after)))
    }) {
        return Some(format!("Plugin/{}", sib.key));
    }
    let mapped = match (menu, lower.as_str()) {
        ("app", "settings") => "App/Settings",
        ("app", "reload-webview" | "reload") => "App/ReloadWebview",
        ("app", "restart") => "App/Restart",
        ("app", "export-logs") => "App/ExportLogs",
        ("file", "new-session") => "File/NewSession",
        ("file", "new-window") => "File/NewWindow",
        ("file", "close-tab") => "File/CloseTab",
        ("file", "close-window") => "File/CloseWindow",
        ("file", "close-all") => "File/CloseAll",
        ("edit", "undo") => "undo:",
        ("edit", "redo") => "redo:",
        ("edit", "cut") => "cut:",
        ("edit", "copy") => "copy:",
        ("edit", "paste") => "paste:",
        ("edit", "delete") => "Edit/Delete",
        ("edit", "select-all") => "selectAll:",
        ("view", "toggle-sidebar") => "View/ToggleSidebar",
        ("view", "toggle-terminal") => "View/ToggleTerminal",
        ("view", "reload") => "View/Reload",
        ("view", "toggle-developer-tools") => "View/ToggleDeveloperTools",
        ("view", "actual-size") => "View/ActualSize",
        ("view", "zoom-in") => "View/ZoomIn",
        ("view", "zoom-out") => "View/ZoomOut",
        ("view", "toggle-full-screen") => "View/ToggleFullScreen",
        ("go", "previous-session") => "Go/PreviousSession",
        ("go", "next-session") => "Go/NextSession",
        ("help", "documentation") => "Help/Documentation",
        ("help", "support-forum") => "Help/SupportForum",
        ("help", "export-logs") => "Help/ExportLogs",
        ("help", "share-feedback") => "Help/ShareFeedback",
        ("help", "report-bug") => "Help/ReportBug",
        _ => after,
    };
    Some(mapped.to_owned())
}

fn native_submenu_title(menu: &str) -> Option<&'static str> {
    match menu {
        "file" => Some("File"),
        "edit" => Some("Edit"),
        "view" => Some("View"),
        "go" => Some("Go"),
        "window" => Some("Window"),
        "help" => Some("Help"),
        _ => None,
    }
}

/// New Window and Close Window take ⇧⌘N and ⇧⌘W before the window sees them, as Electron's
/// menu accelerators do (no command binds them on macOS; Close Tab's ⌘W would take ⇧⌘W).
/// Close Tab is Safari's: ⌘W goes to the window first (a focused panel's tab closes), and comes
/// ahead of the Window menu's Close, so it never closes the last window.
fn file() -> Vec<MenuItem<App>> {
    vec![
        keyed_as(MenuItem::new(t!("desktop.menu.newSession"), |s: &mut App, tx: &mut Tx| run(s, Act::NewSession, tx)).id("File/NewSession").menu("File"), Bind::TabNew, "mod+n").keys_first(),
        fixed(MenuItem::new(t!("desktop.menu.newWindow"), |s: &mut App, tx: &mut Tx| run(s, Act::NewWindow, tx)).id("File/NewWindow").menu("File"), "mod+shift+n"),
        MenuItem::separator().menu("File"),
        keyed(MenuItem::new(t!("command.tab.close"), |s: &mut App, tx: &mut Tx| run(s, Act::CloseTab, tx)).id("File/CloseTab").menu("File"), Bind::TabClose).keys_first(),
        fixed(MenuItem::new(t!("desktop.menu.closeWindow"), |s: &mut App, tx: &mut Tx| run(s, Act::CloseWindow, tx)).id("File/CloseWindow").menu("File"), "mod+shift+w"),
        // AppKit's Close All, behind Close Window while Option is held, as official Desktop's File menu has it.
        fixed(MenuItem::new(t!("rune.menu.file.closeAll"), |s: &mut App, tx: &mut Tx| run(s, Act::CloseAll, tx)).id("File/CloseAll").menu("File").alternate(), "mod+alt+shift+w"),
    ]
}

/// Delete, between the standard Paste and Select All; it sends the focused field Delete.
fn edit() -> Vec<MenuItem<App>> {
    vec![MenuItem::new(t!("desktop.menu.delete"), |s: &mut App, tx: &mut Tx| run(s, Act::Edit(EditKey::Delete), tx)).id("Edit/Delete").menu("Edit").after("paste:")]
}

/// Reload, Toggle Developer Tools and Toggle Full Screen take the keys Electron's roles give
/// them; Developer Tools are Rune's knobs.
fn view() -> Vec<MenuItem<App>> {
    vec![
        keyed(MenuItem::new(t!("desktop.menu.toggleSidebar"), |s: &mut App, tx: &mut Tx| run(s, Act::ToggleSidebar, tx)).id("View/ToggleSidebar").menu("View"), Bind::Sidebar).keys_first(),
        keyed_plugin(MenuItem::new(t!("desktop.menu.toggleTerminal"), |s: &mut App, tx: &mut Tx| run(s, Act::ToggleTerminal, tx)).id("View/ToggleTerminal").menu("View"), crate::keymap::TERMINAL_TOGGLE).keys_first(),
        MenuItem::separator().menu("View"),
        fixed(MenuItem::new(t!("desktop.menu.reload"), |s: &mut App, tx: &mut Tx| run(s, Act::Reload, tx)).id("View/Reload").menu("View"), "mod+r").keys_first(),
        fixed(MenuItem::new(t!("desktop.menu.toggleDeveloperTools"), |s: &mut App, tx: &mut Tx| run(s, Act::DevTools, tx)).id("View/ToggleDeveloperTools").menu("View"), "mod+alt+i").keys_first(),
        MenuItem::separator().menu("View"),
        fixed(MenuItem::new(t!("desktop.menu.actualSize"), |s: &mut App, tx: &mut Tx| run(s, Act::ActualSize, tx)).id("View/ActualSize").menu("View"), "mod+0").keys_first(),
        fixed(MenuItem::new(t!("desktop.menu.zoomIn"), |s: &mut App, tx: &mut Tx| run(s, Act::ZoomIn, tx)).id("View/ZoomIn").menu("View"), "mod+=").keys_first(),
        fixed(MenuItem::new(t!("desktop.menu.zoomOut"), |s: &mut App, tx: &mut Tx| run(s, Act::ZoomOut, tx)).id("View/ZoomOut").menu("View"), "mod+-").keys_first(),
        MenuItem::separator().menu("View"),
        fixed(MenuItem::new(t!("desktop.menu.toggleFullScreen"), |s: &mut App, tx: &mut Tx| run(s, Act::FullScreen, tx)).id("View/ToggleFullScreen").menu("View"), "ctrl+mod+f").keys_first(),
    ]
}

/// After Back and Forward (`history::menu_items`).
fn go() -> Vec<MenuItem<App>> {
    vec![
        MenuItem::separator().menu("Go"),
        keyed(MenuItem::new(t!("desktop.menu.previousSession"), |s: &mut App, tx: &mut Tx| run(s, Act::PreviousSession, tx)).id("Go/PreviousSession").menu("Go"), Bind::SessionPrev).keys_first(),
        keyed(MenuItem::new(t!("desktop.menu.nextSession"), |s: &mut App, tx: &mut Tx| run(s, Act::NextSession, tx)).id("Go/NextSession").menu("Go"), Bind::SessionNext).keys_first(),
    ]
}

fn help() -> Vec<MenuItem<App>> {
    vec![
        MenuItem::new(t!("desktop.menu.documentation"), |s: &mut App, tx: &mut Tx| run(s, Act::Open("https://opencode.ai/docs"), tx)).id("Help/Documentation").menu("Help"),
        MenuItem::new(t!("desktop.menu.supportForum"), |s: &mut App, tx: &mut Tx| run(s, Act::Open("https://discord.com/invite/opencode"), tx)).id("Help/SupportForum").menu("Help"),
        MenuItem::new(t!("desktop.menu.exportLogs"), |s: &mut App, tx: &mut Tx| run(s, Act::ExportLogs, tx)).id("Help/ExportLogs").menu("Help"),
        MenuItem::separator().menu("Help"),
        MenuItem::new(t!("desktop.menu.shareFeedback"), |s: &mut App, tx: &mut Tx| {
            run(s, Act::Open("https://github.com/anomalyco/opencode/issues/new?template=feature_request.yml"), tx)
        })
        .id("Help/ShareFeedback")
        .menu("Help"),
        MenuItem::new(t!("desktop.menu.reportBug"), |s: &mut App, tx: &mut Tx| run(s, Act::Open("https://github.com/anomalyco/opencode/issues/new?template=bug_report.yml"), tx))
            .id("Help/ReportBug")
            .menu("Help"),
    ]
}

/// Every window is an App with these items; the key window's are on the menu bar (Rune), and
/// they act in that window.
pub fn install(app: rune::App<App>) -> rune::App<App> {
    let app = items_in(None).into_iter().fold(app, |a, i| a.menu_item(i));
    HANDLES.lock().unwrap_or_else(|e| e.into_inner()).push(app.handle());
    app
}

/// Puts the commands' current keys, the language's words, and live plugin `enabled` state in
/// every window's items, so the next window to take focus brings them too; a closed window's App
/// answers `NotRunning` and keeps nothing. Off macOS, where the menu is drawn in the window from
/// the keymap each time it opens, Rune has no native menu and this does nothing.
pub fn refresh_in(app: Option<&App>) {
    for handle in HANDLES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        handle.set_menu(items_in(app)).ok();
    }
}

/// Same as [`refresh_in`] without an active `&App` (using cached dynamic plugin `enabled` state).
pub fn refresh() {
    refresh_in(None);
}
