//! Desktop's app menu off macOS (`windows-menu.tsx`): ≡ at the titlebar row's start opens
//! "OpenCode" and its File, Edit, View, Go, Window and Help submenus (`desktop-menu.ts`, the
//! entries Windows shows), drawn in the window in menu-v2's standard look. An item shows its
//! command's keys or the menu's own accelerator, and runs what Desktop's does.

use crate::popup::MenuButton as _;
use opencode_ui::focus::FocusExt;
#[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
use rune::Modifier;
use rune::{El, Key, KeyEvent, Mods, Tx, icon};

use rune_theme_opencode::icons as ic;

use crate::App;
use crate::keymap::Bind;
use crate::palette::Pal;
use crate::popup::{self, Item, Menu};

/// The button's key, which the menu opens under.
const KEY: &str = "app-menu";
/// The menu's width (`.desktop-app-menu`).
const W: f32 = 160.0;

/// Help › Share feedback and Report a bug (`packages/app/src/shell/commands/desktop-menu.ts`,
/// pointing at `anomalyco/opencode`'s `feature-request.yml` and `bug-report.yml` templates).
pub(crate) const FEEDBACK_URL: &str =
    "https://github.com/anomalyco/opencode/issues/new?template=feature-request.yml";
pub(crate) const BUG_URL: &str =
    "https://github.com/anomalyco/opencode/issues/new?template=bug-report.yml";

