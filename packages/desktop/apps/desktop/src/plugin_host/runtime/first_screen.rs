//! Which built-in plugins draw on this launch's first screen, decided from the boot state before
//! any of them starts: those start before the first frame, so nothing they show arrives a frame
//! late, and the rest start after it (`super::boot::first_frame`). Each plugin's contributions come from
//! its source at build time (`sources::contributions`).
//!
//! - **Every route:** a server source whose servers were listed at the last run starts its `app_half`
//!   before the first frame so live server states publish immediately, while its `window_half` stays
//!   dormant (when a cached dormant record exists) unless Settings or a non-`Ready` tab cover on
//!   frame 0 needs it; plus the debug plugin while its bar (a `window.bottom` slot) is shown, and
//!   any `Slot` built-in whose cached dormant `Record` targets a slot drawn on this launch's route
//!   (failing open when no cached record exists yet so first-boot discovery is preserved).
//! - **Not before the frame on any route:** the updater's titlebar pill shows only once the
//!   updater's worker, started after the first frame, has an update ready, so it's hidden in the
//!   first frame and the second either way.
//! - **A session (not covered by Settings):** with a cached transcript on screen, the code block
//!   plugins whose languages its saved turns hold a block of (a link handler draws nothing: opening
//!   a link starts it); every plugin with a tab in the session's open desktop side/split or bottom
//!   pane (or the active narrow view on narrow windows), plus matching file viewers when the Files
//!   plugin has a `file://` tab there.
//! - **A session whose desktop side panel is open on New tab:** the plugins with an entry there
//!   that answers a function (a row's `when`, a panel's `enabled`, or a `session.panel.new*`
//!   slot). An entry that is all in its plugin's record draws from it, and a plugin with no entry
//!   there doesn't start for the view. A plugin with no record of this build starts.
//! - **Not before the frame:** a composer pill. The one built-in with one (Goal) shows it once the
//!   server has answered for the session's goal, which is after the first frame however early it
//!   starts; the composer asks for it as it draws (`surfaces::pill_views`), so it starts at the
//!   next turn.
//! - **Home and a draft:** only matching route/chrome slots (`home.main`,
//!   `new-session.composer.after`, `window.*`, `sidebar.*`) and the every-route items above.

use opencode_kit::model::{Message, Part, preview};
use opencode_plugin_runtime::dormant::{Entry, Record};
use opencode_storage::Lookup;

use crate::App;
use crate::panels::SessionPane;
use crate::route::Route;

use super::sources;

/// Target slot name recorded on a dormant `slots` contribution entry.
fn slot_at(e: &Entry) -> Option<&str> {
    e.spec.get("at").and_then(serde_json::Value::as_str)
}

/// Whether any desktop side/split/bottom pane is open for `session` (untracked).
fn any_pane_open(app: &App, session: &str) -> bool {
    if app.narrow() {
        return false;
    }
    let side_state = app.kernel.slots.untracked(&crate::panels::SIDE);
    let side = side_state.sessions.get(app.panel_root(session));
    let side_open = if rune::Tracked::untracked(&app.settings).shared_side_panel {
        side_state.shared_open.unwrap_or(false)
    } else {
        side.is_some_and(|st| st.visibility.open())
    };
    side_open || side.is_some_and(|st| st.bottom_open)
}

/// Whether a recorded slot entry with target `at` renders on `Route::Session { id: session }`
/// (excluding `session.panel.new*`, which are gated separately by `empty_side` / `shows_launchers`).
fn session_slot_at_shown(app: &App, session: &str, at: Option<&str>) -> bool {
    match at {
        Some("home.main" | "new-session.composer.after" | "session.panel.new" | "session.panel.new.list") => {
            false
        }
        Some("session.panel.end") => any_pane_open(app, session),
        // `session.header`, `session.location.menu`, `session.message.footer`,
        // `session.message.menu`, or any unknown future slot target.
        _ => true,
    }
}

