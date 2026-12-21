//! Object-safe host boundary, pure-data DTOs, and process-wide environment hooks for the window
//! registry, placement persistence, closed-window reopen archive, close policy, and taskbar state.
//!
//! All per-window lifecycle, close, reopen, and deferred-persistence operations execute through
//! `&dyn WindowsHost` / `&mut dyn WindowsHost`, while process-wide storage and shell callbacks are
//! registered once via [`configure`] so movable submodules remain free of desktop-crate paths,
//! shell state, state slots, sibling feature types, and unsafe code.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::servers::ServerKey;
#[cfg(not(target_arch = "wasm32"))]
use opencode_runtime::window::life::Life;
#[cfg(not(target_arch = "wasm32"))]
use opencode_storage::StorageOp;
#[cfg(not(target_arch = "wasm32"))]
use opencode_storage::WindowFrame;
use opencode_storage::{BootPacket, FlushReason};
use rune::Tx;
#[cfg(not(target_arch = "wasm32"))]
use rune::{Waker, WindowHandle};
use serde_json::Value;

use super::persist_poll_impl::PersistDefer;
#[cfg(not(target_arch = "wasm32"))]
use super::placement::{Placement, PlacementSave};

/// Cross-window command dispatched to a live window's `AppHandle` by the host adapter.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowCommand {
    /// Requests the target window to close.
    Close,
    /// Hides the target window from the screen (macOS Dock or Windows tray).
    Hide,
    /// Shows/opens a previously hidden window.
    Open,
    /// Promotes a torn-tab preview window's local life state to `Life::Open`.
    PromoteTorn,
    /// Delegates `close_all_windows` to the lead main window so it runs the last-window policy.
    CloseAll,
    /// Offers an Undo toast to reopen the recently closed window `id`.
    OfferUndoReopen { id: String },
}

/// Tracked read of the window's identity and flags (`self.window`).
#[derive(Clone, Copy, Debug)]
pub struct WindowSnapshot<'a> {
    pub id: &'a str,
    pub is_settings: bool,
    #[cfg(target_os = "linux")]
    pub hidden: bool,
    #[cfg(target_os = "linux")]
    pub focused: bool,
    pub scale: f32,
}

/// Untracked read of the window's identity, lifecycle, and interior-mutable placement cells.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct WindowCells<'a> {
    pub id: &'a str,
    pub is_settings: bool,
    pub life: Life,
    pub placement: &'a Cell<Placement>,
    pub placement_save: &'a Cell<PlacementSave>,
}

/// Payload captured from a closing window when archiving it into `rune.closedWindows`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct ClosedWindowArchive {
    pub id: String,
    pub now_ms: i64,
    pub tab_count: usize,
    pub drafts: HashMap<String, String>,
}

/// Metadata snapshot of a live saved window used for tab tear-out hit testing.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub struct SavedWindowEntry {
    pub id: String,
    pub handle: WindowHandle,
    pub strip: Option<[f32; 4]>,
    pub focused: u64,
}

/// Updated `(server, session_id)` and active-server membership pushed into the window registry.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct ShownContent {
    pub active_session: Option<(ServerKey, String)>,
    pub shown: Vec<(ServerKey, String)>,
    pub servers: Vec<ServerKey>,
}

