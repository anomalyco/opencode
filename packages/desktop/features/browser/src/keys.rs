//! App-level shortcuts that a focused web page yields to OpenCode (Rune) rather than swallowing,
//! matching official `packages/gui-plugins/src/browser/keys.ts:34-97` (`pageShortcut`), and in-page
//! zoom resolution against the active `Bind::Zoom*` bindings.

use std::sync::{LazyLock, OnceLock};

use opencode_ui::keymap::{
    BROWSER_RELOAD_PAGE, Bind, PluginBind, TERMINAL_NEW, TERMINAL_TOGGLE, overrides,
};
use rune::{Key, KeyContext, KeyEvent, KeyPlatform::Mac, Keybind, StrokeRef, Tx};

type ClaimsFn = fn(&KeyEvent, &Tx) -> bool;
type ChannelFn = fn() -> &'static str;

static HOOKS: OnceLock<(ClaimsFn, ChannelFn)> = OnceLock::new();

/// Registers the host shell's browser shortcut predicate and build-channel lookup once at startup.
pub fn configure(claims_from_browser: ClaimsFn, build_channel: ChannelFn) {
    let _ = HOOKS.set((claims_from_browser, build_channel));
}

/// Resolves in-page browser zoom direction (`1` in, `-1` out, `0` reset) from the active
/// `Bind::Zoom*` keymap entries so user overrides and `"none"` unbinds apply inside focused pages.
pub fn page_zoom_dir(ev: &KeyEvent) -> Option<i32> {
    if PAGE_KEYS.matches(ev) {
        return None;
    }
    if Bind::ZoomIn.matches(ev) || (!overrides::is_overridden(Bind::ZoomIn) && EXTRA_ZOOM_IN.matches(ev)) {
        Some(1)
    } else if Bind::ZoomOut.matches(ev) || (!overrides::is_overridden(Bind::ZoomOut) && EXTRA_ZOOM_OUT.matches(ev)) {
        Some(-1)
    } else if Bind::ZoomReset.matches(ev) {
        Some(0)
    } else {
        None
    }
}

/// Resolves in-page browser reload requests from live keymap bindings so unbinding or rebinding
/// `browser.reloadPage`, `browser.reload`, or `browser.hardReload` releases the default chord to
/// the web page.
pub fn page_reload_kind(ev: &KeyEvent, tx: &Tx) -> Option<browser_pane::PageReload> {
    if PAGE_KEYS.matches_tx(ev, tx) {
        return None;
    }
    if matches_override_or_default("browser.hardReload", &DEFAULT_BROWSER_HARD_RELOAD, ev, tx) {
        Some(browser_pane::PageReload::IgnoreCache)
    } else if BROWSER_RELOAD_PAGE.matches_tx(ev, tx)
        || matches_override_or_default("browser.reload", &DEFAULT_BROWSER_RELOAD, ev, tx)
    {
        Some(browser_pane::PageReload::Normal)
    } else {
        None
    }
}

fn matches_override_or_default(id: &str, default: &Keybind, ev: &KeyEvent, tx: &Tx) -> bool {
    match overrides::command(id) {
        Some(kb) => kb.matches_tx(ev, tx),
        None => overrides::bindings(id).is_none() && default.matches_tx(ev, tx),
    }
}

pub fn claims_app_shortcut(ev: &KeyEvent, tx: &Tx) -> bool {
    if matches!(ev.key, Key::Modifier { .. }) {
        return false;
    }
    // Windows AltGr typing arrives as Ctrl+Alt `Key::Text` (real chords that type nothing arrive
    // as `Key::Command`); never claim it from the page before checking `claims_from_browser`
    // (for example `mod+alt+w` matching `key_base() == Some('w')`).
    if cfg!(target_os = "windows") && ev.mods.ctrl && ev.mods.alt && matches!(ev.key, Key::Text(_)) {
        return false;
    }
    if PAGE_KEYS.matches_tx(ev, tx) {
        return false;
    }
    if ev.key == Key::Function(6) && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt && !ev.mods.logo {
        return true;
    }
    if HOOKS.get().is_some_and(|(claims, _)| claims(ev, tx)) {
        return true;
    }
    let m = ev.mods;
    let modified_or_fn = m.cmd
        || m.ctrl
        || m.alt
        || m.logo
        || tx.key_modifier_state().hyper()
        || matches!(ev.key, Key::Function(_));
    if !modified_or_fn {
        return false;
    }
    // Off macOS `Bind::Rename` defaults to `ctrl+r` (`mod+r`); only claim it when overridden or
    // when it does not collide with `mod+r` so unbinding `browser.reloadPage` releases `Ctrl+R`.
    let rename_matches = Bind::Rename.matches_tx(ev, tx)
        && (overrides::is_overridden(Bind::Rename) || !DEFAULT_MOD_R.matches_tx(ev, tx));
    if rename_matches
        || CLAIMED_BINDS.iter().any(|b| b.matches_tx(ev, tx))
        || OVERRIDE_ONLY_BINDS.iter().any(|&b| overrides::is_overridden(b) && b.matches_tx(ev, tx))
        || PLUGIN_BINDS.iter().any(|b| b.matches_tx(ev, tx))
    {
        return true;
    }
    if overrides::commands().iter().any(|(_, kb)| kb.matches_tx(ev, tx)) {
        return true;
    }
    matches_chord_override(ev, tx) || matches_default_command(ev, tx)
}