/// Whether a single recorded slot entry `e` renders on `app`'s current window, Settings, and route
/// state (`session.panel.new*` are gated separately by `empty_side` / `shows_launchers`).
fn slot_entry_shown(app: &App, e: &Entry) -> bool {
    let at = slot_at(e);
    match at {
        Some("window.top" | "window.bottom" | "window.right" | "window.overlay" | "titlebar.end") => return true,
        Some("sidebar.section" | "sidebar.header" | "sidebar.footer") => {
            return !app.window.is_settings();
        }
        _ => {}
    }
    if app.settings_open() {
        return false;
    }
    match rune::Tracked::untracked(&app.route) {
        Route::Home | Route::Automations => at == Some("home.main"),
        Route::Draft(_) => matches!(at, Some("new-session.composer.after" | "composer.before" | "composer.toolbar")),
        Route::Session { id: session, .. } => session_slot_at_shown(app, session, at),
    }
}

/// Whether plugin `id`'s cached dormant `record` contributes any slot rendered right now
/// (excluding `debug`, whose `window.bottom` bar is gated explicitly by [`debug_bar_shown`]).
pub(super) fn record_slot_shown(app: &App, id: &str, record: &Record) -> bool {
    if id == "debug" {
        return false;
    }
    record.window.get("slots").is_some_and(|es| es.iter().any(|e| slot_entry_shown(app, e)))
}

/// Whether plugin `id`'s cached dormant `record` contributes any slot rendered when routing to or
/// pre-warming `session` (ignoring `app.route`, which may still be `Home` or another session).
pub(super) fn record_slot_shown_for_session(app: &App, id: &str, session: &str, record: &Record) -> bool {
    if id == "debug" {
        return false;
    }
    record.window.get("slots").is_some_and(|es| {
        es.iter().any(|e| match slot_at(e) {
            Some("window.top" | "window.bottom" | "window.right" | "window.overlay" | "titlebar.end") => true,
            Some("sidebar.section" | "sidebar.header" | "sidebar.footer") => !app.window.is_settings(),
            at => session_slot_at_shown(app, session, at),
        })
    })
}

/// Dormant bundled plugins whose cached slot record matches `app`'s current route/window state
/// (used after Stage B settles deferred built-ins on launches where stores were not ready before
/// Frame 0).
pub(super) fn dormant_route_slots(app: &App) -> Vec<String> {
    rune::Tracked::untracked(&app.plugins)
        .dormant
        .asleep
        .iter()
        .filter(|(id, a)| record_slot_shown(app, id, &a.record))
        .map(|(id, _)| id.clone())
        .collect()
}

/// Stored `(plugin, instance)` tabs in `session`'s currently visible desktop side/split or bottom
/// panes (`Vec::new()` on narrow windows, where desktop panes are unmounted).
///
/// Every tab in an open desktop pane is included (not only the selected tab) because
/// `ui::panels::list` queries only running plugins, `select_side_tab` does not synchronously wake
/// dormant owners, `event_wakes::has_shown_dormant_pane` scans all open-pane tabs, and built-in
/// panel plugins depend on live `list` / `tabTitle` / `label` callbacks for strip pills.
///
/// Uses untracked reads so dormancy checks and route/boot planning never dirty `Tracked` state.
pub(super) fn shown_panel_tabs<'a>(app: &'a App, session: &str) -> Vec<(&'a str, &'a str)> {
    if app.narrow() {
        return Vec::new();
    }
    let side_state = app.kernel.slots.untracked(&crate::panels::SIDE);
    let Some(side) = side_state.sessions.get(app.panel_root(session)) else {
        return Vec::new();
    };
    let side_open = if rune::Tracked::untracked(&app.settings).shared_side_panel {
        side_state.shared_open.unwrap_or(false)
    } else {
        side.visibility.open()
    };
    let tabs = &side.tab_state.tabs;
    tabs.all
        .iter()
        .filter(|k| match tabs.panes.get(*k).copied().unwrap_or(SessionPane::Side) {
            SessionPane::Bottom => side.bottom_open,
            _ => side_open,
        })
        .filter_map(|k| crate::panels::tabs::split_panel_key(k))
        .collect()
}

