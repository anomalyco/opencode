//! Reusable, `App`-independent PsychoScript (JS) plugin runtime primitives for Rune hosts
//! (`opencode-desktop`, `opencode-web`, and other Rune apps).
//!
//! Contains the pure state machines, resource pools, background workers, hot-reload compiler,
//! supervised child-process manager, display-sleep blocker, QR encoder, and JS service helpers
//! that have zero dependency on any specific application shell.

pub mod askpass;
pub mod audio;
pub mod boot;
pub mod bytes;
pub mod catalogs;
pub mod chunk;
pub mod console;
pub mod contracts;
pub mod contribs;
pub mod dormant;
pub mod flyout;
pub mod hot;
pub mod i18n;
pub mod icons;
pub mod images;
pub mod js;
pub mod machines;
pub mod native_icons;
pub mod open_path;
pub mod power;
pub mod process;
pub mod qr;
pub mod redraw;
pub mod reveal;
pub mod secrets;
pub mod server_sources;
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
    arg_bool, arg_bytes, arg_data, arg_decode, arg_f64, arg_fn, arg_i64, arg_obj, arg_opt_bool,
    arg_opt_bytes, arg_opt_decode, arg_opt_f64, arg_opt_fn, arg_opt_i64, arg_opt_str, arg_opt_u64,
    arg_str, arg_str_vec, arg_u64, arg_val, async_method, bind_async_method, bytes_of,
    call_fn_val, data_to_val, fire_signal, host_async_method, init_async_bridge, json_to_data,
    json_to_val, make_bytes, map, method, record, snapshot, val_to_data,
};
