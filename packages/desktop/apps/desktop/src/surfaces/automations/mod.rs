//! Desktop host adapter for `opencode-feature-automations` (`features/automations`).

#![forbid(unsafe_code)]

pub use opencode_feature_automations::*;

mod adapter;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(super) mod story;

#[cfg(any(target_arch = "wasm32", feature = "stories"))]
pub(crate) use adapter::AUTOMATIONS;
pub use adapter::AutomationsFeature;
