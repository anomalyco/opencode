//! Model-local re-exports of [`crate::json::lenient`] plus fast 64-bit hashing and discarded
//! `native.*` wire-field visitors (`WireCompactionNative`, `WirePartNative`).

use std::sync::OnceLock;

use serde::de::IgnoredAny;
use twox_hash::XxHash3_64;

pub(in crate::model) use crate::json::lenient::{
    Atom, KeyStr, drain_map, drain_seq, lenient_arms, map_visitor, seq_visitor,
};
use crate::model::TextPhase;

/// Per-process random seed for in-memory tool payload cache/equality hashes (`input_hash`,
/// `metadata_hash`). These hashes are never persisted across runs.
#[inline]
fn hash_seed() -> u64 {
    static SEED: OnceLock<u64> = OnceLock::new();
    *SEED.get_or_init(|| {
        let mut buf = [0u8; 8];
        if getrandom::fill(&mut buf).is_ok() {
            u64::from_le_bytes(buf)
        } else {
            0x9e37_79b9_7f4a_7c15
        }
    })
}

/// Fast, stack-only 64-bit XXH3 hash of `bytes` under the per-process seed.
#[inline]
pub(in crate::model) fn hash64_bytes(bytes: &[u8]) -> u64 {
    XxHash3_64::oneshot_with_seed(hash_seed(), bytes)
}

/// Fast, stack-only 64-bit XXH3 hash of `text` under the per-process seed.
#[inline]
pub(in crate::model) fn hash64_str(text: &str) -> u64 {
    hash64_bytes(text.as_bytes())
}

/// Domain-separated, stack-only 64-bit XXH3 hash of tool metadata fields
/// `(metadata_raw, content_output, meta_output, error)`.
#[inline]
pub(in crate::model) fn hash64_tool_parts(
    metadata_raw: &str,
    content_output: Option<&str>,
    meta_output: Option<&str>,
    error: Option<&str>,
) -> u64 {
    let seed = hash_seed();
    let mut buf = [0u8; 68];
    let mut write_part = |slot: usize, opt: Option<&str>| {
        let off = slot * 17;
        match opt {
            None => buf[off] = 0,
            Some(s) => {
                buf[off] = 1;
                buf[off + 1..off + 9].copy_from_slice(&(s.len() as u64).to_le_bytes());
                buf[off + 9..off + 17].copy_from_slice(&XxHash3_64::oneshot_with_seed(seed, s.as_bytes()).to_le_bytes());
            }
        }
    };
    write_part(0, Some(metadata_raw));
    write_part(1, content_output);
    write_part(2, meta_output);
    write_part(3, error);
    XxHash3_64::oneshot_with_seed(seed ^ 0x517c_c1b7_2722_0a95, &buf)
}

/// Mixes a `(base_hash, ran)` pair into a 64-bit XXH3 hash.
#[inline]
pub(in crate::model) fn hash64_u64_i64(a: u64, b: i64) -> u64 {
    let mut buf = [0u8; 16];
    buf[..8].copy_from_slice(&a.to_le_bytes());
    buf[8..16].copy_from_slice(&b.to_le_bytes());
    XxHash3_64::oneshot_with_seed(hash_seed() ^ 0xa076_1d64_78bd_642f, &buf)
}

#[derive(Default)]
pub(super) struct WireCompactionNative(pub(super) bool);
map_visitor!('de, WireCompactionNative, WireCompactionNative(false), |map| {
    let mut has = false;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "messages" {
            has = !map.next_value::<Atom<'de>>()?.is_null();
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WireCompactionNative(has))
});

#[derive(Default)]
pub(super) struct WirePartNative(pub(super) Option<TextPhase>);
map_visitor!('de, WirePartNative, WirePartNative(None), |map| {
    let mut phase = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "phase" {
            phase = map.next_value::<Atom<'de>>()?.as_str().and_then(TextPhase::from_str);
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WirePartNative(phase))
});
