//! Browser entry for OpenCode (Rune): compiles `opencode-desktop` as a library for `wasm32`.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
mod browser_history;
#[cfg(target_arch = "wasm32")]
mod icons;
// `#[wasm_bindgen(jspi)]` expands a sibling helper module that calls `jspi_is_experimental`.
#[cfg(target_arch = "wasm32")]
#[allow(deprecated)]
mod web;

#[cfg(target_arch = "wasm32")]
pub use web::start;
#[cfg(all(target_arch = "wasm32", feature = "playground"))]
pub use web::playground_mode;
