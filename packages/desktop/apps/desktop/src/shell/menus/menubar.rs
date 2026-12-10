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
    if let Some(keys) = bind.shortcut() { item.key_equivalent(keys) } else { item }
}

/// `keyed` for a built-in plugin's command.
fn keyed_plugin(item: MenuItem<App>, bind: crate::keymap::PluginBind) -> MenuItem<App> {
    if let Some(keys) = bind.shortcut() { item.key_equivalent(keys) } else { item }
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
    if let Ok(keys) = keys.parse() { item.key_equivalent(keys) } else { item }
}

fn act_item(menu: Option<&'static str>, id: &'static str, label: &'static str, act: Act) -> MenuItem<App> {
    let item = MenuItem::with_action(label, move |s: &mut App, tx: &mut Tx| run(s, act, tx)).id(id);
    if let Some(m) = menu { item.menu(m) } else { item }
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
            keyed(act_item(None, "App/Settings", t!("desktop.menu.settings"), Act::Settings), Bind::Settings).keys_first(),
            act_item(None, "App/ReloadWebview", t!("desktop.menu.reloadWebview"), Act::Reload),
            MenuItem::new(t!("desktop.menu.restart"), |_: &mut App, tx: &mut Tx| {
                crate::background_notice::mark_relaunch();
                tx.relaunch();
            })
            .id("App/Restart"),
            act_item(None, "App/ExportLogs", t!("desktop.menu.exportLogs"), Act::ExportLogs),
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
    .id(["Plugin/", key].concat())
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
        return Some(["Plugin/", sib.key].concat());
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
    let m = Some("File");
    vec![
        keyed_as(act_item(m, "File/NewSession", t!("desktop.menu.newSession"), Act::NewSession), Bind::TabNew, "mod+n").keys_first(),
        fixed(act_item(m, "File/NewWindow", t!("desktop.menu.newWindow"), Act::NewWindow), "mod+shift+n"),
        MenuItem::separator().menu("File"),
        keyed(act_item(m, "File/CloseTab", t!("command.tab.close"), Act::CloseTab), Bind::TabClose).keys_first(),
        fixed(act_item(m, "File/CloseWindow", t!("desktop.menu.closeWindow"), Act::CloseWindow), "mod+shift+w"),
        // AppKit's Close All, behind Close Window while Option is held, as official Desktop's File menu has it.
        fixed(act_item(m, "File/CloseAll", t!("rune.menu.file.closeAll"), Act::CloseAll).alternate(), "mod+alt+shift+w"),
    ]
}

/// Delete, between the standard Paste and Select All; it sends the focused field Delete.
fn edit() -> Vec<MenuItem<App>> {
    vec![act_item(Some("Edit"), "Edit/Delete", t!("desktop.menu.delete"), Act::Edit(EditKey::Delete)).after("paste:")]
}

/// Reload and Toggle Full Screen take the keys Electron's roles give them; Developer Tools are
/// Rune's knobs (`Bind::Knobs`).
fn view() -> Vec<MenuItem<App>> {
    let m = Some("View");
    vec![
        keyed(act_item(m, "View/ToggleSidebar", t!("desktop.menu.toggleSidebar"), Act::ToggleSidebar), Bind::Sidebar).keys_first(),
        keyed_plugin(act_item(m, "View/ToggleTerminal", t!("desktop.menu.toggleTerminal"), Act::ToggleTerminal), crate::keymap::TERMINAL_TOGGLE).keys_first(),
        MenuItem::separator().menu("View"),
        fixed(act_item(m, "View/Reload", t!("desktop.menu.reload"), Act::Reload), "mod+r").keys_first(),
        keyed(act_item(m, "View/ToggleDeveloperTools", t!("desktop.menu.toggleDeveloperTools"), Act::DevTools), Bind::Knobs).keys_first(),
        MenuItem::separator().menu("View"),
        fixed(act_item(m, "View/ActualSize", t!("desktop.menu.actualSize"), Act::ActualSize), "mod+0").keys_first(),
        fixed(act_item(m, "View/ZoomIn", t!("desktop.menu.zoomIn"), Act::ZoomIn), "mod+=").keys_first(),
        fixed(act_item(m, "View/ZoomOut", t!("desktop.menu.zoomOut"), Act::ZoomOut), "mod+-").keys_first(),
        MenuItem::separator().menu("View"),
        fixed(act_item(m, "View/ToggleFullScreen", t!("desktop.menu.toggleFullScreen"), Act::FullScreen), "ctrl+mod+f").keys_first(),
    ]
}

/// After Back and Forward (`history::menu_items`).
fn go() -> Vec<MenuItem<App>> {
    let m = Some("Go");
    vec![
        MenuItem::separator().menu("Go"),
        keyed(act_item(m, "Go/PreviousSession", t!("desktop.menu.previousSession"), Act::PreviousSession), Bind::SessionPrev).keys_first(),
        keyed(act_item(m, "Go/NextSession", t!("desktop.menu.nextSession"), Act::NextSession), Bind::SessionNext).keys_first(),
    ]
}

fn help() -> Vec<MenuItem<App>> {
    let m = Some("Help");
    vec![
        act_item(m, "Help/Documentation", t!("desktop.menu.documentation"), Act::Open("https://opencode.ai/docs")),
        act_item(m, "Help/SupportForum", t!("desktop.menu.supportForum"), Act::Open("https://discord.com/invite/opencode")),
        act_item(m, "Help/ExportLogs", t!("desktop.menu.exportLogs"), Act::ExportLogs),
        MenuItem::separator().menu("Help"),
        act_item(m, "Help/ShareFeedback", t!("desktop.menu.shareFeedback"), Act::Open("https://github.com/anomalyco/opencode/issues/new?template=feature_request.yml")),
        act_item(m, "Help/ReportBug", t!("desktop.menu.reportBug"), Act::Open("https://github.com/anomalyco/opencode/issues/new?template=bug_report.yml")),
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