/// Process-wide storage callbacks shared by `store`, `legacy_web`, `reopen`, and `persistence`.
#[derive(Clone, Copy)]
pub struct WindowsStorage {
    pub window_ids: fn() -> Option<Vec<String>>,
    pub save_window_ids: fn(&[String]),
    pub boot_packet: fn() -> Option<Arc<BootPacket>>,
    pub set: fn(&str, &str, String),
    #[cfg(target_arch = "wasm32")]
    pub set_json: fn(&str, &str, &Value),
    pub set_json_owned: fn(&str, &str, Value),
    pub delete: fn(&str, &str),
    pub text: fn(&str, &str) -> Option<Arc<str>>,
    #[cfg(target_arch = "wasm32")]
    pub text_fresh: fn(&str, &str) -> Option<Arc<str>>,
    #[cfg(target_arch = "wasm32")]
    pub in_memory: fn() -> bool,
    pub window_rows: fn(&str) -> BTreeMap<String, Arc<str>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub frame: fn(&str) -> Option<WindowFrame>,
    #[cfg(not(target_arch = "wasm32"))]
    pub set_frame: fn(&str, WindowFrame),
    #[cfg(not(target_arch = "wasm32"))]
    pub forget_window: fn(&str),
    #[cfg(not(target_arch = "wasm32"))]
    pub release_drafts: fn(&str),
    #[cfg(not(target_arch = "wasm32"))]
    pub forget_drafts: fn(&opencode_storage::Storage, &str),
    #[cfg(target_arch = "wasm32")]
    pub forget_web_window: fn(&str),
    #[cfg(not(target_arch = "wasm32"))]
    pub with_storage: fn(StorageOp),
    pub flush: fn(FlushReason, bool),
}

/// Process-wide host callbacks registered once via [`configure`].
#[derive(Clone, Copy)]
pub struct WindowsEnv {
    pub storage: WindowsStorage,
    pub onboarding_init: fn(bool),
    pub snooze_row_key: &'static str,
    pub snooze_count_row: fn(&str) -> usize,
    #[cfg(not(target_arch = "wasm32"))]
    pub draft_days: i64,
    #[cfg(not(target_arch = "wasm32"))]
    pub is_update_restart_quit: fn() -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub on_host_window_closed: fn(usize),
    #[cfg(not(target_arch = "wasm32"))]
    pub on_window_removed: fn(&str),
    #[cfg(not(target_arch = "wasm32"))]
    pub dispatch_app: fn(&str, WindowCommand),
    #[cfg(not(target_arch = "wasm32"))]
    pub rest_ids: fn() -> Vec<String>,
    #[cfg(not(target_arch = "wasm32"))]
    pub take_rest: fn() -> Vec<String>,
    #[cfg(target_arch = "wasm32")]
    pub web_initial_server_base: fn() -> Option<String>,
    pub harness_writes: fn() -> bool,
    pub scale_arg: fn() -> Option<f32>,
}

/// Non-generic, object-safe per-window host boundary for window registry, close, persistence, and
/// reopen orchestration.
pub trait WindowsHost {
    /// Tracked read of the window's identity, kind, and flags (`self.window`).
    fn window_snapshot(&self) -> WindowSnapshot<'_>;

    /// Untracked read of the window's identity, lifecycle, and placement cells.
    #[cfg(not(target_arch = "wasm32"))]
    fn window_cells_untracked(&self) -> WindowCells<'_>;

    /// Whether this window persists state (attended or harness-writes, not fixture/demo).
    fn persists(&self) -> bool;

    /// Effective interface zoom multiplier for this window.
    fn effective_zoom(&self) -> f32;

    /// Whether inline Settings is currently open in this window.
    fn settings_open(&self) -> bool;

    /// Clears and returns the previous `window.hidden` flag.
    fn take_window_hidden(&mut self) -> bool;

    /// Updates `window.hidden` and/or `window.focused` when `Some`.
    fn set_window_focus_flags(&mut self, hidden: Option<bool>, focused: Option<bool>);

    /// Attempts to close the active side-region or focused bottom-dock tab; returns `true` if handled.
    fn try_close_side_tab(&mut self, tx: &mut Tx) -> bool;

    /// Returns `(current_tab, has_non_closing_tabs)` for ⌘W / Ctrl+W close-key resolution.
    fn tab_close_state(&self) -> (Option<String>, bool);

    /// Closes session tab `id` with its strip close animation.
    fn close_tab_animated(&mut self, id: &str, tx: &mut Tx);

    /// Applies platform last-window close deferral (Windows close-to-tray or background notice).
    #[cfg(not(target_arch = "wasm32"))]
    fn defer_last_close(&mut self, tx: &mut Tx) -> bool;

