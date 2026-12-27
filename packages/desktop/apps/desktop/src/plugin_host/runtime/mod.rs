//! Plugin runtime: VM loading, app halves, lifecycle, dormancy, hot reload, trust, memory, and sources.

pub mod app_half;
pub(crate) mod boot;
pub(crate) mod dormant;
mod dormant_sweep;
pub(crate) mod engine;
pub(crate) mod event_wakes;
mod first_screen;
pub(crate) mod hot;
pub(crate) mod lifecycle;
pub(crate) mod memory;
pub(crate) mod plugin;
pub(crate) mod poll_state;
#[cfg(all(not(target_arch = "wasm32"), not(disk_builtins)))]
mod prebaked;
pub(crate) mod precompile;
#[cfg(target_arch = "wasm32")]
pub(crate) mod psbc_web;
mod redraw;
pub(crate) mod sidecar;
pub mod sources;
mod sources_host;
pub mod trust;
#[cfg(not(target_arch = "wasm32"))]
pub mod types;
pub(crate) mod vm;