/// What an item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    NewSession,
    Settings,
    NewWindow,
    CloseTab,
    CloseWindow,
    /// macOS's File › Close All, Close Window's Option alternate.
    CloseAll,
    /// Quits the app across all windows (non-macOS File › Quit).
    Quit,
    /// An Edit item: the key it sends to the focused field.
    Edit(EditKey),
    ToggleSidebar,
    ToggleTerminal,
    Reload,
    DevTools,
    ActualSize,
    ZoomIn,
    ZoomOut,
    FullScreen,
    Back,
    Forward,
    PreviousSession,
    NextSession,
    Minimize,
    Maximize,
    ExportLogs,
    /// macOS's App › Install CLI…, linking the bundled `opencode-cli` onto `PATH`.
    InstallCli,
    /// Check for Updates…, which macOS keeps in its app menu (`updater`'s menubar item).
    CheckForUpdates,
    Open(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditKey {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    Delete,
    SelectAll,
}

/// An item's keys: its command's, as the keymap binds it here, or the menu's accelerator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keys {
    None,
    Command(Bind),
    /// A built-in plugin's command.
    Plugin(crate::keymap::PluginBind),
    Fixed(&'static str),
}

/// One item, or a separator (`None`).
type Row = Option<(opencode_i18n::Key, Act, Keys)>;

const fn it(title: opencode_i18n::Key, act: Act, keys: Keys) -> Row {
    Some((title, act, keys))
}

/// `DESKTOP_MENU`, as Windows shows it: the app menu is macOS's alone. A submenu's English
/// name is what plugins' menubar items name it by.
const MENUS: [(&str, opencode_i18n::Key, &[Row]); 6] = [
    ("File", opencode_i18n::key!("desktop.menu.file"), &[
        it(opencode_i18n::key!("desktop.menu.newSession"), Act::NewSession, Keys::Command(Bind::TabNew)),
        it(opencode_i18n::key!("desktop.menu.settings"), Act::Settings, Keys::Command(Bind::Settings)),
        it(opencode_i18n::key!("desktop.menu.newWindow"), Act::NewWindow, Keys::Command(Bind::WindowNew)),
        None,
        it(opencode_i18n::key!("desktop.menu.closeWindow"), Act::CloseWindow, Keys::Command(Bind::WindowClose)),
        None,
        it(opencode_i18n::key!("desktop.backgroundNotice.quit"), Act::Quit, Keys::Command(Bind::AppQuit)),
    ]),
    ("Edit", opencode_i18n::key!("desktop.menu.edit"), &[
        it(opencode_i18n::key!("desktop.menu.undo"), Act::Edit(EditKey::Undo), Keys::Fixed("Ctrl+Z")),
        it(opencode_i18n::key!("desktop.menu.redo"), Act::Edit(EditKey::Redo), Keys::Fixed("Ctrl+Y")),
        None,
        it(opencode_i18n::key!("desktop.menu.cut"), Act::Edit(EditKey::Cut), Keys::Fixed("Ctrl+X")),
        it(opencode_i18n::key!("desktop.menu.copy"), Act::Edit(EditKey::Copy), Keys::Fixed("Ctrl+C")),
        it(opencode_i18n::key!("desktop.menu.paste"), Act::Edit(EditKey::Paste), Keys::Fixed("Ctrl+V")),
        it(opencode_i18n::key!("desktop.menu.delete"), Act::Edit(EditKey::Delete), Keys::None),
        it(opencode_i18n::key!("desktop.menu.selectAll"), Act::Edit(EditKey::SelectAll), Keys::Fixed("Ctrl+A")),
    ]),
    ("View", opencode_i18n::key!("desktop.menu.view"), &[
        it(opencode_i18n::key!("desktop.menu.toggleSidebar"), Act::ToggleSidebar, Keys::Command(Bind::Sidebar)),
        it(opencode_i18n::key!("desktop.menu.toggleTerminal"), Act::ToggleTerminal, Keys::Plugin(crate::keymap::TERMINAL_TOGGLE)),
        None,
        it(opencode_i18n::key!("desktop.menu.reload"), Act::Reload, Keys::None),
        it(opencode_i18n::key!("desktop.menu.toggleDeveloperTools"), Act::DevTools, Keys::Command(Bind::Knobs)),
        None,
        it(opencode_i18n::key!("desktop.menu.actualSize"), Act::ActualSize, Keys::Command(Bind::ZoomReset)),
        it(opencode_i18n::key!("desktop.menu.zoomIn"), Act::ZoomIn, Keys::Command(Bind::ZoomIn)),
        it(opencode_i18n::key!("desktop.menu.zoomOut"), Act::ZoomOut, Keys::Command(Bind::ZoomOut)),
        None,
        it(opencode_i18n::key!("desktop.menu.toggleFullScreen"), Act::FullScreen, Keys::None),
    ]),
    ("Go", opencode_i18n::key!("desktop.menu.go"), &[
        it(opencode_i18n::key!("desktop.menu.back"), Act::Back, Keys::Command(Bind::GoBack)),
        it(opencode_i18n::key!("desktop.menu.forward"), Act::Forward, Keys::Command(Bind::GoForward)),
        None,
        it(opencode_i18n::key!("desktop.menu.previousSession"), Act::PreviousSession, Keys::Command(Bind::SessionPrev)),
        it(opencode_i18n::key!("desktop.menu.nextSession"), Act::NextSession, Keys::Command(Bind::SessionNext)),
    ]),
    ("Window", opencode_i18n::key!("desktop.menu.window"), &[
        it(opencode_i18n::key!("desktop.menu.minimize"), Act::Minimize, Keys::None),
        it(opencode_i18n::key!("desktop.menu.maximize"), Act::Maximize, Keys::None),
        None,
        it(opencode_i18n::key!("desktop.menu.closeWindow"), Act::CloseWindow, Keys::None),
    ]),
    ("Help", opencode_i18n::key!("desktop.menu.help"), &[
        it(opencode_i18n::key!("desktop.menu.documentation"), Act::Open("https://opencode.ai/docs"), Keys::None),
        it(opencode_i18n::key!("desktop.menu.supportForum"), Act::Open("https://discord.com/invite/opencode"), Keys::None),
        it(opencode_i18n::key!("desktop.menu.exportLogs"), Act::ExportLogs, Keys::None),
        it(opencode_i18n::key!("plugin.updater.menu.check"), Act::CheckForUpdates, Keys::None),
        None,
        it(opencode_i18n::key!("desktop.menu.shareFeedback"), Act::Open(FEEDBACK_URL), Keys::None),
        it(opencode_i18n::key!("desktop.menu.reportBug"), Act::Open(BUG_URL), Keys::None),
    ]),
];

/// The button at the titlebar row's start (`IconButton` ghost-muted, large) in its 36pt slot
/// (`h-7 w-9 px-1`): lit as pressed while its menu is open.
pub fn button(s: &App, p: &Pal) -> El {
    rune::row().key("app-menu-slot").size(36.0, 28.0).center().child(glyph_button(s, p))
}

fn glyph_button(s: &App, p: &Pal) -> El {
    let open = s.popup.open_at(KEY);
    let el = rune::el()
        .key(KEY)
        .role("button")
        .label_static(opencode_i18n::t!("desktop.menu.ariaLabel"))
        .expanded(open)
        .size(28.0, 28.0)
        .radius(6.0)
        .focus_inset(p)
        .center()
        .fill(if open { p.pressed } else { rune::Color::TRANSPARENT })
        .hover(if open { rune::Color::TRANSPARENT } else { p.hover })
        .press(p.pressed)
        // Desktop remembers the focused field and puts it back for the Edit items.
        .keeps_text_selection()
        .menu_button(KEY, open_menu)
        .child(icon(&ic::MENU, 16.0).color(if open { p.icon } else { p.icon_muted }));
    #[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
    let el = if rune::runtime::has_native_menubar() {
        el
    } else {
        el.on_menu_bar_key(on_menu_bar_key)
    };
    el
}

/// Korean layouts can report the Hangul/English toggle as Right Alt without AltGr.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn korean_keyboard_layout() -> bool {
    use windows_sys::Win32::System::SystemServices::LANG_KOREAN;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;

    // SAFETY: zero selects the calling thread. The low ten bits of the HKL are the primary language ID.
    let layout = unsafe { GetKeyboardLayout(0) };
    layout.addr() & 0x03ff == LANG_KOREAN as usize
}

