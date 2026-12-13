//! The one popover every menu and picker is built from lives in `opencode_ui::popover`
//! (re-exported through `session_view::popover` for embedders); this module adds its story.

#[cfg(not(target_arch = "wasm32"))]
mod story;

pub use session_view::popover::*;
