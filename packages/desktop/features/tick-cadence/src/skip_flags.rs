//! Per-system deferral bitmasks and quiet-mode skip classification for
//! [`super::cadence::PollCadence`].

#![forbid(unsafe_code)]

use super::cadence::PollMode;
use super::host::TickCadenceHost;

const SKIP_SAME_FRAME: u64 = 1 << 0;
pub const SKIP_SETTINGS_CLOSED: u64 = 1 << 1;
const SKIP_QUIET: u64 = 1 << 2;
const SKIP_DRAG: u64 = 1 << 3;
pub const SKIP_SWITCHER_IDLE: u64 = 1 << 4;
pub const SKIP_HOME_IDLE: u64 = 1 << 5;
pub const SKIP_PROJECT_SWITCHER_IDLE: u64 = 1 << 6;
pub const SKIP_BRANCH_PICKER_IDLE: u64 = 1 << 7;
pub const SKIP_MENTIONS_IDLE: u64 = 1 << 8;
pub const SKIP_FIND_IDLE: u64 = 1 << 9;
pub const SKIP_MODEL_PICKER_IDLE: u64 = 1 << 10;
pub const SKIP_DICTATION_IDLE: u64 = 1 << 11;
pub const SKIP_EGG_IDLE: u64 = 1 << 12;
pub const SKIP_HOVER_PREFETCH_IDLE: u64 = 1 << 13;
pub const SKIP_FILES_QUIET: u64 = 1 << 14;
pub const SKIP_SLASH_IDLE: u64 = 1 << 15;
pub const SKIP_TIMELINE_QUIET: u64 = 1 << 16;
pub const SKIP_PANELS_QUIET: u64 = 1 << 17;
pub const SKIP_TERMINAL_QUIET: u64 = 1 << 18;
pub const SKIP_DROPZONE_QUIET: u64 = 1 << 19;
pub const SKIP_HISTORY_QUIET: u64 = 1 << 20;
pub const SKIP_LAUNCH_QUIET: u64 = 1 << 21;
pub const SKIP_LAYOUT_QUIET: u64 = 1 << 22;
pub const SKIP_DIAG_VIEWER_QUIET: u64 = 1 << 23;
pub const SKIP_POPUP_QUIET: u64 = 1 << 24;
pub const SKIP_PLUGINS_QUIET: u64 = 1 << 25;
pub const SKIP_BROWSER_IDLE: u64 = 1 << 26;
pub const SKIP_BROWSER_RPC_QUIET: u64 = 1 << 27;
pub const SKIP_RUNE_MCP_QUIET: u64 = 1 << 28;
pub const SKIP_LINE_REVEAL_QUIET: u64 = 1 << 29;
pub const SKIP_NAV_IDLE: u64 = 1 << 30;
pub const SKIP_SERVERS_RUNTIME_QUIET: u64 = 1 << 31;
const SKIP_DRAFT_QUIET: u64 = 1 << 32;
pub const SKIP_BG_SERVERS_QUIESCENT: u64 = 1 << 33;
const SKIP_UPDATER_QUIET: u64 = 1 << 34;

/// Every quiet-mode skip bit (all `SKIP_*` flags in `0..=34` except `SKIP_DRAG`, plus omitting the
/// native-only `SKIP_DIAG_VIEWER_QUIET` and `SKIP_BROWSER_RPC_QUIET` bits on `wasm32`).
/// Required in `PollCadenceDecision::skip_mask` before `tick::poll` may fast-exit before `SpanBatch`.
#[cfg(not(target_arch = "wasm32"))]
pub const FAST_EXIT_REQUIRED_SKIP_MASK: u64 = ((1u64 << 35) - 1) & !SKIP_DRAG;

#[cfg(target_arch = "wasm32")]
pub const FAST_EXIT_REQUIRED_SKIP_MASK: u64 =
    ((1u64 << 35) - 1) & !(SKIP_DRAG | SKIP_DIAG_VIEWER_QUIET | SKIP_BROWSER_RPC_QUIET);

/// Scheduled system names not covered by [`FAST_EXIT_REQUIRED_SKIP_MASK`] whose idle/deadline
/// invariants are explicitly verified by `tick::poll`'s pre-`SpanBatch` fast exit. Any newly
/// registered unflagged system absent from this list causes fast-exit certification to fail closed.
pub const FAST_EXIT_KNOWN_UNFLAGGED: &[&str] = &[
    "connect.split",
    "find.split",
    "glitch.split",
    "inbox.sends",
    "jobs.poll",
    "key_sequence.focus",
    "mcp_apps.poll",
    "model_picker.split",
    "nav.settle_moves",
    "plugin_host.engine",
    "question.confirm",
    "session.landing",
    "session_pages.poll",
    "tick.stream",
    "tick.submit",
    "web_updater.poll",
];

