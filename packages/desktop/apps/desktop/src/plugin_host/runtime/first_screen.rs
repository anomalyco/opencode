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
//!
//! All host inspection operates through [`PluginLifecycleHost`]; [`debug_bar_shown`] forwards its
//! zero-argument check to `lifecycle::adapter::debug_bar_shown`.

#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::path::Path;

use opencode_kit::model::{Message, Part, ProseText, ReasoningText, preview};
use opencode_plugin_runtime::dormant::{Entry, Record};
use opencode_plugin_runtime::sources::{Found, Tier};
use serde_json::Value;

use super::lifecycle::host::{
    ActiveRoute, FindPlugin, HostAction as A, HostQuery as Q, HostText, PluginLifeKind,
    PluginLifecycleHost, ReadMode, RoAction as R,
};

/// Target slot name recorded on a dormant `slots` contribution entry.
fn slot_at(e: &Entry) -> Option<&str> {
    e.spec.get("at").and_then(Value::as_str)
}

/// Whether a recorded slot entry with target `at` renders on `Route::Session { id: session }`
/// (excluding `session.panel.new*`, which are gated separately by `empty_side` / `shows_launchers`).
fn session_slot_at_shown(host: &dyn PluginLifecycleHost, session: &str, at: Option<&str>) -> bool {
    match at {
        Some("home.main" | "new-session.composer.after" | "session.panel.new" | "session.panel.new.list") => {
            false
        }
        Some("session.panel.end") => host.query(Q::AnyPaneOpen(session)),
        // `session.header`, `session.location.menu`, `session.message.footer`,
        // `session.message.menu`, or any unknown future slot target.
        _ => true,
    }
}

/// Whether a single recorded slot entry `e` renders on `host`'s current window, Settings, and route
/// state (`session.panel.new*` are gated separately by `empty_side` / `shows_launchers`).
fn slot_entry_shown(host: &dyn PluginLifecycleHost, e: &Entry) -> bool {
    let at = slot_at(e);
    match at {
        Some("window.top" | "window.bottom" | "window.left" | "window.right" | "window.overlay" | "titlebar.end") => return true,
        Some("sidebar.section" | "sidebar.header" | "sidebar.footer") => {
            return !host.query(Q::WindowIsSettings);
        }
        _ => {}
    }
    if host.query(Q::SettingsOpen) {
        return false;
    }
    match host.route(ReadMode::Untracked) {
        ActiveRoute::Other => at == Some("home.main"),
        ActiveRoute::Draft => matches!(at, Some("new-session.composer.after" | "composer.before" | "composer.toolbar")),
        ActiveRoute::Session { id: session, .. } => session_slot_at_shown(host, session, at),
    }
}

/// Whether plugin `id`'s cached dormant `record` contributes any slot rendered right now
/// (excluding `debug`, whose `window.bottom` bar is gated explicitly by [`debug_bar_shown`]).
pub(super) fn record_slot_shown(host: &dyn PluginLifecycleHost, id: &str, record: &Record) -> bool {
    if id == "debug" {
        return false;
    }
    record.window.get("slots").is_some_and(|es| es.iter().any(|e| slot_entry_shown(host, e)))
}

/// Whether plugin `id`'s cached dormant `record` contributes any slot rendered when routing to or
/// pre-warming `session` (ignoring the active route, which may still be `Home` or another session).
pub(super) fn record_slot_shown_for_session(
    host: &dyn PluginLifecycleHost,
    id: &str,
    session: &str,
    record: &Record,
) -> bool {
    if id == "debug" {
        return false;
    }
    record.window.get("slots").is_some_and(|es| {
        es.iter().any(|e| match slot_at(e) {
            Some("window.top" | "window.bottom" | "window.left" | "window.right" | "window.overlay" | "titlebar.end") => true,
            Some("sidebar.section" | "sidebar.header" | "sidebar.footer") => !host.query(Q::WindowIsSettings),
            at => session_slot_at_shown(host, session, at),
        })
    })
}

