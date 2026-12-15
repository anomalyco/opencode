//! Local search, fuzzy-matching, path-indexing, file-ranking, and URL query-encoding primitives.
//! Strictly headless: `#![forbid(unsafe_code)]`, zero UI, Rune, database, or network dependencies.

#![forbid(unsafe_code)]

use icu_normalizer::DecomposingNormalizerBorrowed;

mod arena;
pub mod case_fold;
pub mod file_rank;
mod fold;
pub mod fulltext;
mod loose;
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

/// Single-pass UAX #29 extended grapheme cluster visitor injected on `wasm32` so `opencode-search`
/// reuses the host's grapheme tables without depending on `unicode-segmentation` or `rune-*`.
/// Yields `(byte_offset, cluster)` pairs in ascending order until the callback returns `false`.
#[cfg(target_arch = "wasm32")]
pub type GraphemeVisitor = fn(&str, &mut dyn FnMut(usize, &str) -> bool);

/// Deferred ICU normalization and Unicode grapheme-segmentation hooks installed on `wasm32`
/// once a split chunk that runs non-empty Unicode search loads (or eagerly before Frame 0 on
/// unsplit web builds).
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
pub struct UnicodeOps {
    pub(crate) for_query: fn(&str) -> SearchFold,
    pub(crate) fold_into: fn(SearchFold, &str, &mut String, GraphemeVisitor),
    pub(crate) fold_with_map: fn(SearchFold, &str, GraphemeVisitor) -> Folded,
    pub(crate) tokenize: tokenizer::UnicodeFn,
    pub for_each_grapheme: GraphemeVisitor,
}

#[cfg(target_arch = "wasm32")]
static UNICODE_OPS: std::sync::OnceLock<UnicodeOps> = std::sync::OnceLock::new();

/// Returns the full `icu_normalizer` hook table paired with `for_each_grapheme` on `wasm32`.
///
/// Call only from lazy split chunks (or unsplit web startup) so eager startup code keeps no
/// static reference to the compiled ICU tables.
#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub fn default_unicode_ops(for_each_grapheme: GraphemeVisitor) -> UnicodeOps {
    UnicodeOps {
        for_query: fold::for_query_unicode_impl,
        fold_into: fold::fold_unicode_into_impl,
        fold_with_map: fold::fold_with_map_unicode_impl,
        tokenize: tokenizer::tokenize_unicode_impl,
        for_each_grapheme,
    }
}

/// Installs `ops` for subsequent non-ASCII `SearchFold` and tokenizer calls on `wasm32`
/// (idempotent; the first installation wins).
#[cfg(target_arch = "wasm32")]
pub fn install_unicode_ops(ops: UnicodeOps) {
    UNICODE_OPS.get_or_init(|| ops);
}

/// Returns `true` once [`install_unicode_ops`] has populated the `wasm32` Unicode hook table.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn has_unicode_ops() -> bool {
    UNICODE_OPS.get().is_some()
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn unicode_ops() -> Option<UnicodeOps> {
    UNICODE_OPS.get().copied()
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn visit_graphemes(
    graphemes: GraphemeVisitor,
    s: &str,
    mut visit: impl FnMut(usize, &str) -> bool,
) {
    graphemes(s, &mut visit);
}

pub use arena::{Narrowed, SearchArena};
pub use loose::{SUBSTRING, score, spans};
pub use fold::{Folded, SearchFold};
pub use slab::{SlabFind, SlabMatch};
