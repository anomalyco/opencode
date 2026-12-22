//! Lazy `wasm32` loader for externalized built-in plugin `.psbcpack` bytecode bundles,
//! hash-verified pre-baked English dormant records, per-plugin cold-wake action replay,
//! reload preparation, and in-flight server-event buffering.

mod fetch;
mod pending;

use std::collections::BTreeMap;
use std::sync::Arc;

use opencode_plugin_runtime::dormant::{Record, parse_records};
use opencode_plugin_spec::Manifest;
use rune::Tx;

use crate::App;
use opencode_plugin_runtime::hot;
use crate::plugin_host::{Life, LifeEvent, Origin, bump, drive, stores};

pub(super) use self::fetch::{
    ensure_loaded, get_loaded, in_flight_count, is_loading, is_unloaded, needs_pack, prefetch,
};
#[cfg(feature = "perf-monitor")]
pub(super) use self::fetch::estimated_bytes;
pub(crate) use self::fetch::has_pack;
pub(crate) use self::pending::{
    PendingQueues, buffer_loading_event, cancel_loading, command_owner_before_wake,
    extend_loading_commands, listens_loading, loading_command_chord, mcp_owner_before_wake,
    menu_owner_before_wake,
    queue_callback_if_loading, queue_command_if_loading, queue_link_if_loading,
    queue_mcp_if_loading, queue_menu_item_if_loading,
};

/// Maximum accepted `.psbcpack` payload size (4 MiB). Matches `apps/desktop/web_plugins.rs`.
pub(super) const MAX_PACK_BYTES: u32 = 4 * 1024 * 1024;
/// Maximum module entries accepted from one `.psbcpack` archive. Matches `apps/desktop/web_plugins.rs`.
pub(super) const MAX_PACK_MODULES: usize = 1024;

/// Pre-baked English `dormant::Record`s captured from the real `opencode-web` build for all
/// bundled web plugins. Entries are accepted only when `locale == "en"` and `record.hash` matches
/// `sources::embedded_hash(id)`; stale entries fall back to `PageLater` recording automatically.
const PREBAKED_EN: &str = include_str!("../../../../assets/web-plugin-records-en.json");

/// Shared parsed `.psbc` module entries `(rel_path, psbc_bytes)` for one built-in web plugin.
pub(super) type PackModules = Arc<[(Box<str>, Box<[u8]>)]>;

/// Seeds missing or stale bundled plugin entries from [`PREBAKED_EN`] when the active UI locale is
/// English and each entry's hash matches the compiled build's `HASHES` table. Returns `found`
/// without parsing [`PREBAKED_EN`] when every embedded built-in already matches. Leaves `found`
/// `None` if no stored records existed and nothing matched.
pub(super) fn seed_prebaked(
    mut found: Option<BTreeMap<String, Record>>,
) -> Option<BTreeMap<String, Record>> {
    if opencode_i18n::locale().id() != "en"
        || found.as_ref().is_some_and(all_prebaked_current)
    {
        return found;
    }
    let prebaked = parse_records(PREBAKED_EN);
    if prebaked.is_empty() {
        return found;
    }
    for (id, rec) in prebaked {
        if rec.locale != "en" || super::sources::embedded_hash(&id) != Some(rec.hash.as_str()) {
            continue;
        }
        let needs_seed = found
            .as_ref()
            .and_then(|map| map.get(&id))
            .is_none_or(|cur| cur.hash != rec.hash || cur.locale != "en");
        if needs_seed {
            found.get_or_insert_with(BTreeMap::new).insert(id, rec);
        }
    }
    found
}

/// Returns `true` when `map` already holds a matching English record for every embedded `wasm32`
/// built-in, letting warm launches skip parsing [`PREBAKED_EN`] with zero heap allocations.
fn all_prebaked_current(map: &BTreeMap<String, Record>) -> bool {
    super::sources::builtin_ids().all(|id| {
        let Some(embedded) = super::sources::embedded_hash(id) else {
            return true;
        };
        map.get(id)
            .is_some_and(|cur| cur.locale == "en" && cur.hash.as_str() == embedded)
    })
}

