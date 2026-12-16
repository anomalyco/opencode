//! The model dialog lives in `session_view::pickers`; this module keeps its story.

pub use session_view::pickers::hover;

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod preset_story;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod story;

