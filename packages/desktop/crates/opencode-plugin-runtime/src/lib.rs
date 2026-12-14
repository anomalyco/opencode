//! Reusable, `App`-independent PsychoScript (JS) plugin runtime primitives for Rune hosts
//! (`opencode-desktop`, `opencode-web`, and other Rune apps).
//!
//! Contains the pure state machines, resource pools, background workers, hot-reload compiler,
//! supervised child-process manager, display-sleep blocker, QR encoder, and JS service helpers
//! that have zero dependency on any specific application shell.

#[cfg(not(target_arch = "wasm32"))]
pub mod askpass;
pub mod audio;
pub mod bindings;
pub mod boot;
pub mod capabilities;
pub mod catalogs;
pub mod chunk;
pub mod console;
pub mod contracts;
pub mod contribs;
pub mod dormant;
pub mod flyout;
mod generated;
pub mod hot;
pub mod i18n;
pub mod icons;
pub mod images;
pub mod js;
pub mod machines;
pub mod native_icons;
pub mod open_path;
#[cfg(not(target_arch = "wasm32"))]
pub mod power;
#[cfg(not(target_arch = "wasm32"))]
pub mod process;
#[cfg(not(target_arch = "wasm32"))]
pub mod qr;
pub mod redraw;
pub mod secrets;
pub mod server_sources;
pub mod sidecar_gui;
pub mod sources;
pub mod svg;
pub mod tasks;
pub mod theme;
pub mod ui_nodes;
pub mod video;
pub mod watcher;
pub mod websocket;

pub use contribs::Kind;
pub use js::{
    arg_bool, arg_bytes, arg_data, arg_decode, arg_f64, arg_fn, arg_i64, arg_opt_bool,
    arg_opt_bytes, arg_opt_decode, arg_opt_f64, arg_opt_i64, arg_opt_str, arg_opt_u64, arg_str,
    arg_str_vec, arg_u64, arg_val, async_method, bytes_of, call_fn_val, data_to_val, json_to_data,
    json_to_val, make_bytes, map, method, record, snapshot, val_to_data,
};