/// Toggles the app menu on plain `F10` or a lone `Alt` release (rejecting `Alt+<char>` chords so
/// shortcuts such as `Alt+1..6` still reach `App::on_key`).
#[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
fn on_menu_bar_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let ext = tx.key_modifier_state();
    if ext.alt_graph() || ext.hyper() || ext.xkb_meta() {
        return false;
    }
    #[cfg(target_os = "windows")]
    if matches!(ev.key, Key::Modifier { modifier: Modifier::AltRight, pressed: false }) && korean_keyboard_layout() {
        return false;
    }
    let is_f10 = ev.key == Key::Function(10) && ev.mods == Mods::default();
    let is_lone_alt = matches!(
        ev.key,
        Key::Modifier { modifier: Modifier::AltLeft | Modifier::AltRight, pressed: false }
    ) && !(ev.mods.ctrl || ev.mods.shift || ev.mods.cmd || ev.mods.logo);
    if !is_f10 && !is_lone_alt {
        return false;
    }
    let open = s.popup.open_at(KEY);
    if s.settings_is_capturing()
        || crate::key_sequence::is_pending(s)
        || crate::dictation::is_active(s)
        || (crate::keys::covers_input(s) && !open)
    {
        return false;
    }
    if tx.key_repeat() {
        return true;
    }
    if open {
        popup::dismiss_by_keys(s, tx);
        return true;
    }
    let remote = tx.focused() != Some(KEY);
    // Lone Alt tap bypasses `element_key`, so leave focused browser panes/popups and the
    // integrated terminal undisturbed.
    if is_lone_alt
        && remote
        && (s.focused_browser_pane(false).is_some()
            || s.workspace_panes.browser.host.popup_focused()
            || tx.focused() == Some(crate::terminal::grid::SCREEN_KEY))
    {
        return false;
    }
    open_menu(s, tx);
    if remote {
        s.popup.restore_remembered_on_key_close();
    }
    true
}

