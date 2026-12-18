//! Native Rust evaluation of `enabled` and `hidden` command predicates for dormant bundled
//! plugins, avoiding Command Palette and `/` suggestion wake storms while keeping every
//! third-party, dev/override, and unknown future command on the live JS path.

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
    NotNarrow,
    NotMemoryLogActive,
    RoutedSessionInProject,
    ComposerOrLive,
    TranscriptMediaEnabled,
}

fn lookup(plugin_id: &str, key: &str, flag: &str) -> Option<NativeFlag> {
    match (plugin_id, key, flag) {
        // `plugins/browser/init.js` `scoped(...)`: `enabled: () => Browser.Focused() != null`.
        // While `browser` is dormant, `has_native_browser_tabs` guarantees no browser tab exists.
        (
            "browser",
            "browser.reloadPage"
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
        // `plugins/btw/init.js`: `enabled: () => !Layout.Narrow()`.
        ("btw", "btw.ask", "enabled") => Some(NativeFlag::NotNarrow),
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

/// Evaluates a recorded `enabled` or `hidden` callback for dormant bundled plugin `plugin_id`'s
/// command `key`, matching its JS predicate 1:1. Returns `None` for any unhandled command/flag.
pub(crate) fn evaluate(app: &App, plugin_id: &str, key: &str, flag: &str) -> Option<bool> {
    Some(match lookup(plugin_id, key, flag)? {
        NativeFlag::AlwaysFalse => false,
        NativeFlag::AlwaysTrue => true,
        NativeFlag::NotNarrow => !app.narrow(),
        NativeFlag::NotMemoryLogActive => !crate::plugin_host::services::diag::memory_log_active(),
        NativeFlag::RoutedSessionInProject => app
            .active_session_id()
            .and_then(|sid| app.session(sid))
            .and_then(|info| crate::plugin_host::services::session::session_project_id(app, info))
            .is_some(),
        NativeFlag::ComposerOrLive => app.has_composer() || app.live(),
        NativeFlag::TranscriptMediaEnabled => app.settings.transcript_media(),
    })
}
