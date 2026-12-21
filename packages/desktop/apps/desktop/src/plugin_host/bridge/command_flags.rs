//! Native Rust evaluation of `enabled` and `hidden` command predicates, launcher panel `enabled`
//! predicates, and `session.panel` menu predicates for dormant bundled plugins, avoiding wake
//! storms while keeping every third-party, dev/override, and unknown future entry on live JS.

use crate::App;
use crate::keymap::Section;

/// Maps a plugin manifest/registration command section onto the host keymap section.
pub fn section(s: opencode_plugin_spec::CommandSection) -> Section {
    use opencode_plugin_spec::CommandSection as C;
    match s {
        C::General => Section::General,
        C::Session => Section::Session,
        C::Navigation => Section::Navigation,
        C::Model => Section::Models,
        C::Terminal => Section::Terminal,
        C::Prompt => Section::Prompt,
    }
}

/// Single source of truth for dormant bundled command predicates evaluated natively in Rust so
/// `handles_flag` and `evaluate` can never drift.
#[derive(Clone, Copy)]
enum NativeFlag {
    AlwaysFalse,
    AlwaysTrue,
    CanAskSideQuestion,
    NotMemoryLogActive,
    RoutedSessionInProject,
    ComposerOrLive,
    TranscriptMediaEnabled,
}

fn lookup(plugin_id: &str, key: &str, flag: &str) -> Option<NativeFlag> {
    match (plugin_id, key, flag) {
        // `plugins/browser/init.js`: `playing`/`muteAll`/`unmuteAll` inspect `Browser.Tabs(null)`
        // and `scoped(...)` checks `Browser.Focused() != null`.
        // While `browser` is dormant, `has_native_browser_tabs` guarantees no browser tab exists.
        (
            "browser",
            "browser.playing"
                | "browser.muteAll"
                | "browser.unmuteAll"
                | "browser.reloadPage"
                | "browser.hardReload"
                | "browser.find"
                | "browser.find.next"
                | "browser.find.previous"
                | "browser.toggleToolbar"
                | "browser.address"
                | "browser.close"
                | "browser.newTab"
                | "browser.inspect",
            "enabled",
        ) => Some(NativeFlag::AlwaysFalse),
        // Keep the one-shot command available only in wide layouts.
        ("btw", "btw.ask", "enabled") => Some(NativeFlag::CanAskSideQuestion),
        // `plugins/debug/init.js`: `const [visible, closable] = barView(); return closable || !visible;`
        // simplifies to `!pinned` (`!memory_log_active()`).
        ("debug", "debug.toggle", "enabled") => Some(NativeFlag::NotMemoryLogActive),
        // `plugins/debug/init.js`: `enabled: () => heap.status === "idle"`. No capture runs while dormant.
        ("debug", "debug.heap", "enabled") => Some(NativeFlag::AlwaysTrue),
        // `plugins/details/init.js`: `enabled: () => ofProject(Sessions.Routed())`.
        ("details", "details.toggle", "enabled") => Some(NativeFlag::RoutedSessionInProject),
        // `plugins/usage/init.js`: `enabled: () => Composer.Active() || Server.IsLive()`.
        ("usage", "usage.view", "enabled") => Some(NativeFlag::ComposerOrLive),
        // `plugins/goal/init.js`: `goal` stays awake whenever the routed session has a goal;
        // while dormant, the routed session has no goal so `goal.clear` is hidden and disabled.
        ("goal", "goal.clear", "hidden") => Some(NativeFlag::AlwaysTrue),
        ("goal", "goal.clear", "enabled") => Some(NativeFlag::AlwaysFalse),
        // `plugins/media/init.js`: `enabled = () => Diagnostics.Get("media.enabled") === "on"`.
        ("media", "media.open", "enabled") => Some(NativeFlag::TranscriptMediaEnabled),
        _ => None,
    }
}

/// Whether dormant plugin `id`'s recorded `kind` entries still need a live VM to evaluate `fns`.
pub(crate) fn record_needs_wake(
    id: &str,
    bundled: bool,
    kind: &str,
    record: &opencode_plugin_runtime::dormant::Record,
    fns: &[&str],
) -> bool {
    record.window.get(kind).is_some_and(|es| {
        es.iter().any(|e| {
            e.fns.iter().any(|f| {
                fns.contains(&f.as_str()) && !(kind == "commands" && bundled && handles_flag(id, &e.key, f))
            })
        })
    })
}

/// Whether bundled dormant plugin `plugin_id`'s recorded command `key` has flag `flag`
/// (`"enabled"` or `"hidden"`) evaluated natively in Rust.
pub(crate) fn handles_flag(plugin_id: &str, key: &str, flag: &str) -> bool {
    lookup(plugin_id, key, flag).is_some()
}

/// Single source of truth for dormant bundled `session.panel` menu predicates evaluated natively
/// in Rust so `handles_panel_menu` and `evaluate_panel_menu` can never drift.
#[derive(Clone, Copy)]
enum LauncherMenuFlag {
    NewSideQuestion,
    SideQuestionHistory,
    SessionExists,
    SessionInProjectNotNarrow,
    SessionAndBrowserAvailable,
    SessionAndTerminalAvailable,
    ReviewPanelOpened,
}

fn lookup_panel(plugin_id: &str, key: &str, flag: &str) -> Option<NativeFlag> {
    match (plugin_id, key, flag) {
        // `plugins/media/init.js`: `enabled = () => Diagnostics.Get("media.enabled") === "on"`.
        ("media", "media.main", "enabled") => Some(NativeFlag::TranscriptMediaEnabled),
        _ => None,
    }
}