    /// Runs desktop-side visibility side effects when the window hides (`true`) or shows (`false`).
    /// When hiding on native targets, also clears registry focus after the incoming/plugin
    /// visibility hooks and before hiding auxiliary windows.
    fn on_window_hidden_changed(&mut self, hidden: bool, tx: Option<&mut Tx>);

    /// Notifies incoming-stream pacing and tab-preview overlays of effective minimization changes.
    fn on_minimized_changed(&mut self, minimized: bool, tx: &mut Tx);

    /// Updates browser-pane and plugin visibility for `minimized`, returning whether plugin state changed.
    fn apply_minimized_visibility(&mut self, minimized: bool) -> bool;

    /// Wakes the plugin runtime after visibility changes (when a plugin waker is installed).
    #[cfg(not(target_arch = "wasm32"))]
    fn wake_plugins(&self);

    /// Whether temporary side-panel video full screen currently owns OS full-screen state.
    #[cfg(not(target_arch = "wasm32"))]
    fn owns_temporary_full_screen(&self) -> bool;

    /// Returns the untracked `PersistDefer` cell if already initialized (`None` when absent).
    fn persist_defer_cell(&self) -> Option<&Cell<PersistDefer>>;

    /// Returns the untracked `PersistDefer` cell, inserting its default without bumping `Tracked`
    /// when already populated.
    fn persist_defer_cell_or_init(&mut self) -> &Cell<PersistDefer>;

    /// Whether `windows.persist` may defer heavy persistence because this frame is interactive/busy.
    fn is_persist_frame_busy(&self) -> bool;

    /// Runs deferred host persistence tasks (prompt hydration, knobs, taskbar, jump list, AppKit frame).
    fn flush_host_persistence(&mut self);

    /// Persists any pending tuning knob edits during deferred flush.
    fn persist_knobs(&self);

    /// Runs synchronous per-frame window reconciliation (cancels orphaned tab tear-out drags).
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_window_sync(&mut self);

    /// Returns this window's event-loop waker for async reopen storage callbacks.
    #[cfg(not(target_arch = "wasm32"))]
    fn waker(&self) -> Option<Waker>;

    /// Captures the closing window's rows/drafts metadata if it holds tabs or snoozed tabs.
    #[cfg(not(target_arch = "wasm32"))]
    fn closed_window_archive(&self) -> Option<ClosedWindowArchive>;

    /// Opens a window whose archived rows were restored from `rune.closedWindows`.
    #[cfg(not(target_arch = "wasm32"))]
    fn open_reopened_window(&self, id: String, frame: Option<WindowFrame>);
}

const _: Option<&dyn WindowsHost> = None;

static ENV: OnceLock<WindowsEnv> = OnceLock::new();

/// Registers the process-wide [`WindowsEnv`] callbacks once; subsequent calls are ignored.
pub fn configure(env: WindowsEnv) {
    ENV.get_or_init(|| env);
}

/// Whether [`configure`] has already registered the process-wide [`WindowsEnv`].
#[inline]
pub fn is_configured() -> bool {
    ENV.get().is_some()
}

#[inline]
pub(super) fn storage_window_ids() -> Option<Vec<String>> {
    ENV.get().and_then(|e| (e.storage.window_ids)())
}

#[inline]
pub(super) fn storage_save_window_ids(ids: &[String]) {
    if let Some(e) = ENV.get() {
        (e.storage.save_window_ids)(ids);
    }
}

#[inline]
pub(super) fn storage_boot_packet() -> Option<Arc<BootPacket>> {
    ENV.get().and_then(|e| (e.storage.boot_packet)())
}

