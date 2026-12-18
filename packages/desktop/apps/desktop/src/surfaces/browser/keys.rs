//! App-level shortcuts that a focused web page yields to OpenCode (Rune) rather than swallowing,
//! matching official `packages/gui-plugins/src/browser/keys.ts:34-97` (`pageShortcut`).

use std::sync::LazyLock;

use crate::keymap::Bind;
use rune::{Key, KeyEvent, Keybind, Tx};

pub fn claims_app_shortcut(ev: &KeyEvent, tx: &Tx) -> bool {
    // Windows AltGr typing arrives as Ctrl+Alt `Key::Text` (real chords that type nothing arrive
    // as `Key::Command`); never claim it from the page before checking `claims_from_browser`
    // (for example `mod+alt+w` matching `key_base() == Some('w')`).
    if cfg!(target_os = "windows") && ev.mods.ctrl && ev.mods.alt && matches!(ev.key, Key::Text(_)) {
        return false;
    }
    if PAGE_KEYS.matches_tx(ev, tx) {
        return false;
    }
    if crate::shortcuts::claims_from_browser(ev, tx) {
        return true;
    }
    if [Bind::Rename, Bind::Background].iter().any(|b| b.matches_tx(ev, tx))
        || crate::keymap::TERMINAL_TOGGLE.matches_tx(ev, tx)
    {
        return true;
    }
    let mod_only = if cfg!(target_os = "macos") { ev.mods.cmd && !ev.mods.ctrl } else { ev.mods.ctrl && !ev.mods.cmd };
    match ev.key {
        Key::Function(3) if mod_only && ev.mods.shift && !ev.mods.alt => true,
        Key::Function(3) if !cfg!(target_os = "macos") && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt => true,
        Key::Function(5) if !cfg!(target_os = "macos") && !ev.mods.cmd && !ev.mods.alt && !ev.mods.shift => true,
        Key::Function(6) if !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt && !ev.mods.logo => true,
        Key::Command(_) | Key::Text(_) => matches_app_key(ev, tx),
        _ => false,
    }
}

fn matches_app_key(ev: &KeyEvent, tx: &Tx) -> bool {
    APP_KEYS.matches_tx(ev, tx)
        || (!matches!(crate::updater::build_channel(), "stable" | "prod" | "latest" | "beta")
            && DEV_APP_KEYS.matches_tx(ev, tx))
}

static PAGE_KEYS: LazyLock<Keybind> =
    LazyLock::new(|| Keybind::new("mod+a, mod+c, mod+v, mod+x, mod+z, mod+r, mod+shift+z"));

static APP_KEYS: LazyLock<Keybind> = LazyLock::new(|| {
    Keybind::new(
        "mod+alt+r, mod+alt+b, mod+alt+p, \
         mod+shift+t, mod+shift+[, mod+shift+], mod+shift+r, mod+shift+g, mod+shift+p, \
         mod+shift+l, mod+shift+e, mod+shift+o, mod+shift+s, mod+shift+c, \
         mod+l, mod+t, mod+n, mod+w, mod+f, mod+g, \
         mod+1, mod+2, mod+3, mod+4, mod+5, mod+6, mod+7, mod+8, mod+9, mod+comma, mod+\\",
    )
});

static DEV_APP_KEYS: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("mod+shift+m"));