fn matches_chord_override(ev: &KeyEvent, tx: &Tx) -> bool {
    let Some(chords) = overrides::chords_keymap() else {
        return false;
    };
    let ctx = KeyContext::new();
    let stroke = [StrokeRef::from_tx(ev, tx)];
    let matched = chords.match_strokes_filtered(&stroke, &ctx, &[&ctx], |_| false);
    matched.has_longer_prefix || matched.exact.iter().any(Option::is_some)
}

fn matches_default_command(ev: &KeyEvent, tx: &Tx) -> bool {
    let channel = HOOKS.get().map_or("stable", |(_, ch)| ch());
    let is_dev = !matches!(channel, "stable" | "prod" | "latest" | "beta");
    DEFAULT_COMMANDS.iter().any(|cmd| {
        (!cmd.dev_only || is_dev)
            && overrides::bindings(cmd.id).is_none()
            && cmd.keybind.matches_tx(ev, tx)
    })
}

/// Standard web-page editing chords that stay with the focused page.
static PAGE_KEYS: LazyLock<Keybind> = LazyLock::new(|| {
    #[cfg(target_os = "macos")]
    {
        Keybind::new("mod+a, mod+c, mod+v, mod+x, mod+z, mod+shift+z")
    }
    #[cfg(not(target_os = "macos"))]
    {
        Keybind::new("mod+a, mod+c, mod+v, mod+x, mod+z, mod+shift+z, ctrl+y")
    }
});

static EXTRA_ZOOM_IN: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("mod+shift+plus"));
static EXTRA_ZOOM_OUT: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("mod+_"));
static DEFAULT_MOD_R: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("mod+r"));
static DEFAULT_BROWSER_RELOAD: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("f5"));
static DEFAULT_BROWSER_HARD_RELOAD: LazyLock<Keybind> =
    LazyLock::new(|| Keybind::new("ctrl+f5").on(Mac, "mod+alt+r"));

/// Active static bindings outside `shortcuts::claims_from_browser` that a focused page yields.
/// Excludes `Bind::Zoom*` so zoom stays in-page via [`page_zoom_dir`].
const CLAIMED_BINDS: &[Bind] = &[
    Bind::Palette,
    Bind::CommandSearch,
    Bind::SideToggle,
    Bind::PanelChatOnly,
    Bind::PanelSplit,
    Bind::PanelFull,
    Bind::AddSelection,
    Bind::Find,
    Bind::Background,
    Bind::PaneTabPrev,
    Bind::PaneTabNext,
    Bind::TreeToggle,
];

/// Session find-step bindings: their defaults are owned by `browser.find.next` /
/// `browser.find.previous` in [`DEFAULT_COMMANDS`] so unbinding those releases `mod+g` / `F3`,
/// while explicit overrides on the session bindings are still claimed.
const OVERRIDE_ONLY_BINDS: &[Bind] = &[Bind::FindNext, Bind::FindPrev];

const PLUGIN_BINDS: &[PluginBind] = &[TERMINAL_TOGGLE, TERMINAL_NEW, BROWSER_RELOAD_PAGE];

struct DefaultCommand {
    id: &'static str,
    keybind: Keybind,
    dev_only: bool,
}

fn default_cmd(id: &'static str, keybind: Keybind, dev_only: bool) -> DefaultCommand {
    DefaultCommand { id, keybind, dev_only }
}

/// Default chords for non-table kernel and plugin commands whose keybind is claimed from a focused
/// browser page only while no Settings › Shortcuts override is installed for that command id.
/// `browser.close` follows `tab.close` (already covered by `claims_from_browser`).
static DEFAULT_COMMANDS: LazyLock<Vec<DefaultCommand>> = LazyLock::new(|| {
    vec![
        #[cfg(feature = "perf-monitor")]
        default_cmd("perf.toggle", Keybind::new("mod+shift+f3"), false),
        default_cmd("browser.open", Keybind::new("ctrl+alt+b").on(Mac, "ctrl+mod+b"), false),
        default_cmd("browser.reload", DEFAULT_BROWSER_RELOAD.clone(), false),
        default_cmd("browser.hardReload", DEFAULT_BROWSER_HARD_RELOAD.clone(), false),
        default_cmd("browser.find", Keybind::new("mod+f"), false),
        default_cmd("browser.find.next", Keybind::new("mod+g, f3").on(Mac, "mod+g"), false),
        default_cmd(
            "browser.find.previous",
            Keybind::new("mod+shift+g, shift+f3").on(Mac, "mod+shift+g"),
            false,
        ),
        default_cmd("browser.toggleToolbar", Keybind::new("mod+shift+m"), true),
        default_cmd("browser.address", Keybind::new("mod+l"), false),
        default_cmd("browser.newTab", Keybind::new("mod+t"), false),
        default_cmd("browser.inspect", Keybind::new("mod+shift+c"), false),
        default_cmd("review.open", Keybind::new("ctrl+alt+r").on(Mac, "ctrl+mod+r"), false),
        default_cmd("file.browse", Keybind::new("ctrl+alt+p").on(Mac, "ctrl+mod+p"), false),
        default_cmd("details.toggle", Keybind::new("mod+shift+y"), false),
    ]
});