/// True when a scheduled system with `flags` is either skipped under
/// [`FAST_EXIT_REQUIRED_SKIP_MASK`] or explicitly audited in [`FAST_EXIT_KNOWN_UNFLAGGED`].
#[inline]
pub fn is_fast_exit_covered_system(name: &str, flags: u64) -> bool {
    (flags & FAST_EXIT_REQUIRED_SKIP_MASK) != 0 || FAST_EXIT_KNOWN_UNFLAGGED.contains(&name)
}

/// Reactive UI-coupled quiet skip bits cleared mid-tick whenever an earlier `Ingest` / `Derive`
/// system reports `changed == true` (e.g. a live SSE event arriving in `tick.stream` mid-scroll or
/// `tabs.navigation` disarming deferred route side effects), ensuring timeline, `files.poll`,
/// panels, layout, popup, plugins, `restore.show_draft`, `browser_rpc.poll`, `rune_mcp`,
/// `line_reveal`, `tabs.navigation`, and `servers.background` react in the exact same tick
/// (`0 ms`) while background housekeeping `SKIP_QUIET` systems stay throttled.
pub const QUIET_DYNAMIC_CLEAR_MASK: u64 = SKIP_TIMELINE_QUIET
    | SKIP_FILES_QUIET
    | SKIP_PANELS_QUIET
    | SKIP_LAYOUT_QUIET
    | SKIP_POPUP_QUIET
    | SKIP_PLUGINS_QUIET
    | SKIP_DRAFT_QUIET
    | SKIP_BROWSER_RPC_QUIET
    | SKIP_RUNE_MCP_QUIET
    | SKIP_LINE_REVEAL_QUIET
    | SKIP_NAV_IDLE
    | SKIP_BG_SERVERS_QUIESCENT;

