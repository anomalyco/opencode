//! Non-generic, object-safe host boundary and process-wide environment hooks for plugin source
//! discovery, local-sidecar GUI package sync/reconciliation, and the one-time plugin trust prompt.
//!
//! All window-level state reads/mutations, lifecycle/boot/sync forwarding, and kernel-slot lookups
//! pass through `&dyn PluginSourcesHost` / `&mut dyn PluginSourcesHost`, while process-wide CLI,
//! directory, logging, browser-engine, and local-sidecar server callbacks are supplied via
//! [`PluginSourcesEnv`] (resolved lazily from `adapter::sources_env()` in PR 1/2 so `feature.rs`
//! and `lib.rs` startup wiring stay untouched).

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::cell::{Cell, RefCell};
#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::client::Server;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::servers::ServerKey;
use opencode_plugin_runtime::machines::Trust;
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::sources::Found;
use opencode_plugin_runtime::sources::{Origin, Tier};
use opencode_plugin_spec::Manifest;
use rune::Tx;
#[cfg(not(target_arch = "wasm32"))]
use rune::Waker;
use rune_psychoscript::LogLevel;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::Value;

mod adapter;

pub(crate) use adapter::SIDECAR_GUI_SYNC;

/// Returns the desktop process-wide [`PluginSourcesEnv`] hooks for PR 1/2 call sites.
#[inline]
pub(in crate::plugin_host::runtime) fn env() -> PluginSourcesEnv {
    adapter::sources_env()
}

/// Per-window reconciliation watermark stored in `opencode_kernel::StateSlots` (zero fields
/// added to `struct App`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct WindowSidecarSync {
    pub(in crate::plugin_host::runtime) applied_rev: Cell<u64>,
    pub(in crate::plugin_host::runtime) applied_versions: RefCell<BTreeMap<String, u64>>,
    pub(in crate::plugin_host::runtime) window_id: Cell<u64>,
    pub(in crate::plugin_host::runtime) scope_ver: Cell<u64>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WindowSidecarSync {
    fn drop(&mut self) {
        let id = self.window_id.get();
        if id != 0 {
            super::sidecar::unregister_window(id);
        }
    }
}

/// Zero-sized per-window reconciliation watermark stub on `wasm32`.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub(crate) struct WindowSidecarSync;

/// Window-thread completion callback invoked after a durable trust-grant record commit finishes.
pub(in crate::plugin_host::runtime) type TrustSaveCallback =
    Box<dyn FnOnce(&mut dyn PluginSourcesHost, &mut Tx, Result<(), String>) + Send>;

/// Borrowed snapshot of the first plugin awaiting a one-time trust decision in this window.
pub(in crate::plugin_host::runtime) struct TrustPrompt<'a> {
    pub(in crate::plugin_host::runtime) manifest: &'a Manifest,
    pub(in crate::plugin_host::runtime) origin: &'a Origin,
    pub(in crate::plugin_host::runtime) tier: Tier,
    pub(in crate::plugin_host::runtime) provenance: Option<String>,
}

/// Classification of an existing `Tier::Package` entry when deciding whether a coordinator
/// snapshot replacement can skip cross-window teardown.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::plugin_host::runtime) enum PackageReplaceState {
    /// `Life::AwaitingTrust | Life::Disabled` and `Trust::Unknown | Trust::Deferred`.
    IdleUnapproved,
    /// Currently running and allowed by its `Trust` state (eligible for in-place hot reload).
    RunningTrusted,
}

/// Per-window reconciliation action for an existing `Tier::Package` whose coordinator version
/// moved and whose new snapshot has no read or resolution error.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::plugin_host::runtime) enum PackageUpdateKind {
    /// Same valid files while awaiting trust, deferred, or disabled: update metadata in place.
    IdleOptionsOnly,
    /// Same valid files while running and trusted: update metadata and reload in place.
    HotReloadSameDigest,
    /// Remove any local copy and adopt the new snapshot cleanly.
    Swap,
}