/// Opens the menu under its button.
fn open_menu(s: &mut App, tx: &mut Tx) {
    popup::open_drawn(s, menu(s), KEY, tx, |s: &mut App, picked, tx| {
        if let Some(key) = picked.and_then(|p| p.strip_prefix(PLUGIN)) {
            crate::plugin_host::run_menubar(s, key, tx);
            return;
        }
        if let Some(act) = picked.and_then(find) {
            run(s, act, tx);
        }
    });
}

/// The prefix of a plugin's item id (`MenubarItem`): `app-menu-plugin-<plugin>.<id>`.
const PLUGIN: &str = "app-menu-plugin-";

/// The menu as it stands: a command's item is disabled while the command can't run. Plugins'
/// items honor optional `after` placement hints or follow each submenu's own after a separator.
fn menu(s: &App) -> Menu {
    let plugin_items = crate::plugin_host::menubar_items_in(Some(s));
    let menus = MENUS.iter().enumerate().map(|(m, (name, title, rows))| {
        let title = opencode_i18n::I18N.text(*title);
        let theirs: Vec<_> = plugin_items.iter().filter(|e| e.menu.eq_ignore_ascii_case(name)).collect();
        let mut placed = vec![false; theirs.len()];
        let make_plugin_item = |e: &crate::plugin_host::contrib::MenubarEntry| {
            let mut item = Item::new([PLUGIN, e.key].concat(), e.title.clone()).enabled(e.enabled);
            let strokes = match crate::keymap::overrides::bindings(e.key) {
                Some(kb) => kb.first().map_or_else(Vec::new, |seq| seq.chords().to_vec()),
                None => e
                    .bind
                    .as_deref()
                    .and_then(|bind| bind.parse::<rune::Keybind>().ok())
                    .and_then(|kb| kb.chords().first().copied())
                    .into_iter()
                    .collect(),
            };
            if !strokes.is_empty() {
                item = item
                    .keycaps(crate::keymap::sequence::caps(&strokes))
                    .shortcut(crate::keymap::sequence::label(&strokes));
            }
            item
        };
        let place_after_plugin = |sub: &mut Menu, target_key: &str, placed: &mut [bool]| {
            let mut queue = vec![target_key.to_owned()];
            while let Some(cur) = queue.pop() {
                for (idx, entry) in theirs.iter().enumerate() {
                    if !placed[idx]
                        && let Some(after) = entry.after.as_deref()
                        && (after.eq_ignore_ascii_case(&cur)
                            || cur.rsplit_once('.').is_some_and(|(_, short)| after.eq_ignore_ascii_case(short)))
                    {
                        placed[idx] = true;
                        *sub = std::mem::replace(sub, Menu::new("")).item(make_plugin_item(entry));
                        queue.push(entry.key.to_owned());
                    }
                }
            }
        };
        let mut sub = Menu::new(title);
        for (r, row) in rows.iter().enumerate() {
            match row {
                None => sub = sub.separator(),
                Some((row_title, act, keys)) => {
                    sub = sub.item(Item::new(id(m, r), opencode_i18n::I18N.text(*row_title)).keycaps(caps(*keys)).shortcut(label(*keys)).enabled(enabled(s, *act)));
                    let slug = act_slug(*act);
                    for (idx, entry) in theirs.iter().enumerate() {
                        if !placed[idx]
                            && let Some(after) = entry.after.as_deref()
                            && after.eq_ignore_ascii_case(slug)
                        {
                            placed[idx] = true;
                            sub = sub.item(make_plugin_item(entry));
                            place_after_plugin(&mut sub, entry.key, &mut placed);
                        }
                    }
                }
            }
        }
        let mut trailing_started = false;
        for (idx, entry) in theirs.iter().enumerate() {
            if !placed[idx] {
                if !trailing_started {
                    sub = sub.separator();
                    trailing_started = true;
                }
                placed[idx] = true;
                sub = sub.item(make_plugin_item(entry));
                place_after_plugin(&mut sub, entry.key, &mut placed);
            }
        }
        (m, title, sub)
    });
    menus.fold(Menu::new(opencode_i18n::t!("desktop.menu.app")).standard(W).remembers_focus().group(opencode_i18n::t!("desktop.menu.app")), |menu, (m, title, sub)| {
        menu.submenu(format!("app-menu-{m}"), title, sub)
    })
}

