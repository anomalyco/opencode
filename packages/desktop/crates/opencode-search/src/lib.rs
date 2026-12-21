//! Local search, fuzzy-matching, path-indexing, file-ranking, and URL query-encoding primitives.
//! Strictly headless: `#![forbid(unsafe_code)]`, zero UI, Rune, database, or network dependencies.

#![forbid(unsafe_code)]

use icu_normalizer::DecomposingNormalizerBorrowed;

mod arena;
pub mod case_fold;
pub mod file_rank;
mod fold;
pub mod fulltext;
pub mod fuzzysort;
pub mod model_search;
mod packed_paths;
pub mod path_index;
pub mod query;
mod slab;
pub mod tokenizer;

/// Upper bound on packed `data`/`text` byte length across `PackedPaths`, `PathIndex`,
/// `SearchArena`, and `SlabFind`: fits in both `u32` end offsets and Rust's `isize::MAX`
/// allocation limit (so `wasm32` cannot pass a `u32` check and panic in `String::with_capacity`
/// or `Vec::reserve`).
pub(crate) const MAX_PACKED_BYTES: usize = if (isize::MAX as u64) < (u32::MAX as u64) {
    isize::MAX as usize
} else {
    u32::MAX as usize
};

#[inline]
pub(crate) fn checked_packed_end(current: usize, add: usize) -> Option<u32> {
    let next = current.checked_add(add)?;
    (next <= MAX_PACKED_BYTES).then_some(next as u32)
}

// Shared static table behind a non-inlined boundary so `fold` and `fuzzysort` reference one
// NFD trie instead of const-promoting duplicate `compiled_data` copies across split modules.
static NFD: DecomposingNormalizerBorrowed<'static> = DecomposingNormalizerBorrowed::new_nfd();

#[inline(never)]
pub(crate) fn nfd() -> &'static DecomposingNormalizerBorrowed<'static> {
    &NFD
}

pub use arena::{SUBSTRING, SearchArena};
pub use fold::{Folded, SearchFold};
pub use slab::{SlabFind, SlabMatch};