/// Whether `record`'s recorded `file_viewers` match any open `file://<path>` tab instance.
/// Returns `true` conservatively when a viewer entry lacks a plain non-empty `extensions` list
/// and at least one file path tab is open.
pub(super) fn needs_file_viewer(
    record: &opencode_plugin_runtime::dormant::Record,
    file_instances: &[&str],
) -> bool {
    let Some(viewers) = record.window.get("file_viewers").filter(|es| !es.is_empty()) else {
        return false;
    };
    let paths: Vec<&str> = file_instances
        .iter()
        .filter_map(|inst| inst.strip_prefix("//").filter(|p| !p.is_empty()))
        .collect();
    if paths.is_empty() {
        return false;
    }
    for entry in viewers {
        let Some(exts) = entry
            .spec
            .get("extensions")
            .and_then(serde_json::Value::as_array)
            .filter(|a| !a.is_empty())
        else {
            return true;
        };
        for ext_val in exts {
            let Some(wanted) = ext_val.as_str().map(|s| s.trim_start_matches('.')).filter(|s| !s.is_empty()) else {
                return true;
            };
            if paths.iter().any(|path| {
                std::path::Path::new(path)
                    .extension()
                    .and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|ext| ext.eq_ignore_ascii_case(wanted))
            }) {
                return true;
            }
        }
    }
    false
}

/// Maximum decoded transcript bytes scanned when checking for fenced plugin code blocks;
/// exceeding this budget returns conservative `true` so huge transcripts never stall the UI thread.
pub(super) const CODE_BLOCK_SCAN_BUDGET_BYTES: usize = 2 * 1024 * 1024;

/// Moves the legacy `settings.keep_screen_active` flag into `plugin.pairing` once before starting.
pub(super) fn migrate_pairing_keep_screen_active(app: &App, id: &str) {
    if id == "pairing"
        && app.settings.keep_screen_active
        && crate::plugin_host::stores::text("pairing", "plugin.pairing", "keepScreenActive").is_none()
    {
        crate::plugin_host::stores::set("plugin.pairing", "keepScreenActive", "true".to_owned());
    }
}

/// Whether Pairing should boot its `app_half` to hold `Power.KeepAwake` from launch.
fn pairing_keep_screen_active(app: &App) -> bool {
    if !crate::plugin_host::stores::answers_for("pairing") {
        return false;
    }
    if let Some(v) = crate::plugin_host::stores::text("pairing", "plugin.pairing", "keepScreenActive") {
        return matches!(&*v, "true" | "\"true\"");
    }
    app.settings.keep_screen_active
}

/// First-screen boot split for bundled plugins: full window-half boots plus remembered
/// `ServerSource` plugins and keep-awake `pairing` that boot `app_half`-only with their
/// already-resolved dormant records.
pub(super) struct Plan {
    pub full: Vec<&'static str>,
    pub app_only: Vec<(&'static str, opencode_plugin_runtime::dormant::Record)>,
}

/// Returns the cached dormant `Record` when a remembered `ServerSource` plugin or `pairing`
/// (with Keep Screen Active enabled) should boot `app_half`-only, leaving its `window_half`
/// dormant until Settings, a non-`Ready` tab cover, or an action needs it. First-ever launches
/// (no cached record) and `--plugins-eager` return `None` so contributions are recorded first.
fn app_half_only_record<'a>(
    app: &'a App,
    found: &sources::Found,
) -> Option<&'a opencode_plugin_runtime::dormant::Record> {
    if crate::flag("--plugins-eager")
        || found.tier != crate::plugin_host::Tier::Bundled
        || found.manifest.app.is_none()
    {
        return None;
    }
    let id = found.manifest.id.as_str();
    let is_server_source =
        sources::contributions(id).contains(&"ServerSource") && crate::plugin_host::server_sources::remembers(id);
    let is_pairing_awake = id == "pairing" && pairing_keep_screen_active(app);
    if !is_server_source && !is_pairing_awake {
        return None;
    }
    let hash = sources::files_hash(id, &found.origin, found.tier)?;
    let rec = app.plugins.dormant.kept(id, &hash)?;
    if super::dormant_sweep::record_matches_active_settings_page(app, id, rec) {
        return None;
    }
    if is_server_source && super::dormant_sweep::route_on_non_ready_server_cover(app, id, Some(rec)) {
        return None;
    }
    Some(rec)
}

