//! OpenCode Desktop's window-wide shortcuts: one declarative dispatch table (`packages/app`
//! `tab-strip.tsx`, `use-session-commands.tsx`, `titlebar.tsx`, the View menu), tab stepping, and
//! canonical zoom helpers re-exported from `opencode-runtime`.
//!
//! Every static built-in shortcut lives once in [`TABLE`] tagged with its [`Phase`], browser-claim
//! policy, and dispatch [`Target`]. Duplicate `Bind` entries fail to compile; `Target::Command`
//! entries whose `Bind::id()` has no registered kernel command fail loudly at start-up in
//! [`validate`].

#[allow(unused_imports)]
pub use opencode_runtime::ZOOM_LEVELS;
pub use opencode_runtime::{ZOOM_MAX, ZOOM_MIN, step_zoom};

use rune::{KeyEvent, Tx};

use crate::App;
use crate::keymap::Bind;

/// Dispatch phase determining where in the key chain a shortcut entry is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Native menu accelerators (`Ctrl+Shift+N` / `Ctrl+Shift+W` / `F11` off macOS, `Ctrl+Q` on
    /// Linux): dispatched in `keys::on_key` right before `App::shortcut`.
    WindowAccelerator,
    /// Built-in commands dispatched inside `App::shortcut` ahead of plugin shortcuts and default
    /// `.keybind(...)` commands (formerly `commands::KEY_BINDS`). First matching bind decides
    /// whether this phase consumes the key.
    BeforePlugins,
    /// Built-in window-wide shortcuts dispatched inside `App::shortcut` after plugin shortcuts,
    /// plain-text paste, and bracket history navigation (formerly `shortcuts::TABLE`). First
    /// matching bind decides whether this phase consumes the key.
    AfterPlugins,
    /// Window commands that focused inputs (`composer`, Home `search-input`) check ahead of field
    /// editing, and that `keys::on_key` checks after `picker_key` (formerly `keys::global`).
    Global,
}

#[derive(Clone, Copy)]
enum Target {
    /// Dispatches through the registered kernel command carrying the same `Bind`.
    Command,
    /// Direct handler returning `true` when it handled the key (used for key-only shortcuts or
    /// shortcuts whose global behaviour differs from palette command visibility/semantics).
    Direct(fn(&mut App, &mut Tx) -> bool),
}

#[derive(Clone, Copy)]
struct Entry {
    bind: Bind,
    phase: Phase,
    /// Whether a focused embedded browser page yields this shortcut to the app shell.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    claims_from_browser: bool,
    target: Target,
}

const fn cmd(bind: Bind, phase: Phase, claims_from_browser: bool) -> Entry {
    Entry { bind, phase, claims_from_browser, target: Target::Command }
}

const fn direct(
    bind: Bind,
    phase: Phase,
    claims_from_browser: bool,
    f: fn(&mut App, &mut Tx) -> bool,
) -> Entry {
    Entry { bind, phase, claims_from_browser, target: Target::Direct(f) }
}