fn act_slug(act: Act) -> &'static str {
    match act {
        Act::NewSession => "new-session",
        Act::Settings => "settings",
        Act::NewWindow => "new-window",
        Act::CloseTab => "close-tab",
        Act::CloseWindow => "close-window",
        Act::CloseAll => "close-all",
        Act::Quit => "quit",
        Act::Edit(EditKey::Undo) => "undo",
        Act::Edit(EditKey::Redo) => "redo",
        Act::Edit(EditKey::Cut) => "cut",
        Act::Edit(EditKey::Copy) => "copy",
        Act::Edit(EditKey::Paste) => "paste",
        Act::Edit(EditKey::Delete) => "delete",
        Act::Edit(EditKey::SelectAll) => "select-all",
        Act::ToggleSidebar => "toggle-sidebar",
        Act::ToggleTerminal => "toggle-terminal",
        Act::Reload => "reload",
        Act::DevTools => "toggle-developer-tools",
        Act::ActualSize => "actual-size",
        Act::ZoomIn => "zoom-in",
        Act::ZoomOut => "zoom-out",
        Act::FullScreen => "toggle-full-screen",
        Act::Back => "back",
        Act::Forward => "forward",
        Act::PreviousSession => "previous-session",
        Act::NextSession => "next-session",
        Act::Minimize => "minimize",
        Act::Maximize => "maximize",
        Act::ExportLogs => "export-logs",
        Act::InstallCli => "install-cli",
        Act::CheckForUpdates => "check-for-updates",
        Act::Open(_) => "open",
    }
}

fn id(m: usize, r: usize) -> String {
    format!("app-menu-{m}-{r}")
}

/// The item an id names.
fn find(id: &str) -> Option<Act> {
    let mut parts = id.strip_prefix("app-menu-")?.split('-').map(str::parse::<usize>);
    let (m, r) = (parts.next()?.ok()?, parts.next()?.ok()?);
    MENUS.get(m)?.2.get(r)?.map(|(_, act, _)| act)
}

fn label(keys: Keys) -> String {
    match keys {
        Keys::None => String::new(),
        Keys::Command(bind) => bind.label(),
        Keys::Plugin(bind) => bind.label(),
        Keys::Fixed(keys) => keys.to_owned(),
    }
}

fn caps(keys: Keys) -> Vec<String> {
    match keys {
        Keys::None => Vec::new(),
        Keys::Command(bind) => bind.keycaps(),
        Keys::Plugin(bind) => bind.keycaps(),
        Keys::Fixed(keys) => opencode_ui::keycap::split_label(keys),
    }
}

