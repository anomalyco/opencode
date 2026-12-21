//! Desktop adapter for [`session_view::diagram`], routing the diagram, image viewer, and tool
//! details fullscreen lightboxes behind `#[rune::split("media_lightbox")]` on split `wasm32`.

#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) mod stories;

pub use session_view::diagram::Diagrams;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use session_view::diagram::{lightbox, open_source};
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub use session_view::diagram::{key, open_file, poll, prepare, view};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub use split::{key, open_file, poll, prepare, view};