/// Starts a fresh async activation generation for `id`, failing any abandoned pending actions from
/// an earlier load attempt and registering `id`'s recorded event prefixes so matching server
/// events are buffered while `id` stays in `Life::Loading`.
pub(super) fn begin_load(app: &mut App, id: &str) -> u64 {
    let prefixes: Vec<String> = app
        .plugins
        .dormant
        .records
        .get(id)
        .map(|rec| rec.events.clone())
        .filter(|evs| !evs.is_empty())
        .unwrap_or_else(|| {
            if id == "goal" {
                vec!["rpc.opencode.goal.changed".to_owned()]
            } else {
                Vec::new()
            }
        });
    let commands = app
        .plugins
        .dormant
        .records
        .get(id)
        .and_then(|rec| rec.window.get("commands"))
        .map(|entries| pending::loading_commands_from_record(entries))
        .unwrap_or_default();
    let (activation_gen, abandoned) = app.plugins.pending_wakes.begin(id, prefixes, commands);
    pending::cancel_actions(app, abandoned, "plugin load superseded");
    activation_gen
}

/// Prepares a [`hot::Prepared`] reload bundle for a running externalized web built-in using its
/// already-loaded `.psbcpack` modules instead of the empty embedded slice.
pub(super) fn prepare_reload(origin: &Origin, manifest: &Manifest) -> Result<hot::Prepared, String> {
    let Some(pack) = get_loaded(&manifest.id) else {
        return Err(format!("plugin `{}` bytecode pack is not loaded", manifest.id));
    };
    let files = origin.files();
    let folder = manifest.id.clone();
    let entry = manifest.entry.clone();
    let catalogs = origin.own_catalogs();
    hot::prepare_files(files, Some(manifest.clone()), catalogs, |_| {
        origin.own_scripts_with_psbc(&folder, &entry, &pack)
    })
}

/// Transitions `Life::Loading` plugin `i` into `Life::Errored` when its `.psbcpack` or
/// `psychoscript` chunk load fails (without constructing an empty VM in `main.wasm`).
fn fail_pack_load(app: &mut App, i: usize, err: String, notify: bool) {
    let event = LifeEvent::StartFailed(None, err);
    if notify {
        drive(app, i, event);
    } else {
        super::lifecycle::drive_quiet(app, i, event);
    }
}

/// Re-checks every `Life::Loading` plugin once the lazy `psychoscript` Wasm chunk finishes loading.
pub(super) fn on_engine_ready(app: &mut App, tx: &mut Tx) {
    let loading: Vec<(String, u64)> = app
        .plugins
        .list
        .iter()
        .filter(|p| matches!(p.life, Life::Loading))
        .filter_map(|p| {
            app.plugins
                .pending_wakes
                .generation_of(&p.manifest.id)
                .map(|g| (p.manifest.id.clone(), g))
        })
        .collect();
    for (id, activation_gen) in loading {
        on_async_ready(app, &id, activation_gen, None, tx);
    }
}

