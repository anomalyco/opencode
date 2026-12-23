//! Desktop host facade for `opencode-feature-plugin-boot` (`features/plugin-boot`).
//!
//! Plugin discovery, staged startup (first screen before first frame, dormant records, and
//! one-per-turn deferred loading), plugin folder scanning, on-demand adoption, and watcher state
//! transitions live in `opencode-feature-plugin-boot` behind
//! [`opencode_feature_plugin_boot::host::PluginBootHost`]; this facade and [`adapter`] keep
//! `PLUGIN_ROOT_WATCHER` slot ownership, deferred window-thread delivery callbacks, and every
//! external `plugin_host::runtime::boot::*` path and signature unchanged.

#![forbid(unsafe_code)]

mod adapter;

#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_plugin_boot::watch_core;
use opencode_feature_plugin_boot::{core, later};
use opencode_plugin_runtime::dormant::{Record, Wait};
use opencode_plugin_runtime::sources::Found;
use rune::{KeyEvent, Tx, Waker};

pub(crate) use adapter::PLUGIN_ROOT_WATCHER;
#[cfg(target_os = "macos")]
pub(super) use adapter::start_deferred_app_half;
pub(super) use adapter::{background, save_record};
#[cfg(target_arch = "wasm32")]
pub(crate) use opencode_feature_plugin_boot::page_later::PageLater;
pub(crate) use opencode_plugin_runtime::boot::Boot;

use super::engine::ErasedCompiled;
use crate::App;

/// Compatibility shim preserving `boot::watch::estimated_bytes` for `shell/perf/breakdown`.
#[cfg(feature = "perf-monitor")]
pub(crate) mod watch {
    pub(crate) use super::adapter::watch_estimated_bytes as estimated_bytes;
}

/// Starts a single built-in plugin synchronously on `app` when not yet running (used by
/// standalone storybook stages, which construct a fresh `App` without booting every plugin).
pub fn boot_builtin(app: &mut App, id: &str) {
    core::boot_builtin(app, id);
}

/// Whether plugin boot has started and no deferred plugins remain in `boot.later()`.
pub(crate) fn all_plugins_loaded(app: &App) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.boot.is_started() && plugins.boot.later().is_empty()
}

fn sync_overrides_if_changed(app: &App, before_epoch: u64, was_ready: bool) {
    if crate::plugin_host::contrib::epoch() != before_epoch
        || (!was_ready && all_plugins_loaded(app))
    {
        crate::keymap::sync_ignored_overrides(app);
    }
}

/// Discovers and starts the plugins once the window's waker exists (`--no-plugins` skips it).
pub fn setup(app: &mut App, waker: Waker) {
    let before_epoch = crate::plugin_host::contrib::epoch();
    let was_ready = all_plugins_loaded(app);
    core::setup(app, waker);
    sync_overrides_if_changed(app, before_epoch, was_ready);
}

/// Puts queued built-ins with a matching record to sleep after the first frame (or on first key).
pub fn doze_owed(app: &mut App) {
    let before_epoch = crate::plugin_host::contrib::epoch();
    let was_ready = all_plugins_loaded(app);
    core::doze_owed(app);
    sync_overrides_if_changed(app, before_epoch, was_ready);
}

/// Starts deferred built-ins and the off-thread plugin folder scan once the first frame is up.
pub fn first_frame(app: &mut App) -> bool {
    let before_epoch = crate::plugin_host::contrib::epoch();
    let was_ready = all_plugins_loaded(app);
    let started = core::first_frame(app);
    sync_overrides_if_changed(app, before_epoch, was_ready);
    started
}

/// Ensures plugin `id` is running now when it is an eligible dormant or deferred plugin.
pub fn ensure_plugin_running(app: &mut App, id: &str) -> bool {
    later::ensure_plugin_running(app, id)
}

/// Whether any listed or non-disabled deferred plugin offers a More-drawer narrow view.
pub fn has_more_mobile_views(app: &App) -> bool {
    later::has_more_mobile_views(app)
}

/// Wakes only the top-bar narrow tab owner and any active narrow panel owner on `Route::Session`.
pub fn wake_narrow_tab_panels(app: &mut App) {
    later::wake_narrow_tab_panels(app);
}

pub(in crate::plugin_host) fn adopt_later_for_command(app: &mut App, id: &str) {
    later::adopt_later_for_command(app, id);
}

pub(in crate::plugin_host) fn adopt_later_for_key(app: &mut App, ev: &KeyEvent, tx: &Tx) {
    let before_epoch = crate::plugin_host::contrib::epoch();
    let was_ready = all_plugins_loaded(app);
    later::adopt_later_for_key(app, ev, tx);
    sync_overrides_if_changed(app, before_epoch, was_ready);
}

pub(in crate::plugin_host) fn adopt_later_for_panel_key(app: &mut App, ev: &KeyEvent, tx: &Tx) {
    let before_epoch = crate::plugin_host::contrib::epoch();
    let was_ready = all_plugins_loaded(app);
    later::adopt_later_for_panel_key(app, ev, tx);
    sync_overrides_if_changed(app, before_epoch, was_ready);
}

pub(in crate::plugin_host) fn adopt_later_for_mcp(app: &mut App, tool_name: &str) {
    later::adopt_later_for_mcp(app, tool_name);
}

pub(in crate::plugin_host) fn adopt_later_for_menu(app: &mut App, key: &str) {
    later::adopt_later_for_menu(app, key);
}

pub(in crate::plugin_host) fn adopt_later_id(app: &mut App, id: &str) -> bool {
    later::adopt_later_id(app, id)
}

pub(in crate::plugin_host) fn adopt_later_kinds(app: &mut App, kinds: &[&str]) -> bool {
    later::adopt_later_kinds(app, kinds)
}

pub(in crate::plugin_host) fn adopt_later_mobile_panels(app: &mut App) -> bool {
    later::adopt_later_mobile_panels(app)
}

pub(in crate::plugin_host) fn adopt_later_signal(app: &mut App, signal: &str) -> bool {
    later::adopt_later_signal(app, signal)
}

pub(super) fn adopt_asked_later(app: &mut App, asked: Vec<(String, Wait)>, tx: &mut Tx) -> bool {
    later::adopt_asked_later(app, asked, tx)
}

pub(super) fn adopt_later_for_session(app: &mut App, session: &str) {
    later::adopt_later_for_session(app, session);
}

pub(super) fn has_ready_asked(app: &App) -> bool {
    later::has_ready_asked(app)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn merge_fresh_dormant_records(app: &mut App) {
    later::merge_fresh_dormant_records(app);
}

#[cfg(target_arch = "wasm32")]
pub(super) fn resume_page_later(app: &App) {
    core::resume_page_later(app);
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn poll_root_watcher(app: &mut App) -> bool {
    watch_core::poll_root_watcher(app)
}

pub(super) fn adopt_one(
    app: &mut App,
    found: Found,
    record: Option<Record>,
    precompiled: Option<ErasedCompiled>,
) {
    core::adopt_one(app, found, record, precompiled);
}