/// Every static built-in shortcut in one table, ordered by match priority within each [`Phase`].
const TABLE_INIT: &[Entry] = &[
    // ── Window accelerators (non-macOS menu accelerators without a palette command) ──────────────
    direct(Bind::WindowNew, Phase::WindowAccelerator, false, |s, _| {
        crate::windows::new_window(s);
        true
    }),
    direct(Bind::WindowClose, Phase::WindowAccelerator, false, |s, tx| {
        s.close_window(tx);
        true
    }),
    direct(Bind::WindowFullScreen, Phase::WindowAccelerator, false, |_, tx| {
        tx.toggle_full_screen();
        true
    }),
    #[cfg(not(target_arch = "wasm32"))]
    direct(Bind::AppQuit, Phase::WindowAccelerator, true, |s, tx| {
        s.quit(tx);
        true
    }),
    // ── BeforePlugins (dispatched inside `App::shortcut` before plugin shortcuts) ────────────────
    cmd(Bind::FocusInput, Phase::BeforePlugins, false),
    cmd(Bind::AddSelection, Phase::BeforePlugins, false),
    cmd(Bind::PromptModeToggle, Phase::BeforePlugins, false),
    cmd(Bind::JumpToMessage, Phase::BeforePlugins, false),
    cmd(Bind::MessagePrev, Phase::BeforePlugins, false),
    cmd(Bind::MessageNext, Phase::BeforePlugins, false),
    // ── AfterPlugins (window-wide shortcuts at the tail of `App::shortcut`) ──────────────────────
    cmd(Bind::SessionPrev, Phase::AfterPlugins, true),
    cmd(Bind::SessionNext, Phase::AfterPlugins, true),
    cmd(Bind::UnseenPrev, Phase::AfterPlugins, true),
    cmd(Bind::UnseenNext, Phase::AfterPlugins, true),
    direct(Bind::TabPrev, Phase::AfterPlugins, true, |s, tx| {
        s.select_adjacent(-1, tx);
        true
    }),
    direct(Bind::TabNext, Phase::AfterPlugins, true, |s, tx| {
        s.select_adjacent(1, tx);
        true
    }),
    // Zoom stays in-page inside a focused browser pane (`claims_from_browser: false`) and lands at
    // once; the scale and every re-laid-out row would otherwise spring.
    cmd(Bind::ZoomIn, Phase::AfterPlugins, false),
    cmd(Bind::ZoomOut, Phase::AfterPlugins, false),
    cmd(Bind::ZoomReset, Phase::AfterPlugins, false),
    direct(Bind::AutoAccept, Phase::AfterPlugins, true, |s, tx| {
        s.toggle_auto_accept(tx);
        true
    }),
    cmd(Bind::SettingsWindow, Phase::AfterPlugins, true),
    cmd(Bind::Settings, Phase::AfterPlugins, true),
    cmd(Bind::TabReopen, Phase::AfterPlugins, true),
    cmd(Bind::SplitRight, Phase::AfterPlugins, true),
    cmd(Bind::SplitDown, Phase::AfterPlugins, true),
    cmd(Bind::TabClosedSearch, Phase::AfterPlugins, true),
    direct(Bind::TabNew, Phase::AfterPlugins, true, |s, tx| {
        s.new_session(tx);
        true
    }),
    cmd(Bind::QuickOpen, Phase::AfterPlugins, true),
    cmd(Bind::SelectProject, Phase::AfterPlugins, true),
    direct(Bind::TabClose, Phase::AfterPlugins, true, |s, tx| {
        s.close_tab_key(tx);
        true
    }),
    direct(Bind::TabCloseSession, Phase::AfterPlugins, true, |s, tx| {
        s.close_session_tab_key(tx);
        true
    }),
    // Hide until reply, where Desktop archives (`use-session-commands.tsx:609-614`, `keybind: "mod+shift+s"`).
    // A held key's repeats hide nothing: each would hide the session the last one opened.
    direct(Bind::ArchiveSession, Phase::AfterPlugins, true, |s, tx| {
        tx.key_repeat() || crate::commands::run_bind(s, Bind::ArchiveSession, tx)
    }),
    // Desktop numbers the first nine it shows (`titlebar-tab-numbers`).
    direct(Bind::Tab1, Phase::AfterPlugins, true, |s, tx| {
        s.select_nth(0, tx);
        true
    }),
    direct(Bind::Tab2, Phase::AfterPlugins, true, |s, tx| {
        s.select_nth(1, tx);
        true
    }),
    direct(Bind::Tab3, Phase::AfterPlugins, true, |s, tx| {
        s.select_nth(2, tx);
        true
    }),
    direct(Bind::Tab4, Phase::AfterPlugins, true, |s, tx| {
        s.select_nth(3, tx);
        true
    }),
    direct(Bind::Tab5, Phase::AfterPlugins, true, |s, tx| {
        s.select_nth(4, tx);
        true
    }),
    direct(Bind::Tab6, Phase::AfterPlugins, true, |s, tx| {
        s.select_nth(5, tx);
        true
    }),
    direct(Bind::Tab7, Phase::AfterPlugins, true, |s, tx| {
        s.select_nth(6, tx);
        true
    }),
    direct(Bind::Tab8, Phase::AfterPlugins, true, |s, tx| {
        s.select_nth(7, tx);
        true
    }),
    direct(Bind::Tab9, Phase::AfterPlugins, true, |s, tx| {
        s.select_nth(8, tx);
        true
    }),
    // ── Global (checked ahead of field editing in composer/Home search, and after picker_key) ───
    // Top tabs have no sidebar: the keys pass through, as Desktop registers no command there.
    direct(Bind::Sidebar, Phase::Global, false, |s, tx| s.shows_sidebar() && s.toggle_sidebar(tx)),
    direct(Bind::PanelChatOnly, Phase::Global, true, |s, tx| {
        set_panel_layout(s, crate::shell::focus_mode::PanelLayout::Closed, tx)
    }),
    direct(Bind::PanelSplit, Phase::Global, true, |s, tx| {
        set_panel_layout(s, crate::shell::focus_mode::PanelLayout::Split, tx)
    }),
    direct(Bind::PanelFull, Phase::Global, true, |s, tx| {
        set_panel_layout(s, crate::shell::focus_mode::PanelLayout::Expanded, tx)
    }),
    // Toggles Home, focusing its search on the way in.
    direct(Bind::Home, Phase::Global, false, |s, tx| {
        if s.toggle_home(tx) {
            s.focus_home_search(tx);
        }
        true
    }),
    direct(Bind::Knobs, Phase::Global, cfg!(feature = "knobs"), crate::knobs::toggle),
];
static TABLE: &[Entry] = TABLE_INIT;

