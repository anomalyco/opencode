//! Which built-in plugins draw on this launch's first screen, decided from the boot state before
//! any of them starts: those start before the first frame, so nothing they show arrives a frame
//! late, and the rest start after it (`super::boot::first_frame`). Each plugin's contributions come from
//! its source at build time (`sources::contributions`).
//!
//! - **Every route:** a server source whose servers were listed at the last run starts its `app_half`
//!   before the first frame so live server states publish immediately, while its `window_half` stays
//!   dormant (when a cached dormant record exists) unless Settings or a non-`Ready` tab cover on
//!   frame 0 needs it; plus the debug plugin while its bar (a `window.bottom` slot) is shown.
//! - **Not before the frame on any route:** the updater's titlebar pill shows only once the
//!   updater's worker, started after the first frame, has an update ready, so it's hidden in the
//!   first frame and the second either way.
//! - **A session:** the slots in its header (the debug bar's only while it's shown, above); with a
//!   cached transcript on screen, the code block plugins whose languages its saved turns hold a
//!   block of (a link handler draws nothing: opening a link starts it); and every plugin with a
//!   tab in the session's open side or bottom pane (the tab strip shows each one's title), plus
//!   the file viewers when the Files plugin has one.
//! - **A session whose side panel is open on New tab:** the plugins with an entry there that
//!   answers a function (a row's `when`, a panel's `enabled`). An entry that is all in its
//!   plugin's record draws from it, and a plugin with no entry there doesn't start for the view.
//!   A plugin with no record of this build starts.
//! - **Not before the frame:** a composer pill. The one built-in with one (Goal) shows it once the
//!   server has answered for the session's goal, which is after the first frame however early it
//!   starts; the composer asks for it as it draws (`surfaces::pill_views`), so it starts at the
//!   next turn.
//! - **Home and a draft:** nothing else.

use opencode_kit::model::{Message, Part, preview};
use opencode_storage::Lookup;

use crate::App;
use crate::panels::SessionPane;
use crate::route::Route;

use super::sources;

/// Maximum decoded transcript bytes scanned when checking for fenced plugin code blocks;
/// exceeding this budget returns conservative `true` so huge transcripts never stall the UI thread.
pub(super) const CODE_BLOCK_SCAN_BUDGET_BYTES: usize = 2 * 1024 * 1024;

/// First-screen boot split for bundled plugins: full window-half boots plus remembered
/// `ServerSource` plugins that boot `app_half`-only with their already-resolved dormant records.
pub(super) struct Plan {
    pub full: Vec<&'static str>,
    pub app_only: Vec<(&'static str, opencode_plugin_runtime::dormant::Record)>,
}

/// Returns the cached dormant `Record` when remembered `ServerSource` plugin `found` should boot
/// `app_half`-only (leaving its `window_half` dormant until Settings › Servers, a non-`Ready` tab
/// cover, or an action needs it). First-ever launches (no cached record) and `--plugins-eager`
/// return `None` so both halves boot normally and record contributions first.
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
    if !sources::contributions(id).contains(&"ServerSource")
        || !crate::plugin_host::server_sources::remembers(id)
        || app.settings_open()
    {
        return None;
    }
    let hash = sources::files_hash(id, &found.origin, found.tier)?;
    let rec = app.plugins.dormant.kept(id, &hash)?;
    (!super::dormant_sweep::route_on_non_ready_server_cover(app, id, Some(rec))).then_some(rec)
}

/// Adopts the `app_only` server sources selected by [`plan`] into `Life::Dormant` without
/// re-reading or re-hashing their records, then starts only their `app_half` before frame 0.
pub(super) fn boot_server_app_halves(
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
    start_dormant_server_app_halves(app);
}

