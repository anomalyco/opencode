//! The model dialog lives in `session_view::pickers`; this module keeps its story.

pub use session_view::pickers::hover;

#[cfg(not(target_arch = "wasm32"))]
mod preset_story;
#[cfg(not(target_arch = "wasm32"))]
mod story;

