//! Model-local re-exports of [`crate::json::lenient`] plus fast 64-bit hashing and discarded
//! `native.*` wire-field visitors (`WireCompactionNative`, `WirePartNative`).

use std::hash::{DefaultHasher, Hash, Hasher};

use serde::de::IgnoredAny;

pub(in crate::model) use crate::json::lenient::{
    Atom, KeyStr, drain_map, drain_seq, lenient_arms, map_visitor, seq_visitor,
};
use crate::model::TextPhase;

#[inline]
pub(in crate::model) fn hash64(val: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    val.hash(&mut h);
    h.finish()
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