/// Starts `app_half` only (leaving `window_half` dormant) for any dormant bundled `ServerSource`
/// plugin with remembered servers whose store values are ready. Wakes `window_half` as well if
/// the active route currently views a non-`Ready` server whose source registers a `cover`.
pub(super) fn start_dormant_server_app_halves(app: &mut App) {
    let ids: Vec<String> = app
        .plugins
        .list
        .iter()
        .filter(|p| {
            p.tier == crate::plugin_host::Tier::Bundled
                && matches!(p.life, crate::plugin_host::Life::Dormant)
                && p.manifest.app.is_some()
                && sources::contributions(&p.manifest.id).contains(&"ServerSource")
                && crate::plugin_host::server_sources::remembers(&p.manifest.id)
        })
        .map(|p| p.manifest.id.clone())
        .collect();
    for id in ids {
        super::lifecycle::start_app_half(app, &id);
        if super::dormant_sweep::route_on_non_ready_server_cover(app, &id, None) {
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
    for id in sources::builtin_ids() {
        if has(id, &["ServerSource"]) && crate::plugin_host::server_sources::remembers(id) {
            if let Some(rec) = builtins.iter().find(|f| f.manifest.id == id).and_then(|f| app_half_only_record(app, f)) {
                app_only.push((id, rec.clone()));
            } else {
                out.push(id);
            }
        }
    }
    if debug_bar_shown() {
        out.push("debug");
    }
    if let Some(open) = &app.plugins.dialog
        && let Some(id) = sources::builtin_ids().find(|id| *id == &*open.plugin)
    {
        app_only.retain(|(p, _)| *p != id);
        out.push(id);
    }
    let Route::Session { server, id: session } = &*app.route else {
        return Plan { full: out, app_only };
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
    // The debug plugin's one slot is its bar (`window.bottom`), counted above: hidden, it draws nothing.
    // The browser plugin's slots live only on the side panel's New tab (`session.panel.new*`), counted in `empty_side` below.
    // A link handler draws nothing: it answers when a link is opened, which starts it (`commands::open_link`).
    out.extend(sources::builtin_ids().filter(|id| (*id != "debug" && *id != "browser" && has(id, &["Slot"])) || (has(id, &["CodeBlock"]) && draws_block(id))));
    let side_state = app.kernel.slots.get(&crate::panels::SIDE);
    // A subagent's page draws its root's strip (`App::panel_root`).
    let side = side_state.sessions.get(app.panel_root(session));
    let side_open = if app.settings.shared_side_panel {
        side_state.shared_open.unwrap_or(false)
    } else {
        side.is_some_and(|st| st.visibility.open())
    };
    let shown_tabs: Vec<(&str, &str)> = side
        .map(|side| {
            let tabs = &side.tab_state.tabs;
            let shown = |key: &String| match tabs.panes.get(key).copied().unwrap_or(SessionPane::Side) {
                SessionPane::Bottom => side.bottom_open,
                _ => side_open,
            };
            tabs.all.iter().filter(|k| shown(k)).filter_map(|k| crate::panels::tabs::split_panel_key(k)).collect()
        })
        .unwrap_or_default();
    let with_tabs: Vec<&str> = shown_tabs.iter().map(|&(plugin, _)| plugin).collect();
    let file_instances: Vec<&str> = shown_tabs.iter().filter_map(|&(plugin, inst)| (plugin == "file").then_some(inst)).collect();
    let has_file_path = file_instances.iter().any(|inst| inst.starts_with("//") && inst.len() > 2);
    let has_side_tab = side.is_some_and(|side| {
        side.tab_state.tabs.all.iter().any(|k| side.tab_state.tabs.panes.get(k).copied().unwrap_or(SessionPane::Side) != SessionPane::Bottom)
    });
    let empty_side = side_open && !has_side_tab;
    if !with_tabs.is_empty() || empty_side {
        let launcher = |id: &str| (has(id, &["Panel", "MenuItem"]) || id == "browser") && record(id).is_none_or(super::dormant::launcher_needs);
        // Only wake FileViewer plugins (e.g. `microsoft-office`) when a shown `file://` tab matches
        // their recorded extensions; opening another file later wakes via `surfaces::file_viewer`.
        let needs_viewer = |id: &str| {
            has_file_path
                && has(id, &["FileViewer"])
                && record(id).is_none_or(|rec| super::dormant::needs_file_viewer(rec, &file_instances))
        };
        out.extend(sources::builtin_ids().filter(|id| with_tabs.contains(id) || needs_viewer(id) || (empty_side && launcher(id))));
    }
    out.sort_unstable();
    out.dedup();
    app_only.retain(|(id, _)| !out.contains(id));
    Plan { full: out, app_only }
}

/// Whether any user, assistant, reasoning, or note text in `messages` holds an opening fence for
/// any language in `languages`. Scans newest-first up to `budget_bytes`, returning conservative
/// `true` past budget so huge transcripts never stall the UI thread.
pub(super) fn messages_have_code_block(messages: &[Message], languages: &[&str], budget_bytes: usize) -> bool {
    if languages.is_empty() {
        return false;
    }
    let mut scanned: usize = 0;
    let mut check = |text: &str| -> bool {
        if text.len() > budget_bytes.saturating_sub(scanned) {
            return true;
        }
        scanned += text.len();
        languages.iter().any(|lang| fenced(text.as_bytes(), lang))
    };
    messages.iter().rev().any(|msg| match msg {
        Message::User { text, .. } => check(text),
        Message::Assistant(a) => a.parts.iter().rev().any(|part| match part {
            Part::Text { text } | Part::Reasoning { text, .. } => check(text),
            Part::Tool(_) => false,
        }),
        Message::Note { text, step, .. } => {
            step.parts.iter().rev().any(|part| match part {
                Part::Text { text } | Part::Reasoning { text, .. } => check(text),
                Part::Tool(_) => false,
            }) || check(text)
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
