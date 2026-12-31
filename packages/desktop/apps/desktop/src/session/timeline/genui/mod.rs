#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) mod demo;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) mod diagrams;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod skill;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod split;