fn lookup_panel_menu(plugin_id: &str, key: &str, flag: &str) -> Option<LauncherMenuFlag> {
    match (plugin_id, key, flag) {
        ("btw", "btw.new", "when") => Some(LauncherMenuFlag::NewSideQuestion),
        ("btw", "btw.history", "when") => Some(LauncherMenuFlag::SideQuestionHistory),
        // `plugins/review/init.js`: `session != null && session.projectId != null && !Layout.Narrow()`.
        ("review", "review.open", "when") => Some(LauncherMenuFlag::SessionInProjectNotNarrow),
        // `plugins/review/init.js`: `Layout.PanelState("changes", sid) !== "closed"`.
        ("review", "review.open", "opened") => Some(LauncherMenuFlag::ReviewPanelOpened),
        // `plugins/browser/init.js`: `Sessions.Get(sid) != null && Browser.Available()`.
        ("browser", "browser.open", "when") => Some(LauncherMenuFlag::SessionAndBrowserAvailable),
        // `plugins/terminal/init.js`: `Sessions.Get(sid) != null && Terminal.Available()`.
        ("terminal", "terminal.new", "when") => Some(LauncherMenuFlag::SessionAndTerminalAvailable),
        // `plugins/file/init.js`: `Sessions.Get(sid) != null`.
        ("file", "file.open", "when") => Some(LauncherMenuFlag::SessionExists),
        _ => None,
    }
}

fn session_in_project(app: &App, session: &str) -> bool {
    app.session(session)
        .and_then(|info| crate::plugin_host::services::session::session_project_id(app, info))
        .is_some()
}

fn browser_available(app: &App) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        !app.browser_unsupported()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        false
    }
}

fn eval_native(app: &App, flag: NativeFlag) -> bool {
    match flag {
        NativeFlag::AlwaysFalse => false,
        NativeFlag::AlwaysTrue => true,
        NativeFlag::CanAskSideQuestion => {
            if app.active_session_id().is_some_and(|id| crate::plugin_host::native::side::enabled(app, id)) {
                app.can_write()
            } else {
                !app.narrow()
            }
        }
        NativeFlag::NotMemoryLogActive => !crate::plugin_host::services::diag::memory_log_active(),
        NativeFlag::RoutedSessionInProject => app.active_session_id().is_some_and(|sid| session_in_project(app, sid)),
        NativeFlag::ComposerOrLive => app.has_composer() || app.live(),
        NativeFlag::TranscriptMediaEnabled => app.settings.transcript_media(),
    }
}

/// Evaluates a recorded `enabled` or `hidden` callback for dormant bundled plugin `plugin_id`'s
/// command `key`, matching its JS predicate 1:1. Returns `None` for any unhandled command/flag.
pub(crate) fn evaluate(app: &App, plugin_id: &str, key: &str, flag: &str) -> Option<bool> {
    Some(eval_native(app, lookup(plugin_id, key, flag)?))
}

/// Whether dormant plugin `id` still needs a live VM to list New tab or `+` menu launchers.
pub(crate) fn launcher_needs_wake(
    id: &str,
    bundled: bool,
    record: &opencode_plugin_runtime::dormant::Record,
) -> bool {
    crate::plugin_host::runtime::dormant::launcher_needs_with(record, |kind, key| {
        bundled
            && match kind {
                "panels" => handles_panel(id, key),
                "menu_items" => handles_panel_menu(id, key, "when"),
                _ => false,
            }
    })
}

/// Whether bundled dormant plugin `plugin_id`'s launcher panel `key` evaluates `enabled` natively.
pub(crate) fn handles_panel(plugin_id: &str, key: &str) -> bool {
    lookup_panel(plugin_id, key, "enabled").is_some()
}

/// Evaluates a recorded `enabled` callback for dormant bundled plugin `plugin_id`'s launcher panel
/// `key`, matching its JS predicate 1:1. Returns `None` for any unhandled panel.
pub(crate) fn evaluate_panel(app: &App, plugin_id: &str, key: &str) -> Option<bool> {
    Some(eval_native(app, lookup_panel(plugin_id, key, "enabled")?))
}

/// Whether bundled dormant plugin `plugin_id`'s `session.panel` menu item `key` evaluates `flag`
/// (`"when"` or `"opened"`) natively.
pub(crate) fn handles_panel_menu(plugin_id: &str, key: &str, flag: &str) -> bool {
    lookup_panel_menu(plugin_id, key, flag).is_some()
}

/// Evaluates a recorded `when` or `opened` callback for dormant bundled plugin `plugin_id`'s
/// `session.panel` menu item `key` against `session`, matching its JS predicate 1:1.
pub(crate) fn evaluate_panel_menu(
    app: &App,
    plugin_id: &str,
    key: &str,
    flag: &str,
    session: &str,
) -> Option<bool> {
    Some(match lookup_panel_menu(plugin_id, key, flag)? {
        LauncherMenuFlag::SessionExists => app.session(session).is_some(),
        LauncherMenuFlag::NewSideQuestion => app.can_write() && app.session(session).is_some()
            && crate::plugin_host::native::side::enabled(app, session),
        LauncherMenuFlag::SideQuestionHistory => app.session(session).is_some()
            && crate::plugin_host::native::side::enabled(app, session),
        LauncherMenuFlag::SessionInProjectNotNarrow => session_in_project(app, session) && !app.narrow(),
        LauncherMenuFlag::SessionAndBrowserAvailable => app.session(session).is_some() && browser_available(app),
        LauncherMenuFlag::SessionAndTerminalAvailable => app.session(session).is_some() && !crate::flag("--read-only"),
        LauncherMenuFlag::ReviewPanelOpened => {
            crate::plugin_host::services::ui::panel_state(app, "review", "changes", session) != 0
        }
    })
}
