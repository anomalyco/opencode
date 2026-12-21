//! Browser (`wasm32`) no-op stubs for plugin-owned embedded web surfaces.
//!
//! No CEF sidecar runs in a browser, so this module exposes a zero-sized kernel slot and no-op
//! entrypoints matching the native `embeds` API without pulling `adapter`, `bridge`, `create`,
//! `host`, `machine`, `poll`, `service`, or `view` into `app_bg.wasm`.

use std::rc::Rc;

use rune::Tx;
use rune_psychoscript::Data;

use crate::App;

/// Zero-sized kernel slot on `wasm32` where plugin-owned embedded web surfaces do not exist.
#[derive(Default)]
pub struct PluginEmbeds;

/// Per-window kernel state slot for plugin-owned embeds.
pub static EMBEDS: opencode_kernel::Slot<PluginEmbeds> = opencode_kernel::Slot::new();

/// Zero-sized surface render guard on `wasm32`.
pub struct EmbedSurfaceGuard;

impl EmbedSurfaceGuard {
    #[inline]
    pub fn finish(self, _app: &App, _plugin_id: Rc<str>, _surface: &str, _executed: bool) {}
}

#[inline]
pub fn begin_surface_render() -> EmbedSurfaceGuard {
    EmbedSurfaceGuard
}

#[inline]
pub fn reap_plugin(_app: &mut App, _plugin_id: &str, _keep_vm: Option<u64>) {}

#[inline]
pub fn poll(_app: &mut App, _tx: &mut Tx) -> bool {
    false
}

#[inline]
pub fn take_messages(_app: &mut App) -> Vec<(Rc<str>, Option<u64>, String, Data)> {
    Vec::new()
}

#[inline]
pub fn has_any(_app: &App, _plugin: &str) -> bool {
    false
}

#[inline]
pub fn engine_version(_app: &App) -> u64 {
    0
}

#[inline]
pub fn version(_app: &App, _plugin: &str, _id: &str) -> u64 {
    0
}
