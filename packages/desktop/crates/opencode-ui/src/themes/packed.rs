//! Pointer-free, deduplicated static tables for embedded native desktop themes.
//!
//! Built by `build_themes.rs` for `all(not(target_arch = "wasm32"), not(bundle_themes))` from
//! `apps/desktop/assets/themes.json` instead of embedding the raw minified JSON blob. Every table
//! is a flat primitive array (`[u8; N]` or `[u16; N]`) so the catalog introduces zero dynamic
//! relocations and performs zero heap allocation on [`token`] lookups.

use std::cmp::Ordering;
use std::ops::Range;
use std::sync::{Arc, RwLock};

use serde_json::{Map, Value};

use super::{Info, ThemeSource, TokenMaps, Tokens};

include!(concat!(env!("OUT_DIR"), "/themes_packed.rs"));

fn mode_index(theme: usize, dark: bool) -> Option<usize> {
    if theme >= THEME_COUNT {
        return None;
    }
    theme.checked_mul(2)?.checked_add(usize::from(dark))
}

fn range_at(offs: &[u16], base: usize, idx: usize) -> Option<Range<usize>> {
    let start = base.checked_add(usize::from(*offs.get(idx)?))?;
    let end = base.checked_add(usize::from(*offs.get(idx.checked_add(1)?)?))?;
    (start <= end).then_some(start..end)
}

fn pool_str(pool: &'static [u8], offs: &[u16], base: usize, idx: usize) -> Option<&'static str> {
    std::str::from_utf8(pool.get(range_at(offs, base, idx)?)?).ok()
}

fn val_str(idx: usize) -> Option<&'static str> {
    if idx < FIXED_VAL_COUNT {
        let start = idx.checked_mul(FIXED_VAL_LEN)?;
        let end = start.checked_add(FIXED_VAL_LEN)?;
        return std::str::from_utf8(VAL_POOL.get(start..end)?).ok();
    }
    pool_str(&VAL_POOL, &VAL_OFFS, VAL_TAIL_BASE, idx - FIXED_VAL_COUNT)
}

fn pair_val(idx: usize) -> Option<usize> {
    let (head, _) = PAIR_VALS.get(idx.checked_mul(2)?..)?.split_first_chunk::<2>()?;
    Some(usize::from(u16::from_le_bytes(*head)))
}

fn key_index(needle: &str) -> Option<u16> {
    let target = needle.as_bytes();
    let (mut lo, mut hi) = (0usize, KEY_COUNT);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let bytes = KEY_POOL.get(range_at(&KEY_OFFS, 0, mid)?)?;
        match bytes.cmp(target) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return u16::try_from(mid).ok(),
        }
    }
    None
}

fn mode_map(theme: usize, dark: bool) -> Map<String, Value> {
    let Some(mode) = mode_index(theme, dark) else { return Map::new(); };
    let Some(key_set) = MODE_KEY_SET.get(mode).copied().map(usize::from) else { return Map::new(); };
    let Some(key_range) = range_at(&KEY_SET_OFFS, 0, key_set) else { return Map::new(); };
    let Some(keys) = KEY_SETS.get(key_range.clone()) else { return Map::new(); };
    let Some(order) = KEY_SET_ORDER.get(key_range) else { return Map::new(); };
    let Some(pairs) = range_at(&PAIR_OFFS, 0, mode) else { return Map::new(); };
    let count = keys.len().min(order.len()).min(pairs.end - pairs.start);
    let mut out = Map::with_capacity(count);
    for &slot in order.iter().take(count) {
        let sorted_slot = usize::from(slot);
        if sorted_slot >= count { continue; }
        let Some(&key_idx) = keys.get(sorted_slot) else { continue; };
        let Some(key) = pool_str(&KEY_POOL, &KEY_OFFS, 0, usize::from(key_idx)) else { continue; };
        let Some(val) = pair_val(pairs.start + sorted_slot).and_then(val_str) else { continue; };
        out.insert(key.to_owned(), Value::String(val.to_owned()));
    }
    out
}

pub(super) fn initial_desktop() -> Vec<Arc<Info>> {
    (0..THEME_COUNT)
        .filter_map(|idx| {
            let id = pool_str(&META_POOL, &META_OFFS, 0, idx * 2)?;
            let name = pool_str(&META_POOL, &META_OFFS, 0, idx * 2 + 1)?;
            Some(Arc::new(Info {
                id: id.into(),
                name: name.into(),
                source: ThemeSource::Bundled,
                tokens: Tokens::Asset { json: idx, read: RwLock::new(None) },
            }))
        })
        .collect()
}

pub(super) fn token(theme: usize, dark: bool, key: &str) -> Option<&'static str> {
    let mode = mode_index(theme, dark)?;
    let wanted = key_index(key)?;
    let key_set = usize::from(*MODE_KEY_SET.get(mode)?);
    let keys = KEY_SETS.get(range_at(&KEY_SET_OFFS, 0, key_set)?)?;
    let pos = keys.binary_search(&wanted).ok()?;
    let pairs = range_at(&PAIR_OFFS, 0, mode)?;
    if pos >= pairs.end - pairs.start {
        return None;
    }
    val_str(pair_val(pairs.start + pos)?)
}

pub(super) fn maps(theme: usize) -> TokenMaps {
    [mode_map(theme, false), mode_map(theme, true)]
}