/// Handles permanent failure (or staleness) of the lazy `psychoscript` Wasm chunk: replies to
/// queued MCP calls, restores queued slash inputs, clears pending background wake asks, restores
/// each `Life::Loading` bundled plugin back to `Life::Dormant` with its recorded contributions
/// when available (so original entry points remain visible and retryable on explicit use), and
/// surfaces one concise status toast when the load included an explicit user request (even when
/// zero plugins were loading, such as a deferred Plugin Inspector open).
pub(super) fn on_engine_failed(app: &mut App, err: &str, stale: bool, show_toast: bool, tx: &mut Tx) {
    app.plugins.dormant.asked.borrow_mut().clear();
    let loading: Vec<String> = app
        .plugins
        .list
        .iter()
        .filter(|p| matches!(p.life, Life::Loading))
        .map(|p| p.manifest.id.clone())
        .collect();
    let reason = format!("plugin failed to load: {err}");
    for id in &loading {
        cancel_loading(app, id, &reason);
        let Some(i) = app.plugins.find(id).filter(|&i| matches!(app.plugins.list[i].life, Life::Loading)) else {
            continue;
        };
        let record = {
            let p = &app.plugins.list[i];
            (p.tier == crate::plugin_host::Tier::Bundled)
                .then(|| super::sources::files_hash(id, &p.origin, p.tier))
                .flatten()
                .and_then(|hash| app.plugins.dormant.kept(id, &hash).cloned())
        };
        if let Some(record) = record {
            crate::plugin_host::console::push(id, rune_psychoscript::LogLevel::Error, err);
            app.plugins.clear_model_badges(id, None);
            super::dormant::doze(app, i, record, false);
        } else {
            fail_pack_load(app, i, err.to_owned(), false);
        }
    }
    if show_toast {
        if stale {
            crate::status_toast::say(app, "Update available", err);
        } else {
            crate::status_toast::fail(app, "Couldn't load plugin runtime", err);
        }
    }
    if !loading.is_empty() || show_toast {
        rune::Tracked::touch(&app.plugins);
        tx.instant();
    }
}

/// Handles completion of `stores::load`, `ensure_loaded`, or the lazy `psychoscript` engine chunk
/// for `(id, activation_gen)`, ignoring stale callbacks and starting the VM once all three are ready.
pub(super) fn on_async_ready(
    app: &mut App,
    id: &str,
    activation_gen: u64,
    pack_err: Option<String>,
    tx: &mut Tx,
) {
    if !app.plugins.pending_wakes.matches_generation(id, activation_gen) {
        return;
    }
    let Some(i) = app.plugins.find(id).filter(|&i| matches!(app.plugins.list[i].life, Life::Loading)) else {
        cancel_loading(app, id, "plugin stopped loading");
        return;
    };
    if app.plugins.is_disabled(id) || super::lifecycle::sync::has_pending_teardown(id) {
        cancel_loading(app, id, "plugin disabled");
        app.plugins.list[i].life = Life::Disabled;
        crate::plugin_host::contrib::bump();
        bump();
        super::poll_state::mark_dirty(app);
    } else if !app.plugins.list[i].trust.allows() {
        cancel_loading(app, id, "plugin requires trust");
        app.plugins.list[i].life = Life::AwaitingTrust;
        crate::plugin_host::contrib::bump();
        bump();
        super::poll_state::mark_dirty(app);
    } else if let Some(err) = pack_err {
        cancel_loading(app, id, &format!("plugin failed to load: {err}"));
        fail_pack_load(app, i, err, true);
    } else {
        let waiting_store =
            !app.plugins.list[i].manifest.stores.is_empty() && !stores::answers_for(&app.plugins.store_key(id));
        if waiting_store || needs_pack(app, i) {
            return;
        }
        let Some(engine) = super::engine::ready(app) else {
            return;
        };
        (engine.start_loaded)(app, i);
        let Some(cur) = app.plugins.find(id) else {
            cancel_loading(app, id, "plugin removed while loading");
            rune::Tracked::touch(&app.plugins);
            tx.instant();
            return;
        };
        if app.plugins.list[cur].running() {
            pending::drain_loading_events_to_catch_up(app, id);
            let actions = app.plugins.pending_wakes.take_actions_if_gen(id, activation_gen);
            if app.plugins.sleep_after_record.remove(id) && actions.is_empty() {
                super::dormant_sweep::sleep_recorded(app, id);
                super::dormant::save(app);
            } else {
                pending::replay_actions(app, id, actions, tx);
            }
            super::poll_state::mark_dirty(app);
        } else {
            cancel_loading(app, id, "plugin failed to start");
        }
    }
    rune::Tracked::touch(&app.plugins);
    tx.instant();
}