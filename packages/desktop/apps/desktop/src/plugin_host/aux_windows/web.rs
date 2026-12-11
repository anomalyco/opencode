//! Browser (`wasm32`) no-op stubs for plugin auxiliary windows.
//!
//! Browsers cannot spawn auxiliary OS windows, so this module exposes zero-sized kernel slots
//! and no-op entrypoints matching the native `aux_windows` API without pulling `dispatch`,
//! `host`, or `machine` into `app_bg.wasm`.

use std::rc::Rc;

use opencode_plugin_runtime::js::JsFn;
use rune::{AppHandle, Tx};

use crate::App;

/// Mutation actions queued via `cx::Request::Window` (browsers cannot open auxiliary windows).
pub enum WindowAction {
    Withdraw { id: String, on_close: Option<JsFn> },
}

/// Zero-sized phase placeholder matching `AuxEntry::phase.is_open()` in dormancy checks.
#[derive(Default)]
pub struct AuxWindowPhase;

impl AuxWindowPhase {
    #[inline]
    pub fn is_open(&self) -> bool {
        false
    }
}

/// Zero-sized entry placeholder for `AuxWindowManager::entries`.
#[derive(Default)]
pub struct AuxEntry {
    pub phase: AuxWindowPhase,
}

/// Zero-sized empty entry table exposing `iter()` with the same item type as `BTreeMap::iter`.
#[derive(Default)]
pub struct AuxEntries;

impl AuxEntries {
    #[inline]
    pub fn iter(&self) -> std::iter::Empty<(&(Rc<str>, String), &AuxEntry)> {
        std::iter::empty()
    }
}

/// Zero-sized kernel slot on `wasm32` where auxiliary OS windows do not exist.
#[derive(Default)]
pub struct AuxWindowManager {
    pub entries: AuxEntries,
}

/// Zero-sized host slot on `wasm32` where auxiliary OS windows do not exist.
#[derive(Default)]
pub struct AuxHostSlot;

pub static AUX_MANAGER: opencode_kernel::Slot<AuxWindowManager> = opencode_kernel::Slot::new();
pub static AUX_HOST: opencode_kernel::Slot<AuxHostSlot> = opencode_kernel::Slot::new();

#[inline]
pub fn aux_render_context() -> Option<(AppHandle<App>, Option<rune::Waker>)> {
    None
}

#[inline]
pub fn is_aux(_app: &App) -> bool {
    false
}

#[inline]
pub fn parent_app(_app: &App) -> Option<AppHandle<App>> {
    None
}

#[inline]
pub fn forward_requests(_app: &mut App) {}

#[inline]
pub fn is_open_in(_app: &App, _plugin: &str, _id: &str) -> bool {
    false
}

#[inline]
pub fn apply_action(_app: &mut App, _plugin: &Rc<str>, action: WindowAction, _tx: &mut Tx) {
    let WindowAction::Withdraw { id, on_close } = action;
    let _ = (id, on_close);
}

#[inline]
pub fn has_open(_app: &App) -> bool {
    false
}

#[inline]
pub fn sync_renders(_app: &mut App, _tx: &mut Tx) -> bool {
    false
}

#[inline]
pub fn hide_all(_app: &App) {}

#[inline]
pub fn show_all(_app: &App) {}

#[inline]
pub fn reap_plugin(_app: &mut App, _plugin_id: &str, _keep_vm: Option<u64>) {}

#[inline]
pub fn close_all(_app: &mut App) {}

#[inline]
pub fn version(_app: &App, _plugin: &str, _id: &str) -> u64 {
    0
}

#[inline]
pub fn list_version(_app: &App, _plugin: &str) -> u64 {
    0
}

#[inline]
pub fn changes(_app: &App, _plugin: &str) -> Vec<(String, u64)> {
    Vec::new()
}