/// True when a system with `flags` should be skipped under `mask`, re-checking same-tick browser
/// CDP/epoch arrivals so `browser.poll` returning `false` never defers `browser_rpc.poll`, and
/// bypassing `SKIP_UPDATER_QUIET` whenever an updater wake is pending.
#[inline]
pub fn should_skip_system(host: &dyn TickCadenceHost, flags: u64, mask: u64) -> bool {
    let hit = flags & mask;
    if hit == 0 {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    let _ = host;
    #[cfg(not(target_arch = "wasm32"))]
    if (hit == SKIP_BROWSER_RPC_QUIET && host.has_same_tick_browser_events())
        || (hit == SKIP_UPDATER_QUIET && host.has_pending_updater_wake())
    {
        return false;
    }
    true
}

#[inline]
pub const fn skip_mask_for(mode: PollMode, idle_mask: u64) -> u64 {
    match mode {
        PollMode::Full => idle_mask,
        PollMode::SameFrame => SKIP_SAME_FRAME | SKIP_UPDATER_QUIET | idle_mask,
        PollMode::Quiet => {
            SKIP_SAME_FRAME | SKIP_QUIET | SKIP_DRAFT_QUIET | SKIP_UPDATER_QUIET | idle_mask
        }
        PollMode::Drag => {
            SKIP_SAME_FRAME
                | SKIP_QUIET
                | SKIP_DRAFT_QUIET
                | SKIP_DRAG
                | SKIP_UPDATER_QUIET
                | idle_mask
        }
    }
}

/// Per-system deferral bitmasks evaluated once per resolved schedule into `SkipPlan`.
/// Interactive pickers, overlays, active timeline/panel animations, and agent RPC/MCP executors
/// stay live (`0 ms`) whenever active or armed, while quiescent systems step down to `12.5 Hz`
/// (`80 ms`) on `PollMode::Quiet` scroll/inertia frames.
pub fn system_skip_flags(name: &'static str) -> u64 {
    match name {
        "windows.persist" | "restore.persist" | "tab_hibernate.poll" | "keep_awake.poll" | "annotations.poll_saved"
        | "updater.poll_owed" | "windows.peer.behind" | "reconnect.audit"
        | "servers.health" | "projects.home" | "launch.trace"
        | "appearance.poll" | "text_rendering.poll" | "language.poll" | "diag_capture.poll"
        | "export_logs.poll" | "install_cli.poll"
        | "office.poll" | "glitch.poll" | "open_in.poll" | "tips.poll"
        | "automations.poll" | "snooze-tabs.poll"
        | "session_menu.unread" | "session_menu.preferences" => {
            SKIP_SAME_FRAME | SKIP_QUIET
        }
        "settings.split" | "settings.search" | "settings.servers_unavailable" | "settings.worktrees"
        | "settings.project" | "settings.about" | "settings.theme_picker"
        | "settings.projects" => SKIP_SETTINGS_CLOSED,
        "restore.show_draft" => SKIP_DRAFT_QUIET,
        "updater.poll" => SKIP_UPDATER_QUIET,
        "restore.places" | "restore.undo" | "appearance.icons" | "speech.poll"
        | "notifications.poll" | "deep_links.drain" | "flags.poll" | "quote.poll"
        | "line_comments.poll" | "files.reply_links" | "turn_errors.poll" | "go_limit.poll" | "copied.poll"
        | "diagram.poll" | "location_missing.poll"
        | "session_menu.poll_rename" | "session_menu.poll_delete" | "turn_diffs.poll"
        | "review.poll" | "plugin_host.inspector.poll" | "tab_hints.poll" | "tab_preview.poll"
        | "sidebar-sections.poll" | "sidebar-sync.poll" | "new_navigation.poll" | "inbox_model.poll"
        | "session_status.poll" | "tab-groups.poll" | "sidebar-selection.poll"
        | "knobs.sync" | "panels.sync_composer" | "app.output_errors" | "inbox.outbox"
        | "session_viewed.poll" | "history.rewind" | "timeline.math"
        | "composer_input.suggestions" | "composer_input.uploads" | "composer_input.attach"
        | "reconnect.poll" | "session_state.poll" | "status_toast.poll"
        | "plugin_host.pill_attention" | "narrow.poll" | "strip-motion.poll"
        | "settings.themes_catalog" | "chip_preview.poll" | "servers.connect_screen" => SKIP_QUIET,
        "working.sync" | "timeline.dock_morph" | "disclosure.poll" | "timeline.projection"
        | "timeline.images" | "subagents.shells"
        | "timeline_extras.todos" | "timeline_extras.agent_rows" | "splash.poll" => SKIP_TIMELINE_QUIET,
        "session_media.poll" => SKIP_TIMELINE_QUIET | SKIP_DRAG,
        "context_window.poll" => SKIP_SAME_FRAME | SKIP_DRAG,
        "line_reveal.poll" => SKIP_LINE_REVEAL_QUIET,
        "panels.poll" => SKIP_PANELS_QUIET,
        "terminal.poll" => SKIP_TERMINAL_QUIET,
        "composer_input.dropzone" => SKIP_DROPZONE_QUIET,
        "history.message_nav" => SKIP_HISTORY_QUIET | SKIP_DRAG,
        "history.jump" | "history.fork" => SKIP_HISTORY_QUIET,
        "launch.poll" => SKIP_LAUNCH_QUIET,
        "layout_state.poll" => SKIP_LAYOUT_QUIET,
        "diag_viewer.poll" => SKIP_DIAG_VIEWER_QUIET,
        "popup.poll" => SKIP_POPUP_QUIET,
        "plugin_host.poll" => SKIP_PLUGINS_QUIET,
        "switcher.poll" => SKIP_SWITCHER_IDLE | SKIP_DRAG,
        "workspace_tools.home_search" | "home_hover.poll" => SKIP_HOME_IDLE | SKIP_DRAG,
        "project_switcher.poll" => SKIP_PROJECT_SWITCHER_IDLE | SKIP_DRAG,
        "workspace_tools.branch_picker" => SKIP_BRANCH_PICKER_IDLE | SKIP_DRAG,
        "mentions.poll" => SKIP_MENTIONS_IDLE | SKIP_DRAG,
        "find.poll" => SKIP_FIND_IDLE | SKIP_DRAG,
        "model_picker.hover" => SKIP_MODEL_PICKER_IDLE | SKIP_DRAG,
        "dictation.poll" => SKIP_DICTATION_IDLE | SKIP_DRAG,
        "egg.poll" => SKIP_EGG_IDLE | SKIP_DRAG,
        "hover_prefetch.poll" => SKIP_HOVER_PREFETCH_IDLE,
        "files.split" => SKIP_FILES_QUIET,
        "files.poll" => SKIP_FILES_QUIET | SKIP_DRAG,
        "composer_input.commands" => SKIP_SLASH_IDLE,
        "browser.poll" => SKIP_BROWSER_IDLE,
        "servers.runtime" => SKIP_SERVERS_RUNTIME_QUIET,
        "servers.background" => SKIP_BG_SERVERS_QUIESCENT,
        "browser_rpc.poll" => SKIP_BROWSER_RPC_QUIET | SKIP_DRAG,
        "workspace_tools.rune_mcp" => SKIP_RUNE_MCP_QUIET,
        "tabs.navigation" => SKIP_NAV_IDLE,
        _ => 0,
    }
}