// Compile-time check: a `Bind` can appear at most once in `TABLE`.
const _: () = {
    let mut i = 0;
    while i < TABLE_INIT.len() {
        let mut j = i + 1;
        while j < TABLE_INIT.len() {
            assert!(TABLE_INIT[i].bind as usize != TABLE_INIT[j].bind as usize, "shortcuts::TABLE contains a duplicate Bind");
            j += 1;
        }
        i += 1;
    }
};

fn set_panel_layout(s: &mut App, layout: crate::shell::focus_mode::PanelLayout, tx: &mut Tx) -> bool {
    if !rune::Tracked::untracked(&s.settings).full_panel() || s.narrow() || s.settings_open() || !matches!(&*s.route, crate::Route::Session { .. }) {
        return false;
    }
    crate::shell::focus_mode::set_panel_layout(s, layout, tx);
    true
}

fn dispatch(s: &mut App, entry: Entry, tx: &mut Tx) -> bool {
    match entry.target {
        Target::Command => crate::commands::run_bind(s, entry.bind, tx),
        Target::Direct(handler) => handler(s, tx),
    }
}

/// Validates at start-up that every `Target::Command` row in [`TABLE`] matches a registered kernel
/// command carrying the same `Bind::id()`.
pub(crate) fn validate(commands: &opencode_kernel::CommandRegistry<App>) {
    for &entry in TABLE {
        if matches!(entry.target, Target::Command) {
            let bind_id = entry.bind.id();
            assert!(
                commands.iter().any(|c| c.bind_id == Some(bind_id)),
                "shortcuts::TABLE: Target::Command for {:?} ('{bind_id}') has no registered command with matching bind_id",
                entry.bind
            );
        }
    }
}

/// Dispatches window, command, and plugin shortcuts from a focused input or the window fallback.
/// `with_field_sequence` feeds `key_sequence::field_key` first (callers that already ran it early
/// pass `false`); `with_dictation` checks `dictation::key` (the window fallback already ran it).
/// Yields to the focused text field when `ev` is an `Option` (macOS) or `AltGr` (non-macOS)
/// chord producing a printable ASCII layout character, after stepping any pending chord.
pub(crate) fn dispatch_shortcut(
    s: &mut App,
    ev: &KeyEvent,
    tx: &mut Tx,
    with_field_sequence: bool,
    with_dictation: bool,
) -> bool {
    if with_field_sequence && crate::key_sequence::field_key(s, ev, tx) {
        return true;
    }
    if crate::keys::yields_to_layout_text(ev, tx) {
        return false;
    }
    // Bare Escape cancels/dismisses (and cannot be recorded in Settings › Shortcuts); never let
    // a rebound command or built-in shortcut (such as `permissions.autoaccept`) trigger on it.
    if crate::keys::is_bare_escape(ev, tx) {
        return with_dictation && crate::dictation::is_active(s) && crate::dictation::key(s, ev, tx);
    }
    if crate::settings::pages::shortcuts::run_bound(s, ev, tx)
        || (with_dictation && crate::dictation::key(s, ev, tx))
        || crate::background::key(s, ev, tx)
        || crate::find::shortcut(s, ev, tx)
        || crate::commands::key(s, ev, tx)
        || crate::plugin_host::key(s, ev, tx)
    {
        return true;
    }
    if tx.focused().is_some() && Bind::PastePlain.matches_tx(ev, tx) {
        if tx.focused() == Some("prompt") {
            crate::type_to_compose::request_paste_plain_focused(s, tx);
        } else {
            tx.request_paste();
        }
        return true;
    }
    if let Some(forward) = crate::history::bracket(ev, tx) {
        s.navigate(forward, tx);
        return true;
    }
    run(s, ev, tx)
}