/// Adopts the `app_only` plugins selected by [`plan`] into `Life::Dormant` without re-reading or
/// re-hashing their records, then starts only their `app_half` before frame 0.
pub(super) fn boot_app_halves(
    app: &mut App,
    mut app_only: Vec<(&'static str, opencode_plugin_runtime::dormant::Record)>,
) {
    if app_only.is_empty() {
        return;
    }
    for found in app.plugins.boot.take_later() {
        if let Some(pos) = app_only.iter().position(|(id, _)| *id == found.manifest.id) {
            let (_, rec) = app_only.swap_remove(pos);
            super::boot::adopt_one(app, found, Some(rec), None);
        } else {
            app.plugins.boot.push_later(found);
        }
    }
    start_dormant_app_halves(app);
}

/// Starts `app_half` only (leaving `window_half` dormant) for any dormant bundled `ServerSource`
/// plugin with remembered servers or `pairing` with Keep Screen Active enabled whose store values
/// are ready. Wakes `window_half` too when the active route views a non-`Ready` cover server.
pub(super) fn start_dormant_app_halves(app: &mut App) {
    let pairing_awake = pairing_keep_screen_active(app);
    let ids: Vec<(String, bool)> = app
        .plugins
        .list
        .iter()
        .filter_map(|p| {
            if p.tier != crate::plugin_host::Tier::Bundled
                || !matches!(p.life, crate::plugin_host::Life::Dormant)
                || p.manifest.app.is_none()
            {
                return None;
            }
            let id = p.manifest.id.as_str();
            let server_source =
                sources::contributions(id).contains(&"ServerSource") && crate::plugin_host::server_sources::remembers(id);
            let pairing = id == "pairing" && pairing_awake;
            (server_source || pairing).then(|| (p.manifest.id.clone(), server_source))
        })
        .collect();
    for (id, server_source) in ids {
        super::lifecycle::start_app_half(app, &id);
        if server_source && super::dormant_sweep::route_on_non_ready_server_cover(app, &id, None) {
            super::dormant::wake(app, &id, super::dormant::Why::Use);
        }
    }
}

/// Computes the built-in plugins `app`'s first screen needs: full window-half boots (`full`) and
/// remembered `ServerSource` plugins that boot `app_half`-only (`app_only`).
pub(super) fn plan(app: &App, builtins: &[sources::Found]) -> Plan {
    let record = |id: &str| {
        let found = builtins.iter().find(|f| f.manifest.id == id)?;
        let hash = sources::files_hash(id, &found.origin, found.tier)?;
        app.plugins.dormant.kept(id, &hash)
    };
    let has = |id: &str, kinds: &[&str]| sources::contributions(id).iter().any(|k| kinds.contains(k));
    let mut out: Vec<&'static str> = Vec::new();
    let mut app_only: Vec<(&'static str, opencode_plugin_runtime::dormant::Record)> = Vec::new();
    let pairing_awake = pairing_keep_screen_active(app);
    for id in sources::builtin_ids() {
        let server_source = has(id, &["ServerSource"]) && crate::plugin_host::server_sources::remembers(id);
        let pairing = id == "pairing" && pairing_awake;
        if server_source || pairing {
            if let Some(rec) = builtins.iter().find(|f| f.manifest.id == id).and_then(|f| app_half_only_record(app, f)) {
                app_only.push((id, rec.clone()));
            } else if server_source {
                out.push(id);
            }
        }
        // Filter `Slot` built-ins by their cached dormant `Record`'s `slot_at(e)` for the launch
        // route (matching `dormant_sweep::shown_in_window`), failing open when no cached record
        // exists yet so first-boot plugin discovery is preserved. `debug` is gated explicitly by
        // `debug_bar_shown()` below.
        if id != "debug"
            && has(id, &["Slot"])
            && record(id).is_none_or(|rec| record_slot_shown(app, id, rec))
        {
            out.push(id);
        }
    }
    if debug_bar_shown() {
        out.push("debug");
    }
    if let Some(open) = &app.plugins.dialog
        && let Some(id) = sources::builtin_ids().find(|id| *id == &*open.plugin)
    {
        out.push(id);
    }
    let finish = |mut full: Vec<&'static str>, mut app_only: Vec<(&'static str, Record)>| {
        full.sort_unstable();
        full.dedup();
        app_only.retain(|(id, _)| !full.contains(id));
        Plan { full, app_only }
    };
    if app.settings_open() {
        for id in sources::builtin_ids() {
            if has(id, &["Setting", "SettingsPage", "ServerSource"])
                && record(id).is_some_and(|rec| {
                    super::dormant_sweep::record_matches_active_settings_page(app, id, rec)
                })
            {
                out.push(id);
            }
        }
        return finish(out, app_only);
    }
    let Route::Session { server, id: session } = &*app.route else {
        return finish(out, app_only);
    };
    // The saved turns on screen: reuse the already-decoded cold transcript when `server` is
    // checked out (avoiding a second zstd decode on frame 0), otherwise decode the boot packet's
    // `session_preview` row (`v2..=v6` raw or `v7` compressed) without touching global stores.
    let cold = app.launch.cold_transcripts.contains_key(session);
    let loaded = (cold && crate::servers::runtime::active(app) == server)
        .then(|| rune::Tracked::untracked(&app.transcripts).get(session))
        .flatten();
    let decoded = (cold && loaded.is_none())
        .then(|| crate::storage::boot_preview(server.as_str(), session).and_then(|(_, bytes)| preview::decode_for_search(&bytes)))
        .flatten();
    let saved = cold.then(|| loaded.map(|t| t.messages.as_slice()).or(decoded.as_deref()));
    let draws_block = |id: &str| match (saved, sources::code_languages(id)) {
        (None, _) => false,
        (Some(Some(messages)), Some(languages)) => messages_have_code_block(messages, languages, CODE_BLOCK_SCAN_BUDGET_BYTES),
        (Some(Some(messages)), None) => record(id).is_none_or(|rec| {
            super::dormant::code_block_languages(rec)
                .is_none_or(|languages| messages_have_code_block(messages, &languages, CODE_BLOCK_SCAN_BUDGET_BYTES))
        }),
        // Turns this can't read: it starts, as it did.
        (Some(None), _) => true,
    };
    // A link handler draws nothing: it answers when a link is opened, which starts it (`commands::open_link`).
    out.extend(sources::builtin_ids().filter(|id| has(id, &["CodeBlock"]) && draws_block(id)));
    // `wasm32` seeds viewport width before `boot::setup`; on native, `Narrow` measures window width
    // during first layout, so native narrow gating takes effect right after initial measurement.
    let narrow = app.narrow();
    let side_state = app.kernel.slots.get(&crate::panels::SIDE);
    // A subagent's page draws its root's strip (`App::panel_root`).
    let side = side_state.sessions.get(app.panel_root(session));
    let side_open = if app.settings.shared_side_panel {
        side_state.shared_open.unwrap_or(false)
    } else {
        side.is_some_and(|st| st.visibility.open())
    };
    let mut shown_tabs = shown_panel_tabs(app, session);
    if narrow
        && let Some(tab) = crate::panels::tabs::split_panel_key(app.narrow_view())
    {
        shown_tabs.push(tab);
    }
    let with_tabs: Vec<&str> = shown_tabs.iter().map(|&(plugin, _)| plugin).collect();
    let file_instances: Vec<&str> = shown_tabs.iter().filter_map(|&(plugin, inst)| (plugin == "file").then_some(inst)).collect();
    let has_file_path = file_instances.iter().any(|inst| inst.starts_with("//") && inst.len() > 2);
    let has_side_tab = side.is_some_and(|side| {
        side.tab_state.tabs.all.iter().any(|k| side.tab_state.tabs.panes.get(k).copied().unwrap_or(SessionPane::Side) != SessionPane::Bottom)
    });
    let empty_side = !narrow && side_open && !has_side_tab;
    if !with_tabs.is_empty() || empty_side {
        let launcher = |id: &str| {
            has(id, &["Panel", "MenuItem", "Slot"]) && record(id).is_none_or(super::dormant::launcher_needs)
        };
        // Only wake FileViewer plugins (e.g. `microsoft-office`) when a shown `file://` tab matches
        // their recorded extensions; opening another file later wakes via `surfaces::file_viewer`.
        let needs_viewer = |id: &str| {
            has_file_path
                && has(id, &["FileViewer"])
                && record(id).is_none_or(|rec| needs_file_viewer(rec, &file_instances))
        };
        out.extend(sources::builtin_ids().filter(|id| with_tabs.contains(id) || needs_viewer(id) || (empty_side && launcher(id))));
    }
    finish(out, app_only)
}

/// Whether any user, assistant, reasoning, or note text in `messages` holds an opening fence for
/// any language in `languages`. Scans newest-first up to `budget_bytes`, returning conservative
/// `true` past budget so huge transcripts never stall the UI thread.
pub(super) fn messages_have_code_block(messages: &[Message], languages: &[&str], budget_bytes: usize) -> bool {
    if languages.is_empty() {
        return false;
    }
    let mut scanned: usize = 0;
    let check_str = |scanned: &mut usize, text: &str| -> bool {
        if text.len() > budget_bytes.saturating_sub(*scanned) {
            return true;
        }
        *scanned += text.len();
        languages.iter().any(|lang| fenced(text.as_bytes(), lang))
    };
    let check_prose = |scanned: &mut usize, text: &opencode_kit::model::ProseText| -> bool {
        if text.is_settled() && !text.may_have_fence() {
            return false;
        }
        if text.len() > budget_bytes.saturating_sub(*scanned) {
            return true;
        }
        if !text.may_have_fence() {
            *scanned += text.len();
            return false;
        }
        check_str(scanned, &text.as_cow())
    };
    let check_reasoning = |scanned: &mut usize, text: &opencode_kit::model::ReasoningText| -> bool {
        if text.is_settled() && !text.may_have_fence() {
            return false;
        }
        if text.len() > budget_bytes.saturating_sub(*scanned) {
            return true;
        }
        if !text.may_have_fence() {
            *scanned += text.len();
            return false;
        }
        check_str(scanned, &text.as_cow())
    };
    messages.iter().rev().any(|msg| match msg {
        Message::User { text, .. } => check_prose(&mut scanned, text),
        Message::Assistant(a) => a.parts.iter().rev().any(|part| match part {
            Part::Text { text } => check_prose(&mut scanned, text),
            Part::Reasoning { text, .. } => check_reasoning(&mut scanned, text),
            Part::Tool(_) => false,
        }),
        Message::Note { text, step, .. } => {
            step.parts.iter().rev().any(|part| match part {
                Part::Text { text } => check_prose(&mut scanned, text),
                Part::Reasoning { text, .. } => check_reasoning(&mut scanned, text),
                Part::Tool(_) => false,
            }) || check_str(&mut scanned, text)
        }
        Message::Compaction(_) | Message::Notice(_) => false,
    })
}

/// Whether `saved` (decoded message text bytes) holds the opening fence of a `language` code
/// block: three or more backticks or tildes, then the language, any case, ending the word. A
/// longer language that starts with it doesn't count; text that only quotes such a fence does,
/// and then the plugin starts as it did.
fn fenced(saved: &[u8], language: &str) -> bool {
    let language = language.as_bytes();
    let mut at = 0;
    while let Some(found) = saved[at..].windows(3).position(|w| w == b"```" || w == b"~~~") {
        let fence = saved[at + found];
        let mut rest = &saved[at + found..];
        let run = rest.iter().take_while(|b| **b == fence).count();
        rest = &rest[run..];
        let pad = rest.iter().take_while(|b| **b == b' ' || **b == b'\t').count();
        rest = &rest[pad..];
        let named = rest.len() >= language.len() && rest[..language.len()].eq_ignore_ascii_case(language);
        if named && rest.get(language.len()).is_none_or(|b| !(b.is_ascii_alphanumeric() || b"-_+#.".contains(b))) {
            return true;
        }
        at += found + run;
    }
    false
}

/// Whether the debug bar is up at launch: `true` only when `plugin.debug`'s saved `bar` value is
/// loaded and sets `visible: true`. Its default is hidden (`plugins/debug/init.js`), so returning
/// `false` while `Lookup::Pending` avoids falsely waking the `debug` VM between stage B dropping
/// the boot packet and `stores::load` hydrating `plugin.debug` (which wakes `debug` in
/// `boot::start_later` if `visible: true` was saved).
pub(super) fn debug_bar_shown() -> bool {
    if crate::plugin_host::services::diag::memory_log_active() {
        return true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::var_os("OPENCODE_DESKTOP_MEMORY_LOG").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    let ns = opencode_storage::plugin_namespace("debug");
    let value = match crate::storage::plugin_value(&ns, "bar") {
        Lookup::Pending => crate::storage::boot_packet().map_or(Lookup::Pending, |boot| boot.plugin_value(&ns, "bar")),
        ready => ready,
    };
    match value {
        Lookup::Pending => false,
        Lookup::Ready(v) => v.and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok()).and_then(|v| v.get("visible")?.as_bool()).unwrap_or(false),
    }
}