#[inline]
pub(super) fn storage_set(name: &str, key: &str, value: String) {
    if let Some(e) = ENV.get() {
        (e.storage.set)(name, key, value);
    }
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn storage_set_json(name: &str, key: &str, value: &Value) {
    if let Some(e) = ENV.get() {
        (e.storage.set_json)(name, key, value);
    }
}

#[inline]
pub(super) fn storage_set_json_owned(name: &str, key: &str, value: Value) {
    if let Some(e) = ENV.get() {
        (e.storage.set_json_owned)(name, key, value);
    }
}

#[inline]
pub(super) fn storage_delete(name: &str, key: &str) {
    if let Some(e) = ENV.get() {
        (e.storage.delete)(name, key);
    }
}

#[inline]
pub(super) fn storage_text(name: &str, key: &str) -> Option<Arc<str>> {
    ENV.get().and_then(|e| (e.storage.text)(name, key))
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn storage_text_fresh(name: &str, key: &str) -> Option<Arc<str>> {
    ENV.get().and_then(|e| (e.storage.text_fresh)(name, key))
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn storage_in_memory() -> bool {
    ENV.get().is_some_and(|e| (e.storage.in_memory)())
}

#[inline]
pub(super) fn storage_window_rows(id: &str) -> BTreeMap<String, Arc<str>> {
    ENV.get().map_or_else(BTreeMap::new, |e| (e.storage.window_rows)(id))
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn storage_frame(id: &str) -> Option<WindowFrame> {
    ENV.get().and_then(|e| (e.storage.frame)(id))
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn storage_set_frame(id: &str, frame: WindowFrame) {
    if let Some(e) = ENV.get() {
        (e.storage.set_frame)(id, frame);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn storage_forget_window(id: &str) {
    if let Some(e) = ENV.get() {
        (e.storage.forget_window)(id);
    }
}

/// Release in-memory drafts for the closed window `id` while it can still be reopened.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn release_drafts(id: &str) {
    if let Some(e) = ENV.get() { (e.storage.release_drafts)(id); }
}

/// Delete drafts from `store` when window `id` leaves the reopen history.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn forget_drafts(store: &opencode_storage::Storage, id: &str) {
    if let Some(e) = ENV.get() { (e.storage.forget_drafts)(store, id); }
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn storage_forget_web_window(id: &str) {
    if let Some(e) = ENV.get() {
        (e.storage.forget_web_window)(id);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn storage_with_storage(f: impl FnOnce(&opencode_storage::Storage) + Send + 'static) {
    if let Some(e) = ENV.get() {
        (e.storage.with_storage)(Box::new(f));
    }
}

#[inline]
pub(super) fn storage_flush(reason: FlushReason, wait: bool) {
    if let Some(e) = ENV.get() {
        (e.storage.flush)(reason, wait);
    }
}

#[inline]
pub(super) fn onboarding_init(had_saved_windows: bool) {
    if let Some(e) = ENV.get() {
        (e.onboarding_init)(had_saved_windows);
    }
}

#[inline]
pub(super) fn snooze_row_key() -> &'static str {
    ENV.get().map_or("", |e| e.snooze_row_key)
}

#[inline]
pub(super) fn snooze_count_row(raw: &str) -> usize {
    ENV.get().map_or(0, |e| (e.snooze_count_row)(raw))
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn draft_days() -> i64 {
    ENV.get().map_or(7, |e| e.draft_days)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn is_update_restart_quit() -> bool {
    ENV.get().is_some_and(|e| (e.is_update_restart_quit)())
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn on_host_window_closed(count: usize) {
    if let Some(e) = ENV.get() {
        (e.on_host_window_closed)(count);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn on_window_removed(id: &str) {
    if let Some(e) = ENV.get() {
        (e.on_window_removed)(id);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn dispatch_app(id: &str, cmd: WindowCommand) {
    if let Some(e) = ENV.get() {
        (e.dispatch_app)(id, cmd);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn rest_ids() -> Vec<String> {
    ENV.get().map_or_else(Vec::new, |e| (e.rest_ids)())
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn take_rest() -> Vec<String> {
    ENV.get().map_or_else(Vec::new, |e| (e.take_rest)())
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn web_initial_server_base() -> Option<String> {
    ENV.get().and_then(|e| (e.web_initial_server_base)())
}

#[inline]
pub(super) fn harness_writes() -> bool {
    ENV.get().is_some_and(|e| (e.harness_writes)())
}

#[inline]
pub(super) fn scale_arg() -> Option<f32> {
    ENV.get().and_then(|e| (e.scale_arg)())
}
