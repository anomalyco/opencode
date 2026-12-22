//! Window lifecycle core for OpenCode (Rune), decoupled behind [`host::WindowsHost`] and
//! [`host::WindowsEnv`].
//!
//! - [`host`]: object-safe [`host::WindowsHost`] boundary, pure-data DTOs, and `OnceLock`-registered
//!   [`host::WindowsStorage`] / [`host::WindowsEnv`] callback tables.
//! - [`registry`]: process-wide `App`-free open/opening window registry, `PreReg` state machine,
//!   focus ordering, `Kind`, `SETTINGS_WINDOW_ID`, `fnv1a_64`, `view_scale`, and `connect`.
//! - [`store_impl`]: persistent window ids, `wasm32` per-tab isolation, orphan adoption, row saves,
//!   and frame/layout/appearance persistence (with `wasm32`-only `legacy_web` migration behind
//!   [`legacy_bridge`]).
//! - [`placement`] (native): `Placement` and `PlacementSave` state machines, logical-to-physical
//!   conversion, display fitting, and Wayland scale helpers.
//! - [`persistence`]: `QuitSave` state machine, debounced placement saving, and close/quit flush.
//! - [`reopen_impl`]: `rune.closedWindows` archive, orphan sweep, expiry, and async restore (no-op
//!   stubs on `wasm32`).
//! - [`persist_poll_impl`]: `PersistDefer` state machine and deferred `windows.persist` poll/flush.
//! - [`close`]: `CloseKey` / `CloseWindow` policy, last-window hide/defer orchestration, and
//!   `close_all_windows` / `reveal`.
//! - [`shown`]: cross-window shown-session and active-server queries.
//! - [`taskbar`] (native): pure `Summary` and `Taskbar` badge/progress/flash state machine.
//!
//! Desktop-only shell wiring (`mod.rs`, `adapter`, `life.rs`, `open.rs`, `peer`, `settings_sync.rs`,
//! `tear.rs`, `tear_stories.rs`, and `tray.rs`) remains in `apps/desktop/src/workspace/windows/`.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use opencode_runtime::window::life;

pub mod close;
pub mod host;
#[cfg(target_arch = "wasm32")]
pub mod legacy_web;
#[path = "persist_poll.rs"]
pub mod persist_poll_impl;
pub mod persistence;
#[cfg(not(target_arch = "wasm32"))]
pub mod placement;
pub mod registry;
#[path = "reopen.rs"]
pub mod reopen_impl;
pub mod shown;
#[path = "store.rs"]
pub mod store_impl;
#[cfg(not(target_arch = "wasm32"))]
pub mod taskbar;

/// Lightweight `wasm32` hook table and deferral state for one-time `v2.5.1` legacy browser-window
/// migration (`opencode.window.browser.dat` -> `opencode.window.browser.<hash>.dat`).
///
/// Keeps `store_impl` free of static edges into [`legacy_web`] so split `wasm32` builds only fetch
/// the migration body when an unmigrated `v2.5.1` profile actually exists, while unsplit `wasm32`
/// installs [`legacy_web::install`] eagerly before Frame 0 for synchronous migration.
#[cfg(target_arch = "wasm32")]
pub mod legacy_bridge {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use serde_json::Value;

    use super::{host, store_impl};

    const SETTINGS_NS: &str = "opencode.settings";
    const LEGACY_WINDOW_ID: &str = "browser";

    #[derive(Clone, Copy)]
    pub(super) struct LegacyWebHooks {
        pub(super) maybe_migrate: fn(&str, &str, u64) -> bool,
        pub(super) rows_have_protected_data: fn(&BTreeMap<String, Arc<str>>) -> bool,
        pub(super) copy_missing_window_rows: fn(&str, &BTreeMap<String, Arc<str>>, BTreeMap<String, Arc<str>>),
    }

    pub(super) struct PendingLegacy {
        pub(super) base_id: String,
        pub(super) canonical: String,
        pub(super) hash: u64,
        pub(super) ss_key: String,
        pub(super) live_key: String,
        pub(super) instance_id: String,
        pub(super) chosen_id: String,
        pub(super) was_existing: bool,
        pub(super) seed_source: Option<String>,
    }

    thread_local! {
        static HOOKS: Cell<Option<LegacyWebHooks>> = const { Cell::new(None) };
        static PENDING: Cell<bool> = const { Cell::new(false) };
        static PENDING_JOB: RefCell<Option<PendingLegacy>> = const { RefCell::new(None) };
        static PENDING_RELOAD_HASH: Cell<Option<u64>> = const { Cell::new(None) };
    }

    pub(super) fn install(hooks: LegacyWebHooks) {
        HOOKS.with(|slot| slot.set(Some(hooks)));
    }

    /// Whether a deferred `v2.5.1` migration (or its post-migration reload teardown) is active and
    /// `opencode.window.*` writes must be suppressed so an empty Frame-0 window cannot overwrite
    /// unmigrated or freshly migrated rows.
    #[inline]
    pub fn is_pending() -> bool {
        PENDING.with(Cell::get)
    }

    pub(super) fn rows_have_items(rows: &BTreeMap<String, Arc<str>>, key: &str) -> bool {
        rows.get(key).and_then(|raw| store_impl::count_json_array(raw)).is_some_and(|n| n > 0)
    }