/// Whether a modal dialog currently owns keyboard shortcuts (including `⌘W` / `Ctrl+W`),
/// so File › Close Tab must not close an underlying side or session tab behind it.
fn close_tab_blocked_by_modal(s: &App) -> bool {
    if s.kernel.overlays.has_kind(opencode_kernel::OverlayKind::Dialog)
        || crate::background_notice::is_open(s)
    {
        return true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if s.kernel
        .slots
        .try_untracked(&crate::surfaces::browser::prompts::BROWSER_PROMPTS)
        .is_some_and(|p| p.dialog_target.is_some() || p.auth_target.is_some())
    {
        return true;
    }
    false
}

/// Toggle Terminal needs a session, as Desktop's `terminal.toggle` command does, and Toggle
/// Sidebar a sidebar, which top tabs don't have.
fn enabled(s: &App, act: Act) -> bool {
    match act {
        Act::ToggleTerminal => s.active_session_id().is_some(),
        Act::ToggleSidebar => s.shows_sidebar(),
        Act::CloseTab => !close_tab_blocked_by_modal(s),
        // Off where no updater runs, as the app menu's item is (`main.ts:123`).
        Act::CheckForUpdates => crate::updater::shared_enabled(),
        _ => true,
    }
}

pub(crate) fn run(s: &mut App, act: Act, tx: &mut Tx) {
    // An item that acts in the window brings back the last window Close Window hid.
    let revealed = !matches!(act, Act::CloseWindow | Act::CloseAll | Act::Quit | Act::Open(_) | Act::ExportLogs) && s.reveal();
    match act {
        Act::NewSession => s.new_session(tx),
        Act::Settings => {
            tx.instant();
            s.open_settings();
        }
        Act::NewWindow => {
            // A hidden last window came back instead.
            if !revealed {
                crate::windows::new_window(s);
            }
        }
        Act::CloseTab => {
            if !close_tab_blocked_by_modal(s) {
                s.close_tab_key(tx);
            }
        }
        Act::CloseWindow => s.close_window(tx),
        Act::CloseAll => s.close_all_windows(tx),
        Act::Quit => s.quit(tx),
        Act::Edit(key) => {
            // Back to the field focused as the menu opened, then the key (`windows-menu.tsx:69`).
            if let Some(field) = s.popup.remembered().map(str::to_owned) {
                tx.focus(field, false);
            }
            tx.send_key(edit_key(key));
        }
        Act::ToggleSidebar => {
            s.toggle_sidebar(tx);
        }
        Act::ToggleTerminal => s.toggle_terminal(tx),
        Act::Reload => {
            s.resync_shared();
            s.resync_view();
            #[cfg(not(target_arch = "wasm32"))]
            if s.reload_visible_browser_tab() {
                tx.instant();
            }
        }
        Act::DevTools => {
            crate::knobs::toggle(s, tx);
        }
        Act::ActualSize => s.zoom_by(0, tx),
        Act::ZoomIn => s.zoom_by(1, tx),
        Act::ZoomOut => s.zoom_by(-1, tx),
        Act::FullScreen => tx.toggle_full_screen(),
        Act::Back => {
            s.navigate(false, tx);
        }
        Act::Forward => {
            s.navigate(true, tx);
        }
        Act::PreviousSession => s.select_adjacent(-1, tx),
        Act::NextSession => s.select_adjacent(1, tx),
        Act::Minimize => tx.minimize(),
        Act::Maximize => tx.toggle_maximized(),
        Act::ExportLogs => s.export_logs(),
        Act::InstallCli => s.install_cli(),
        // Its words never change, so it only ever checks: a ready update answers with Update
        // Ready (Restart Now / Later), never a restart the label didn't promise.
        Act::CheckForUpdates => {
            crate::updater::check_with_dialog(s);
            tx.animated();
        }
        Act::Open(url) => {
            crate::open_in::open_external(tx, url);
        }
    }
}

/// The key an Edit item sends, as Electron's `webContents` edit commands act on the focused
/// field: Rune's text fields take the primary modifier's letters, and Delete.
fn edit_key(key: EditKey) -> KeyEvent {
    let primary = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    let (key, mods) = match key {
        EditKey::Undo => (Key::Command('z'), primary),
        EditKey::Redo => (Key::Command('z'), Mods { shift: true, ..primary }),
        EditKey::Cut => (Key::Command('x'), primary),
        EditKey::Copy => (Key::Command('c'), primary),
        EditKey::Paste => (Key::Command('v'), primary),
        EditKey::Delete => (Key::Delete, Mods::default()),
        EditKey::SelectAll => (Key::Command('a'), primary),
    };
    KeyEvent { key, mods }
}
