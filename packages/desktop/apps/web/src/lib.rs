//! Browser entry for OpenCode (Rune): compiles `opencode-desktop` as a library for `wasm32`.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
mod browser_history;
#[cfg(target_arch = "wasm32")]
mod icons;
#[cfg(target_arch = "wasm32")]
mod spell_languages;
#[cfg(target_arch = "wasm32")]
mod web;

#[cfg(target_arch = "wasm32")]
pub use web::start;
#[cfg(all(target_arch = "wasm32", feature = "playground"))]
pub use web::playground_mode;