    /// Runs migration synchronously when hooks are installed; otherwise checks for unmigrated
    /// `v2.5.1` rows (marking already-empty or already-populated servers migrated immediately) and
    /// sets the pending suppression flag only when legacy data actually requires loading the body.
    pub(super) fn try_migrate(base_id: &str, canonical_server: &str, hash: u64) -> (Option<LegacyWebHooks>, bool, bool) {
        if let Some(hooks) = HOOKS.with(Cell::get) {
            return (Some(hooks), (hooks.maybe_migrate)(base_id, canonical_server, hash), false);
        }
        if host::storage_in_memory() {
            return (None, false, false);
        }
        let marker = format!("browserLegacyMigrated.{hash:016x}");
        if host::storage_text_fresh(SETTINGS_NS, &marker)
            .is_some_and(|v| !matches!(v.trim(), "" | "false" | "null"))
        {
            return (None, false, false);
        }
        if rows_have_items(&host::storage_window_rows(base_id), "tabs") {
            host::storage_set_json(SETTINGS_NS, &marker, &Value::Bool(true));
            return (None, false, false);
        }
        let legacy = host::storage_window_rows(LEGACY_WINDOW_ID);
        if !rows_have_items(&legacy, "tabs") && !rows_have_items(&legacy, "tabs.closed") {
            host::storage_set_json(SETTINGS_NS, &marker, &Value::Bool(true));
            return (None, false, false);
        }
        PENDING.with(|pending| pending.set(true));
        (None, false, true)
    }

    pub(super) fn set_pending(job: PendingLegacy) {
        PENDING_JOB.with(|slot| *slot.borrow_mut() = Some(job));
    }

    /// Completes a deferred migration after the split chunk load settles. Returns `true` when the
    /// caller should flush storage and reload the page so the window boots from the migrated rows
    /// (keeping [`is_pending`] `true` until [`clear_pending`] or unload so `on_quit` cannot clobber
    /// them). On failure or `false`, leaves [`is_pending`] cleared so the app fails open cleanly.
    pub fn finish(loaded: bool) -> bool {
        let Some(job) = PENDING_JOB.with(|slot| slot.borrow_mut().take()) else {
            clear_pending();
            return false;
        };
        let Some(hooks) = loaded.then(|| HOOKS.with(Cell::get)).flatten() else {
            clear_pending();
            return false;
        };
        let live = store_impl::read_live_tabs(&job.live_key, js_sys::Date::now() as i64);
        if live.get(&job.base_id).is_some_and(|claim| claim.owner != job.instance_id) {
            clear_pending();
            return false;
        }
        PENDING.with(|pending| pending.set(false));
        let migrated = (hooks.maybe_migrate)(&job.base_id, &job.canonical, job.hash);
        let mut needs_reload = migrated;
        if job.chosen_id != job.base_id {
            if job.was_existing {
                if migrated {
                    let existing = host::storage_window_rows(&job.chosen_id);
                    if !rows_have_items(&existing, "tabs") {
                        if !(hooks.rows_have_protected_data)(&existing) {
                            store_impl::js_storage_set("sessionStorage", &job.ss_key, &job.base_id);
                        } else {
                            (hooks.copy_missing_window_rows)(
                                &job.chosen_id,
                                &existing,
                                host::storage_window_rows(&job.base_id),
                            );
                        }
                    }
                }
            } else {
                let mut seed = job.seed_source.as_deref().map(host::storage_window_rows).unwrap_or_default();
                if migrated && job.seed_source.as_deref() != Some(job.base_id.as_str()) && !rows_have_items(&seed, "tabs") {
                    seed = host::storage_window_rows(&job.base_id);
                }
                if !seed.is_empty() {
                    store_impl::copy_window_rows(&job.chosen_id, seed);
                    let last_key = format!("browserLastWindow.{:016x}", job.hash);
                    host::storage_set_json(SETTINGS_NS, &last_key, &Value::String(job.chosen_id));
                    needs_reload = true;
                }
            }
        }
        if needs_reload {
            PENDING.with(|pending| pending.set(true));
            PENDING_RELOAD_HASH.with(|slot| slot.set(Some(job.hash)));
        }
        needs_reload
    }

    /// Claims a one-shot per-tab `sessionStorage` reload guard so a storage-quota failure that
    /// prevents persisting `browserLegacyMigrated.<hash>` can never trigger a reload loop.
    pub fn claim_reload() -> bool {
        let Some(hash) = PENDING_RELOAD_HASH.with(Cell::take) else { return false };
        let key = format!("opencode.legacy_reload.{hash:016x}");
        if store_impl::js_storage_get("sessionStorage", &key).is_some() {
            return false;
        }
        store_impl::js_storage_set("sessionStorage", &key, "1");
        store_impl::js_storage_get("sessionStorage", &key).as_deref() == Some("1")
    }

    /// Re-enables `opencode.window.*` writes when no reload is performed.
    pub fn clear_pending() {
        PENDING.with(|pending| pending.set(false));
        PENDING_RELOAD_HASH.with(|slot| slot.set(None));
    }
}