/// Dispatches non-macOS window menu accelerators (`Phase::WindowAccelerator`).
pub(crate) fn run_window_accelerators(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if crate::keys::is_bare_escape(ev, tx) {
        return false;
    }
    let Some(&entry) = TABLE.iter().find(|e| e.phase == Phase::WindowAccelerator && e.bind.matches_tx(ev, tx)) else {
        return false;
    };
    dispatch(s, entry, tx)
}

/// Checks `Phase::BeforePlugins` entries. Returns `Some(handled)` when a `BeforePlugins` bind
/// matched (so `commands::key` skips fallback default `.keybind(...)` commands even if the matched
/// command is disabled), or `None` when no `BeforePlugins` bind matched.
pub(crate) fn match_before_plugins(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> Option<bool> {
    if crate::keys::is_bare_escape(ev, tx) {
        return None;
    }
    let &entry = TABLE.iter().find(|e| e.phase == Phase::BeforePlugins && e.bind.matches_tx(ev, tx))?;
    Some(dispatch(s, entry, tx))
}

/// Runs the first matching window-wide shortcut in `Phase::AfterPlugins`, following the keyboard layout.
pub fn run(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if crate::keys::is_bare_escape(ev, tx) {
        return false;
    }
    let Some(&entry) = TABLE.iter().find(|e| e.phase == Phase::AfterPlugins && e.bind.matches_tx(ev, tx)) else {
        return false;
    };
    dispatch(s, entry, tx)
}

pub(crate) fn is_navigation(ev: &KeyEvent, tx: &Tx) -> bool {
    [Bind::SessionPrev, Bind::SessionNext, Bind::UnseenPrev, Bind::UnseenNext,
        Bind::TabPrev, Bind::TabNext, Bind::Tab1, Bind::Tab2, Bind::Tab3, Bind::Tab4,
        Bind::Tab5, Bind::Tab6, Bind::Tab7, Bind::Tab8, Bind::Tab9]
        .iter().any(|bind| bind.matches_tx(ev, tx))
}

/// Runs `Phase::Global` window commands (`Bind::Sidebar`, `Bind::Home`, `Bind::Knobs`), trying each matching entry
/// in order so a disabled `Bind::Sidebar` on top tabs still lets `Bind::Home` match if overridden.
pub(crate) fn run_global(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if crate::keys::is_bare_escape(ev, tx) {
        return false;
    }
    for &entry in TABLE {
        if entry.phase == Phase::Global && entry.bind.matches_tx(ev, tx) && dispatch(s, entry, tx) {
            return true;
        }
    }
    false
}

/// Whether `ev` is a window-wide shortcut that a focused browser page yields to the shell
/// (every `Phase::AfterPlugins` entry in [`TABLE`] except in-page zoom, and
/// `Phase::WindowAccelerator` / `Phase::Global` entries marked `claims_from_browser`).
#[cfg(not(target_arch = "wasm32"))]
pub fn claims_from_browser(ev: &KeyEvent, tx: &Tx) -> bool {
    if crate::keys::is_bare_escape(ev, tx) {
        return false;
    }
    TABLE
        .iter()
        .find(|e| e.phase == Phase::AfterPlugins && e.bind.matches_tx(ev, tx))
        .is_some_and(|e| e.claims_from_browser)
        || TABLE.iter().any(|e| {
            matches!(e.phase, Phase::WindowAccelerator | Phase::Global)
                && e.claims_from_browser
                && (!matches!(e.bind, Bind::PanelChatOnly | Bind::PanelSplit | Bind::PanelFull)
                    || opencode_ui::keymap::panel_layout_enabled())
                && e.bind.matches_tx(ev, tx)
        })
}

/// The nearest other tab in `offset`'s direction, wrapping, that `include` accepts
/// (`adjacentTabKey`). Without a current tab, the first (forward) or last (backward) one.
pub fn adjacent(order: &[&str], current: Option<&str>, offset: i32, include: impl Fn(&str) -> bool) -> Option<String> {
    let n = order.len() as i32;
    let Some(index) = current.and_then(|c| order.iter().position(|k| *k == c)) else {
        let mut all: Vec<&str> = order.to_vec();
        if offset < 0 {
            all.reverse();
        }
        return all.into_iter().find(|k| include(k)).map(str::to_owned);
    };
    (1..n).map(|step| order[(index as i32 + offset * step).rem_euclid(n) as usize]).find(|k| include(k)).map(str::to_owned)
}