/// Process-wide CLI, directory, logging, browser-engine, and local-sidecar callbacks used by
/// plugin sources and sidecar discovery.
///
/// Every field is a plain `fn` pointer (`Copy + Send + Sync + 'static`). The local-sidecar server
/// runtime callbacks (`sidecar_stamp`, `is_local_sidecar`, `own_server`) read UI-thread-local
/// server state and must only be invoked on the UI thread; the remaining hooks are safe to pass
/// into background worker tasks and directory-watcher wakers.
#[derive(Clone, Copy)]
pub(in crate::plugin_host::runtime) struct PluginSourcesEnv {
    /// Appends a diagnostic line to the plugin console.
    pub(in crate::plugin_host::runtime) console_push: fn(&str, LogLevel, &str),
    /// Returns whether CLI flag `name` (for example `"--no-plugins"`) is present.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) flag: fn(&str) -> bool,
    /// Returns the value following CLI option `name` (for example `"--plugin-dir"`), if present.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) arg: fn(&str) -> Option<String>,
    /// Returns the app's config directory (parent of `plugins-override/`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) config_dir: fn() -> Option<PathBuf>,
    /// Returns the app's data directory (parent of `plugins/`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) data_dir: fn() -> Option<PathBuf>,
    /// Returns the user's home directory path (empty if unavailable).
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) home_dir: fn() -> String,
    /// Whether the native browser engine is compiled and configured for this build.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) browser_engine_configured: fn() -> bool,
    /// Whether `id` matches any built-in plugin carried by this binary.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) is_builtin_id: fn(&str) -> bool,
    /// Wakes all live application windows (safe to call from background threads).
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) wake_all_windows: fn(),
    /// Clears cached local `opencode.json` plugin options after a sidecar snapshot swap.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) invalidate_local_options: fn(),
    /// Monotonic generation counter for the local sidecar process or connection (UI thread only).
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) sidecar_stamp: fn() -> u64,
    /// Whether `server` refers to the app-owned local sidecar (UI thread only).
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) is_local_sidecar: fn(&ServerKey) -> bool,
    /// Whether this process manages its own local background service.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) is_managed_sidecar: fn() -> bool,
    /// Returns a handle to the app's own local sidecar client, if running (UI thread only).
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::plugin_host::runtime) own_server: fn() -> Option<Server>,
}

/// Non-generic, object-safe per-window host boundary for plugin source sync and trust prompts.
pub(in crate::plugin_host::runtime) trait PluginSourcesHost {
    // ── Shared trust prompt & state transitions ───────────────────────────

    /// Returns the tracked index of the plugin with manifest `id`, if loaded in this window.
    fn find_plugin(&self, id: &str) -> Option<usize>;

    /// Returns the tracked manifest `id` of plugin `index`.
    fn plugin_id(&self, index: usize) -> &str;

    /// Effective interface zoom multiplier for sizing the trust modal.
    fn effective_zoom(&self) -> f32;

    /// The plugin whose prompt shows now: the first waiting one the user hasn't put off.
    fn pending_trust_prompt(&self) -> Option<TrustPrompt<'_>>;

    /// Removes and returns plugin `index`'s `Trust` state, leaving `Trust::NotNeeded` in place.
    fn take_trust(&mut self, index: usize) -> Trust;

    /// Stores `trust` back onto plugin `index`.
    fn set_trust(&mut self, index: usize, trust: Trust);

    /// Broadcasts a user deferral (`"Not now"`) of plugin `index` (`id`, `hash`) to sibling
    /// live windows.
    fn broadcast_trust_deferred(&self, index: usize, id: &str, hash: String);

    /// Clears `id` from `disabled`, inserts `hash` into `trusted`, durably writes its plugin
    /// record, and invokes `on_saved` on this window's thread with the commit result.
    fn save_trust_grant(&mut self, id: &str, hash: String, on_saved: TrustSaveCallback);

    /// Removes `id` from the window's in-memory `trusted` map (caller persists the record).
    fn forget_trust(&mut self, id: &str);

    /// Broadcasts a `Granted` or `GrantedThisRun` state for plugin `index` (`id`) to sibling
    /// live windows; returns `true` when this window should proceed to load immediately.
    fn broadcast_trust_granted(&self, index: usize, id: &str) -> bool;

    /// Drives plugin `index`'s lifecycle machine with `LifeEvent::Load`.
    fn drive_load(&mut self, index: usize);

    // ── Native local-sidecar GUI package discovery & reconciliation ───────

    /// Whether this window is connected to a live server (not a fixture or demo).
    #[cfg(not(target_arch = "wasm32"))]
    fn is_live(&self) -> bool;

    /// True once this window has finished higher-priority folder scanning (`Dev`, `Override`,
    /// `User`), drained higher-priority deferred boot entries, and loaded persisted plugin records.
    #[cfg(not(target_arch = "wasm32"))]
    fn window_ready_for_packages(&self) -> bool;

