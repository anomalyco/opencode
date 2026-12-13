//! The timeline's and Settings' scroll bars are Rune's (`rune_kit::ScrollBar`); this keeps
//! their story and the checks that they cost no view while scrolling or resizing.

#[cfg(not(target_arch = "wasm32"))]
pub mod stories;
