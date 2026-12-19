//! Which keys stay with the app, and the engine's names for the rest.

use std::sync::{LazyLock, RwLock};

use rune::{Key, KeyEvent, Keybind, Modifier, Tx};

/// The app's tab keys: Alt+↑/↓ (with Shift, unread ones) and Ctrl+Tab.
static TAB_KEYS: LazyLock<Keybind> =
    LazyLock::new(|| Keybind::new("alt+up, alt+down, shift+alt+up, shift+alt+down, ctrl+tab, ctrl+shift+tab"));

static ZOOM_IN_KEYS: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("mod+=, mod+plus, mod+shift+=, mod+shift+plus"));
static ZOOM_OUT_KEYS: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("mod+-, mod+shift+-, mod+_"));
static ZOOM_RESET_KEYS: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("mod+0"));

static PAGE_ZOOM_RESOLVER: RwLock<Option<fn(&KeyEvent) -> Option<i32>>> = RwLock::new(None);

/// Registers the host hook resolving page zoom direction (`1` in, `-1` out, `0` reset) from live
/// keymap bindings instead of the default `ZOOM_*_KEYS` tables.
pub fn set_page_zoom_resolver(resolver: fn(&KeyEvent) -> Option<i32>) {
    *PAGE_ZOOM_RESOLVER.write().unwrap_or_else(|e| e.into_inner()) = Some(resolver);
}

/// Page zoom direction requested by `ev` (`packages/gui-plugins/src/browser/chromium.ts:124-130`).
pub(crate) fn page_zoom_dir(ev: &KeyEvent) -> Option<i32> {
    let resolver = *PAGE_ZOOM_RESOLVER.read().unwrap_or_else(|e| e.into_inner());
    if let Some(resolve) = resolver {
        return resolve(ev);
    }
    if ZOOM_IN_KEYS.matches(ev) {
        Some(1)
    } else if ZOOM_OUT_KEYS.matches(ev) {
        Some(-1)
    } else if ZOOM_RESET_KEYS.matches(ev) {
        Some(0)
    } else {
        None
    }
}

/// Kind of in-page reload requested by a browser key event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageReload {
    Normal,
    IgnoreCache,
}

static PAGE_RELOAD_RESOLVER: RwLock<Option<fn(&KeyEvent, &Tx) -> Option<PageReload>>> =
    RwLock::new(None);

/// Registers the host hook resolving in-page reload requests from live keymap bindings instead of
/// the default `Mod+R` / `Mod+Shift+R` / `Ctrl+F5` shortcuts.
pub fn set_page_reload_resolver(resolver: fn(&KeyEvent, &Tx) -> Option<PageReload>) {
    *PAGE_RELOAD_RESOLVER.write().unwrap_or_else(|e| e.into_inner()) = Some(resolver);
}

/// In-page reload action requested by `ev`, or `None` when the key should reach the page.
pub(crate) fn page_reload_kind(ev: &KeyEvent, tx: &Tx) -> Option<PageReload> {
    let resolver = *PAGE_RELOAD_RESOLVER.read().unwrap_or_else(|e| e.into_inner());
    if let Some(resolve) = resolver {
        return resolve(ev, tx);
    }
    let no_extra_mods =
        !ev.mods.alt && if cfg!(target_os = "macos") { !ev.mods.ctrl } else { !ev.mods.logo };
    if let Key::Command(c) = ev.key
        && no_extra_mods
        && c.eq_ignore_ascii_case(&'r')
    {
        return Some(if ev.mods.shift { PageReload::IgnoreCache } else { PageReload::Normal });
    }
    if !cfg!(target_os = "macos")
        && ev.mods.ctrl
        && !ev.mods.alt
        && !ev.mods.cmd
        && ev.key == Key::Function(5)
    {
        return Some(PageReload::IgnoreCache);
    }
    None
}

static PAGE_EDIT_KEYS: LazyLock<Keybind> = LazyLock::new(|| {
    #[cfg(target_os = "macos")]
    {
        Keybind::new("mod+a, mod+c, mod+v, mod+x, mod+z, mod+shift+z")
    }
    #[cfg(not(target_os = "macos"))]
    {
        Keybind::new("mod+a, mod+c, mod+v, mod+x, mod+z, mod+shift+z, ctrl+y")
    }
});

/// Standard web-page editing chords that in-page zoom and reload resolvers must never hijack.
pub(crate) fn is_page_edit_shortcut(ev: &KeyEvent) -> bool {
    PAGE_EDIT_KEYS.matches(ev)
}

/// Layout-aware variant of [`is_page_edit_shortcut`].
pub(crate) fn is_page_edit_shortcut_tx(ev: &KeyEvent, tx: &Tx) -> bool {
    PAGE_EDIT_KEYS.matches_tx(ev, tx)
}

pub(crate) fn is_shell_shortcut(ev: &KeyEvent, tx: &Tx) -> bool {
    if TAB_KEYS.matches_tx(ev, tx) {
        return true;
    }
    match ev.key {
        Key::Command(c) => matches!(
            c.to_ascii_lowercase(),
            'k' | 'l' | 't' | 'n' | 'w' | 'b' | ',' | '[' | ']' | '1'..='9'
        ),
        _ => false,
    }
}

pub(crate) fn named_key_str(key: &Key) -> Option<&'static str> {
    match key {
        Key::Enter => Some("Enter"),
        Key::Backspace => Some("Backspace"),
        Key::Delete => Some("Delete"),
        Key::Tab => Some("Tab"),
        Key::Escape => Some("Escape"),
        Key::Left => Some("ArrowLeft"),
        Key::Right => Some("ArrowRight"),
        Key::Up => Some("ArrowUp"),
        Key::Down => Some("ArrowDown"),
        Key::Home => Some("Home"),
        Key::End => Some("End"),
        Key::PageUp => Some("PageUp"),
        Key::PageDown => Some("PageDown"),
        _ => None,
    }
}

/// The engine's name (the DOM `code`) for a modifier pressed or released on its own
/// (`Key::Modifier`), so a page sees Shift, Control, Alt and Meta `keydown` / `keyup` the way a
/// browser delivers them. Modifiers the page has no key for (Fn, Hyper, AltGraph) stay with the app.
pub(crate) fn modifier_key_str(key: &Key) -> Option<&'static str> {
    let Key::Modifier { modifier, .. } = key else { return None };
    Some(match modifier {
        Modifier::ShiftLeft => "ShiftLeft",
        Modifier::ShiftRight => "ShiftRight",
        Modifier::ControlLeft => "ControlLeft",
        Modifier::ControlRight => "ControlRight",
        Modifier::AltLeft => "AltLeft",
        Modifier::AltRight => "AltRight",
        Modifier::SuperLeft => "MetaLeft",
        Modifier::SuperRight => "MetaRight",
        _ => return None,
    })
}