    /// Returns an untracked O(1) version digest covering this window's routed session/draft,
    /// checkout, and busy-tab state so [`Self::local_project_dirs`] is skipped in steady state.
    #[cfg(not(target_arch = "wasm32"))]
    fn project_scope_version(&self) -> u64;

    /// Returns sorted, deduplicated absolute local-sidecar directories that are actively needed
    /// by this window (the routed session or draft, plus actively busy tabs — never every used
    /// project or idle background tab, which would boot cold server locations and their stdio MCP
    /// servers), excluding `home_dir`.
    #[cfg(not(target_arch = "wasm32"))]
    fn local_project_dirs(&self, home_dir: &str) -> Vec<String>;

    /// Untracked lookup of this window's [`WindowSidecarSync`] slot, if registered.
    #[cfg(not(target_arch = "wasm32"))]
    fn try_sidecar_sync_untracked(&self) -> Option<&WindowSidecarSync>;

    /// Untracked borrow of this window's registered [`WindowSidecarSync`] slot.
    #[cfg(not(target_arch = "wasm32"))]
    fn sidecar_sync_untracked(&self) -> &WindowSidecarSync;

    /// Tracked clone of this window's plugin waker.
    #[cfg(not(target_arch = "wasm32"))]
    fn waker(&self) -> Option<Waker>;

    /// Invokes this window's plugin waker without subscribing reactive tracking.
    #[cfg(not(target_arch = "wasm32"))]
    fn wake_untracked(&self);

    /// Marks plugin poll state dirty for the next tick.
    #[cfg(not(target_arch = "wasm32"))]
    fn mark_poll_dirty(&self);

    /// Marks `self.plugins` dirty after sidecar reconciliation modified plugin state.
    #[cfg(not(target_arch = "wasm32"))]
    fn touch_plugins(&self);

    /// Whether the shared process-wide app half for `id` currently belongs to `Tier::Package`.
    #[cfg(not(target_arch = "wasm32"))]
    fn app_half_is_package(&self, id: &str) -> bool;

    /// Tracked classification of `id` when checking if a snapshot replacement can skip
    /// cross-window teardown.
    #[cfg(not(target_arch = "wasm32"))]
    fn package_replace_state(&self, id: &str) -> Option<PackageReplaceState>;

    /// Removes any local `Tier::Package` entry for `id` in this window; returns `true` if one
    /// was present.
    #[cfg(not(target_arch = "wasm32"))]
    fn remove_package_plugin(&mut self, id: &str) -> bool;

    /// Broadcasts a coordinated package-only teardown barrier across live windows.
    #[cfg(not(target_arch = "wasm32"))]
    fn broadcast_package_teardown(
        &self,
        id: &str,
        forget_server_sources: bool,
        had_package_window: bool,
    );

    /// Whether a cross-window teardown barrier is still pending for package `id`.
    #[cfg(not(target_arch = "wasm32"))]
    fn has_pending_package_teardown(&self, id: &str) -> bool;

    /// Visits the manifest id of every `Tier::Package` plugin currently listed in this window
    /// (tracked read).
    #[cfg(not(target_arch = "wasm32"))]
    fn visit_package_ids(&self, f: &mut dyn FnMut(&str));

    /// Tracked lookup returning `(index, tier)` for manifest `id`, if present.
    #[cfg(not(target_arch = "wasm32"))]
    fn find_plugin_tier(&self, id: &str) -> Option<(usize, Tier)>;

    /// Classifies how to update existing `Tier::Package` `index` against a valid snapshot.
    #[cfg(not(target_arch = "wasm32"))]
    fn classify_package_update(
        &self,
        index: usize,
        origin_dir: Option<&Path>,
        expected_hash: &str,
    ) -> PackageUpdateKind;

    /// Updates plugin `index`'s shared `Half` provenance and options in place.
    #[cfg(not(target_arch = "wasm32"))]
    fn update_package_meta(&self, index: usize, provenance: String, options: Arc<Value>);

    /// Triggers an async same-digest in-place reload for running `Tier::Package` `index`.
    #[cfg(not(target_arch = "wasm32"))]
    fn reload_package_same_digest(&mut self, index: usize, expected_hash: String, target_ver: u64);

    /// Adopts a newly discovered or swapped `Tier::Package` `Found` snapshot into this window.
    #[cfg(not(target_arch = "wasm32"))]
    fn adopt_package(&mut self, found: Found);
}

const fn assert_env_traits<T: Copy + Send + Sync + 'static>() {}
const _: () = assert_env_traits::<PluginSourcesEnv>();
const _: Option<&dyn PluginSourcesHost> = None;
