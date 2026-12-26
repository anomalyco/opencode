//! The native menu bar (macOS), as Desktop builds it from `DESKTOP_MENU` (`desktop-menu.ts`,
//! `native/menu.ts`): the app menu's plugin items after About (the Updater's Check for Updates),
//! then Install CLI, Settings, Reload Webview, Restart and Export Logs; File; Edit's Delete among
//! the standard items; View; Go; and Help.
//! Rune's standard Edit and Window items and the app menu's About, Hide and Quit stay AppKit's.
//! An item a command binds shows the keys the command has now, so a change in Settings >
//! Shortcuts reaches the menu bar at once; the app's first frame puts the saved changes there
//! too. A language switch rebuilds it the same way, retitling these items and, through Rune's
//! labels (`language::label`), its menus and standard Edit items.

use std::sync::Mutex;

use opencode_i18n::t;
use rune::{AppHandle, MenuError, MenuItem, Tx};

use crate::App;
use crate::app_menu::{Act, BUG_URL, EditKey, FEEDBACK_URL, run};
use crate::keymap::Bind;

/// Lifecycle of one registered window's [`AppHandle`] in `HANDLES`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HandlePhase {
    /// Registered by `install` before its Rune host has attached its `MenuGuard`.
    Starting,
    /// Confirmed running (`set_menu` succeeded at least once); a subsequent `NotRunning`
    /// means the window closed and can be pruned permanently.
    Running,
}

#[derive(Clone, Copy)]
enum HandleEvent {
    Applied,
    NotRunning,
    Unsupported,
    OtherError,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HandleEffect {
    Keep,
    Prune,
}

impl HandlePhase {
    fn step(&mut self, event: HandleEvent) -> HandleEffect {
        match (*self, event) {
            (_, HandleEvent::Applied) => {
                *self = Self::Running;
                HandleEffect::Keep
            }
            (Self::Starting, HandleEvent::NotRunning | HandleEvent::Unsupported) => {
                HandleEffect::Keep
            }
            (Self::Running, HandleEvent::NotRunning | HandleEvent::Unsupported) => {
                HandleEffect::Prune
            }
            (_, HandleEvent::OtherError) => HandleEffect::Keep,
        }
    }
}

struct RegisteredHandle {
    handle: AppHandle<App>,
    phase: HandlePhase,
}

static HANDLES: Mutex<Vec<RegisteredHandle>> = Mutex::new(Vec::new());

/// Approximate heap bytes retained by registered native menubar window handles (non-blocking).
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    HANDLES
        .try_lock()
        .map_or(0, |h| h.capacity().saturating_mul(size_of::<RegisteredHandle>()))
}

/// Whether periodic `app_half` menubar polling is active (macOS AppKit menu bar, or headless
/// runs where scripts can dispatch menu items on any OS). On live Windows (custom titlebar,
/// Win32 menu bar unattached), Linux, and web, `app_menu` builds on open instead.
#[inline]
pub(crate) fn is_active() -> bool {
    cfg!(target_os = "macos") || crate::headless()
}

/// Whether `AppHandle::set_menu` can succeed on this platform/mode (macOS, Windows, or headless).
/// Live Linux and web always return `MenuError::Unsupported`, so registering handles there would
/// retain `Starting` entries without ever transitioning to `Running`.
#[inline]
fn can_refresh() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows")) || crate::headless()
}