/// Dormant bundled plugins whose cached slot record matches `host`'s current route/window state
/// (used after Stage B settles deferred built-ins on launches where stores were not ready before
/// Frame 0).
pub(super) fn dormant_route_slots(host: &dyn PluginLifecycleHost) -> Vec<String> {
    let mut out = Vec::new();
    host.visit_asleep_untracked(&mut |id, rec| {
        if record_slot_shown(host, id, rec) {
            out.push(id.to_owned());
        }
    });
    out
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
pub(super) fn shown_panel_tabs<'a>(
    host: &'a dyn PluginLifecycleHost,
    session: &str,
) -> Vec<(&'a str, &'a str)> {
    host.shown_panel_tabs(session)
}

/// Whether `record`'s recorded `file_viewers` match any open `file://<path>` tab instance.
/// Returns `true` conservatively when a viewer entry lacks a plain non-empty `extensions` list
/// and at least one file path tab is open.
pub(super) fn needs_file_viewer(record: &Record, file_instances: &[&str]) -> bool {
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
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        else {
            return true;
        };
        for ext_val in exts {
            let Some(wanted) = ext_val.as_str().map(|s| s.trim_start_matches('.')).filter(|s| !s.is_empty()) else {
                return true;
            };
            if paths.iter().any(|path| {
                Path::new(path)
                    .extension()
                    .and_then(OsStr::to_str)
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
pub(super) fn migrate_pairing_keep_screen_active(host: &dyn PluginLifecycleHost, id: &str) {
    if id == "pairing"
        && host.query(Q::KeepScreenActive)
        && !host.query(Q::StoreHasKey { plugin: "pairing", ns: "plugin.pairing", key: "keepScreenActive" })
    {
        host.run_ro(R::SetStore { ns: "plugin.pairing", key: "keepScreenActive", json: "true" });
    }
}

/// Whether Pairing should boot its `app_half` to hold `Power.KeepAwake` from launch.
fn pairing_keep_screen_active(host: &dyn PluginLifecycleHost) -> bool {
    if !host.query(Q::StoreAnswersFor("pairing")) {
        return false;
    }
    if let Some(v) = host.store_text("pairing", "plugin.pairing", "keepScreenActive") {
        return matches!(&*v, "true" | "\"true\"");
    }
    host.query(Q::KeepScreenActive)
}

/// First-screen boot split for bundled plugins: full window-half boots plus remembered
/// `ServerSource` plugins and keep-awake `pairing` that boot `app_half`-only with their
/// already-resolved dormant records.
pub(super) struct Plan {
    pub full: Vec<&'static str>,
    pub app_only: Vec<(&'static str, Record)>,
}

/// Returns the cached dormant `Record` when a remembered `ServerSource` plugin or `pairing`
/// (with Keep Screen Active enabled) should boot `app_half`-only, leaving its `window_half`
/// dormant until Settings, a non-`Ready` tab cover, or an action needs it. First-ever launches
/// (no cached record) and `--plugins-eager` return `None` so contributions are recorded first.
fn app_half_only_record<'a>(
    host: &'a dyn PluginLifecycleHost,
    found: &Found,
) -> Option<&'a Record> {
    if host.query(Q::PluginsEagerFlag)
        || found.tier != Tier::Bundled
        || found.manifest.app.is_none()
    {
        return None;
    }
    let id = found.manifest.id.as_str();
    let is_server_source =
        host.source_contributions(id).contains(&"ServerSource") && host.query(Q::ServerSourceRemembers(id));
    let is_pairing_awake = id == "pairing" && pairing_keep_screen_active(host);
    if !is_server_source && !is_pairing_awake {
        return None;
    }
    let rec = host.kept_dormant_record(id, &found.origin, found.tier)?;
    if host.query(Q::RecordMatchesActiveSettingsPage { id, record: rec }) {
        return None;
    }
    if is_server_source && host.query(Q::RouteOnNonReadyServerCover { id, record: Some(rec) }) {
        return None;
    }
    Some(rec)
}

/// Adopts the `app_only` plugins selected by [`plan`] into `Life::Dormant` without re-reading or
/// re-hashing their records, then starts only their `app_half` before frame 0.
pub(super) fn boot_app_halves(
    host: &mut dyn PluginLifecycleHost,
    mut app_only: Vec<(&'static str, Record)>,
) {
    if app_only.is_empty() {
        return;
    }
    for found in host.take_boot_later() {
        if let Some(pos) = app_only.iter().position(|(id, _)| *id == found.manifest.id) {
            let (_, rec) = app_only.swap_remove(pos);
            host.adopt_one_dormant(found, rec);
        } else {
            host.push_boot_later(found);
        }
    }
    start_dormant_app_halves(host);
}

/// Dormant bundled plugins whose `app_half` should start (remembered `ServerSource` plugins and
/// `pairing` with Keep Screen Active enabled).
pub(super) fn dormant_app_half_ids(host: &dyn PluginLifecycleHost) -> Vec<String> {
    let pairing_awake = pairing_keep_screen_active(host);
    let mut ids: Vec<String> = Vec::new();
    host.visit_plugins(&mut |id, s| {
        if s.tier != Tier::Bundled || !matches!(s.life, PluginLifeKind::Dormant) || !s.has_app_manifest {
            return;
        }
        let server_source =
            host.source_contributions(id).contains(&"ServerSource") && host.query(Q::ServerSourceRemembers(id));
        if server_source || (id == "pairing" && pairing_awake) {
            ids.push(id.to_owned());
        }
    });
    ids
}

/// Starts `app_half` (and wakes `window_half` when viewing a non-`Ready` cover server) for one
/// plugin returned by [`dormant_app_half_ids`]. Returns `true` when either half transitioned.
pub(super) fn start_dormant_app_half(host: &mut dyn PluginLifecycleHost, id: &str) -> bool {
    let started = super::lifecycle::start_app_half(host, id);
    let mut woke = false;
    if host.source_contributions(id).contains(&"ServerSource")
        && host.query(Q::RouteOnNonReadyServerCover { id, record: None })
    {
        let was_dormant = host
            .find_plugin_by(FindPlugin::Id(id))
            .and_then(|i| host.plugin_summary(i))
            .is_some_and(|s| matches!(s.life, PluginLifeKind::Dormant));
        host.run(A::WakeDormantUse(id));
        woke = was_dormant
            && host
                .find_plugin_by(FindPlugin::Id(id))
                .and_then(|i| host.plugin_summary(i))
                .is_none_or(|s| !matches!(s.life, PluginLifeKind::Dormant));
    }
    started || woke
}

/// Starts `app_half` only (leaving `window_half` dormant) for any dormant bundled `ServerSource`
/// plugin with remembered servers or `pairing` with Keep Screen Active enabled whose store values
/// are ready. Wakes `window_half` too when the active route views a non-`Ready` cover server.
pub(super) fn start_dormant_app_halves(host: &mut dyn PluginLifecycleHost) {
    for id in dormant_app_half_ids(host) {
        let _ = start_dormant_app_half(host, &id);
    }
}

/// Computes the built-in plugins `host`'s first screen needs: full window-half boots (`full`) and
/// remembered `ServerSource` plugins that boot `app_half`-only (`app_only`).
pub(super) fn plan(host: &dyn PluginLifecycleHost, builtins: &[Found]) -> Plan {
    let record = |id: &str| {
        let found = builtins.iter().find(|f| f.manifest.id == id)?;
        host.kept_dormant_record(id, &found.origin, found.tier)
    };
    let has = |id: &str, kinds: &[&str]| host.source_contributions(id).iter().any(|k| kinds.contains(k));
    let builtin_ids = host.builtin_ids();
    let mut out: Vec<&'static str> = Vec::new();
    let mut app_only: Vec<(&'static str, Record)> = Vec::new();
    let pairing_awake = pairing_keep_screen_active(host);
    for &id in &builtin_ids {
        let server_source = has(id, &["ServerSource"]) && host.query(Q::ServerSourceRemembers(id));
        let pairing = id == "pairing" && pairing_awake;
        if server_source || pairing {
            if let Some(rec) = builtins.iter().find(|f| f.manifest.id == id).and_then(|f| app_half_only_record(host, f)) {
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
            && record(id).is_none_or(|rec| record_slot_shown(host, id, rec))
        {
            out.push(id);
        }
    }
    if host.query(Q::DebugBarShown) {
        out.push("debug");
    }
    if let Some(open_plugin) = host.text(HostText::OpenDialogPlugin)
        && let Some(id) = builtin_ids.iter().copied().find(|id| *id == open_plugin)
    {
        out.push(id);
    }
    let finish = |mut full: Vec<&'static str>, mut app_only: Vec<(&'static str, Record)>| {
        full.sort_unstable();
        full.dedup();
        app_only.retain(|(id, _)| !full.contains(id));
        Plan { full, app_only }
    };
    if host.query(Q::SettingsOpen) {
        for &id in &builtin_ids {
            if has(id, &["Setting", "SettingsPage", "ServerSource"])
                && record(id).is_some_and(|rec| host.query(Q::RecordMatchesActiveSettingsPage { id, record: rec }))
            {
                out.push(id);
            }
        }
        return finish(out, app_only);
    }
    let ActiveRoute::Session { server, id: session } = host.route(ReadMode::Tracked) else {
        return finish(out, app_only);
    };
    // The saved turns on screen: reuse the already-decoded cold transcript when `server` is
    // checked out (avoiding a second zstd decode on frame 0), otherwise decode the boot packet's
    // `session_preview` row (`v2..=v6` raw or `v7` compressed) without touching global stores.
    let cold = host.query(Q::HasColdTranscript(session));
    let loaded = (cold && host.query(Q::IsActiveServer(server)))
        .then(|| host.transcript_messages_untracked(session))
        .flatten();
    let decoded = (cold && loaded.is_none())
        .then(|| host.boot_preview_bytes(server, session).and_then(|bytes| preview::decode_for_search(&bytes)))
        .flatten();
    let saved = cold.then(|| loaded.or(decoded.as_deref()));
    let draws_block = |id: &str| match (saved, host.source_code_languages(id)) {
        (None, _) => false,
        (Some(Some(messages)), Some(languages)) => {
            messages_have_code_block(messages, languages, CODE_BLOCK_SCAN_BUDGET_BYTES)
        }
        (Some(Some(messages)), None) => record(id).is_none_or(|rec| {
            host.record_code_block_languages(rec)
                .is_none_or(|languages| messages_have_code_block(messages, &languages, CODE_BLOCK_SCAN_BUDGET_BYTES))
        }),
        // Turns this can't read: it starts, as it did.
        (Some(None), _) => true,
    };
    // A link handler draws nothing: it answers when a link is opened, which starts it (`commands::open_link`).
    out.extend(builtin_ids.iter().copied().filter(|id| has(id, &["CodeBlock"]) && draws_block(id)));
    // `wasm32` seeds viewport width before `boot::setup`; on native, `Narrow` measures window width
    // during first layout, so native narrow gating takes effect right after initial measurement.
    let panes = host.session_pane_state(session);
    let mut shown_tabs = shown_panel_tabs(host, session);
    if let Some(tab) = panes.narrow_tab {
        shown_tabs.push(tab);
    }
    let with_tabs: Vec<&str> = shown_tabs.iter().map(|&(plugin, _)| plugin).collect();
    let file_instances: Vec<&str> =
        shown_tabs.iter().filter_map(|&(plugin, inst)| (plugin == "file").then_some(inst)).collect();
    let has_file_path = file_instances.iter().any(|inst| inst.starts_with("//") && inst.len() > 2);
    let empty_side = !panes.narrow && panes.side_open && !panes.has_side_tab;
    if !with_tabs.is_empty() || empty_side {
        let launcher = |id: &str| {
            has(id, &["Panel", "MenuItem", "Slot"])
                && builtins.iter().find(|f| f.manifest.id == id).is_none_or(|found| {
                    host.kept_dormant_record(id, &found.origin, found.tier).is_none_or(|rec| {
                        host.query(Q::LauncherNeeds { id, bundled: found.tier == Tier::Bundled, record: rec })
                    })
                })
        };
        // Only wake FileViewer plugins (e.g. `microsoft-office`) when a shown `file://` tab matches
        // their recorded extensions; opening another file later wakes via `surfaces::file_viewer`.
        let needs_viewer = |id: &str| {
            has_file_path
                && has(id, &["FileViewer"])
                && record(id).is_none_or(|rec| needs_file_viewer(rec, &file_instances))
        };
        out.extend(
            builtin_ids
                .iter()
                .copied()
                .filter(|id| with_tabs.contains(id) || needs_viewer(id) || (empty_side && launcher(id))),
        );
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
    let check_prose = |scanned: &mut usize, text: &ProseText| -> bool {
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
    let check_reasoning = |scanned: &mut usize, text: &ReasoningText| -> bool {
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

/// Whether the debug bar is up at launch (see [`super::lifecycle::adapter::debug_bar_shown`]).
pub(super) fn debug_bar_shown() -> bool {
    super::lifecycle::adapter::debug_bar_shown()
}