/// Whether this launch needs the native `MenuItem` tree installed before window creation.
/// Live web (`wasm32`) discards native menus (the menu is built on open in `app_menu`); native
/// targets keep them installed for macOS AppKit, Windows, Linux (`com.canonical.dbusmenu` global
/// menu export via Rune's `dbus` feature), and `--inspect-socket` / `--native --script` dispatch.
#[inline]
fn needs_native_menu() -> bool {
    !cfg!(target_arch = "wasm32") || crate::headless()
}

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
/// for Updates, Desktop's `MenubarItem { menu: "app", after: "about" }`), then Install CLI,
/// Settings, Reload Webview, Restart, and Export Logs, followed by any remaining app-menu plugin
/// items whose `after` targets one of those built-in items.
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
            act_item(None, "App/InstallCli", t!("desktop.menu.installCli"), Act::InstallCli),
            keyed(act_item(None, "App/Settings", t!("desktop.menu.settings"), Act::Settings), Bind::Settings).keys_first(),
            act_item(None, "App/ReloadWebview", t!("desktop.menu.reloadWebview"), Act::Reload),
            MenuItem::new(t!("desktop.menu.restart"), |_: &mut App, tx: &mut Tx| {
                crate::background_notice::relaunch(tx);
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
    let shortcut = match crate::keymap::overrides::bindings(key) {
        Some(kb) => kb
            .sequences()
            .iter()
            .find(|seq| seq.len() == 1)
            .and_then(|seq| seq.chords().first())
            .and_then(|c| c.to_string().parse::<rune::Shortcut>().ok()),
        None => entry.bind.as_deref().and_then(|bind| bind.parse::<rune::Shortcut>().ok()),
    };
    if let Some(keys) = shortcut {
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
        ("app", "install-cli") => "App/InstallCli",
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
        keyed(act_item(m, "View/ActualSize", t!("desktop.menu.actualSize"), Act::ActualSize), Bind::ZoomReset).keys_first(),
        keyed(act_item(m, "View/ZoomIn", t!("desktop.menu.zoomIn"), Act::ZoomIn), Bind::ZoomIn).keys_first(),
        keyed(act_item(m, "View/ZoomOut", t!("desktop.menu.zoomOut"), Act::ZoomOut), Bind::ZoomOut).keys_first(),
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
        act_item(m, "Help/ShareFeedback", t!("desktop.menu.shareFeedback"), Act::Open(FEEDBACK_URL)),
        act_item(m, "Help/ReportBug", t!("desktop.menu.reportBug"), Act::Open(BUG_URL)),
    ]
}

/// Every window is an App with these items; the key window's are on the menu bar (Rune), and
/// they act in that window. Skips allocating the native `MenuItem` tree on live web (`wasm32`)
/// where the platform discards it while preserving macOS, Windows, Linux `dbus` global menus, and
/// `--inspect-socket` / `--native --script` dispatch by ID.
pub fn install(app: rune::App<App>) -> rune::App<App> {
    if !needs_native_menu() {
        return app;
    }
    let app = items_in(None).into_iter().fold(app, |a, i| a.menu_item(i));
    if can_refresh() {
        let handle = app.handle();
        let mut handles = HANDLES.lock().unwrap_or_else(|e| e.into_inner());
        handles.push(RegisteredHandle { handle, phase: HandlePhase::Starting });
    }
    app
}

/// Puts the commands' current keys, the language's words, and live plugin `enabled` state in
/// every live window's items, pruning closed windows whose App answers `NotRunning` once it has
/// run. Builds the menu descriptor list once outside the lock instead of once per window. On live
/// Linux and web, where `set_menu` is unsupported and the menu is drawn in the window on open,
/// this is a no-op.
pub fn refresh_in(app: Option<&App>) {
    if !can_refresh() {
        return;
    }
    {
        let handles = HANDLES.lock().unwrap_or_else(|e| e.into_inner());
        if handles.is_empty() {
            return;
        }
    }
    let mut items = Some(items_in(app));
    let mut handles = HANDLES.lock().unwrap_or_else(|e| e.into_inner());
    let mut remaining = handles.len();
    handles.retain_mut(|entry| {
        remaining -= 1;
        let batch = if remaining == 0 {
            items.take().unwrap_or_default()
        } else {
            items.as_ref().map_or_else(Vec::new, Clone::clone)
        };
        let event = match entry.handle.set_menu(batch) {
            Ok(()) => HandleEvent::Applied,
            Err(MenuError::NotRunning) => HandleEvent::NotRunning,
            Err(MenuError::Unsupported) => HandleEvent::Unsupported,
            Err(_) => HandleEvent::OtherError,
        };
        entry.phase.step(event) == HandleEffect::Keep
    });
    if handles.capacity() > 16 && handles.len() <= 4 {
        handles.shrink_to(4);
    }
    drop(handles);
    drop(items);
}

/// Same as [`refresh_in`] without an active `&App` (using cached dynamic plugin `enabled` state).
pub fn refresh() {
    refresh_in(None);
}
