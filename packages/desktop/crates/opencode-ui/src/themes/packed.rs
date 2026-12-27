//! Pointer-free, deduplicated static tables for embedded native desktop themes.
//!
//! Built by `build_themes.rs` for `all(not(target_arch = "wasm32"), not(bundle_themes))` from
//! `apps/desktop/assets/themes.json` instead of embedding the raw minified JSON blob. Theme
//! metadata (`META_POOL`, `META_OFFS`) and small index tables stay raw so [`initial_desktop`]
//! performs zero decompression on boot; cold pools (`KEY_POOL`, `VAL_POOL`, `PAIR_VALS`,
//! `KEY_SETS`, `KEY_SET_ORDER`) live in a single raw DEFLATE stream (`themes_cold.deflate`) and
//! inflate lazily once on the first [`token`] or [`maps`] lookup.

use std::cmp::Ordering;
use std::ops::Range;
use std::sync::{Arc, OnceLock, RwLock};

use serde_json::{Map, Value};

use super::{Info, ThemeSource, TokenMaps, Tokens};

include!(concat!(env!("OUT_DIR"), "/themes_packed.rs"));

struct ColdThemes {
    bytes: Box<[u8]>,
    key_sets: Box<[u16]>,
    key_set_order: Box<[u16]>,
}

impl ColdThemes {
    fn key_pool(&self) -> &[u8] {
        self.bytes.get(..KEY_POOL_LEN).unwrap_or_default()
    }

    fn val_pool(&self) -> &[u8] {
        self.bytes.get(KEY_POOL_LEN..KEY_POOL_LEN + VAL_POOL_LEN).unwrap_or_default()
    }

    fn pair_vals(&self) -> &[u8] {
        self.bytes.get(KEY_POOL_LEN + VAL_POOL_LEN..).unwrap_or_default()
    }
}

fn decode_u16_le(bytes: &[u8]) -> Option<Box<[u16]>> {
    let chunks = bytes.chunks_exact(2);
    if !chunks.remainder().is_empty() {
        return None;
    }
    Some(chunks.map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]])).collect())
}

#[cold]
#[inline(never)]
fn inflate_cold() -> Option<ColdThemes> {
    let mut raw = opencode_kit::json::decompress_raw_limit(&COLD_DEFLATE, COLD_RAW_LEN).ok()?;
    if raw.len() != COLD_RAW_LEN {
        return None;
    }
    let pair_start = KEY_POOL_LEN.checked_add(VAL_POOL_LEN)?;
    let key_sets_start = pair_start.checked_add(PAIR_VALS_LEN)?;
    let order_start = key_sets_start.checked_add(KEY_SETS_LEN.checked_mul(2)?)?;
    let total = order_start.checked_add(KEY_SET_ORDER_LEN.checked_mul(2)?)?;
    if total != COLD_RAW_LEN {
        return None;
    }
    let key_sets = decode_u16_le(raw.get(key_sets_start..order_start)?)?;
    let key_set_order = decode_u16_le(raw.get(order_start..total)?)?;
    raw.truncate(key_sets_start);
    Some(ColdThemes { bytes: raw.into_boxed_slice(), key_sets, key_set_order })
}

static COLD: OnceLock<Option<ColdThemes>> = OnceLock::new();

fn cold() -> Option<&'static ColdThemes> {
    COLD.get_or_init(inflate_cold).as_ref()
}

pub(super) fn raw_bytes() -> usize {
    COLD.get().and_then(Option::as_ref).map_or(0, |tables| {
        tables
            .bytes
            .len()
            .saturating_add(tables.key_sets.len().saturating_mul(size_of::<u16>()))
            .saturating_add(tables.key_set_order.len().saturating_mul(size_of::<u16>()))
    })
}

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

fn val_str(cold: &'static ColdThemes, idx: usize) -> Option<&'static str> {
    let pool = cold.val_pool();
    if idx < FIXED_VAL_COUNT {
        let start = idx.checked_mul(FIXED_VAL_LEN)?;
        let end = start.checked_add(FIXED_VAL_LEN)?;
        return std::str::from_utf8(pool.get(start..end)?).ok();
    }
    pool_str(pool, &VAL_OFFS, VAL_TAIL_BASE, idx - FIXED_VAL_COUNT)
}

fn pair_val(cold: &ColdThemes, idx: usize) -> Option<usize> {
    let (head, _) = cold.pair_vals().get(idx.checked_mul(2)?..)?.split_first_chunk::<2>()?;
    Some(usize::from(u16::from_le_bytes(*head)))
}

fn key_index(cold: &ColdThemes, needle: &str) -> Option<u16> {
    let target = needle.as_bytes();
    let pool = cold.key_pool();
    let (mut lo, mut hi) = (0usize, KEY_COUNT);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let bytes = pool.get(range_at(&KEY_OFFS, 0, mid)?)?;
        match bytes.cmp(target) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return u16::try_from(mid).ok(),
        }
    }
    None
}

fn mode_map(cold: &'static ColdThemes, theme: usize, dark: bool) -> Map<String, Value> {
    let Some(mode) = mode_index(theme, dark) else { return Map::new(); };
    let Some(key_set) = MODE_KEY_SET.get(mode).copied().map(usize::from) else { return Map::new(); };
    let Some(key_range) = range_at(&KEY_SET_OFFS, 0, key_set) else { return Map::new(); };
    let Some(keys) = cold.key_sets.get(key_range.clone()) else { return Map::new(); };
    let Some(order) = cold.key_set_order.get(key_range) else { return Map::new(); };
    let Some(pairs) = range_at(&PAIR_OFFS, 0, mode) else { return Map::new(); };
    let count = keys.len().min(order.len()).min(pairs.end - pairs.start);
    let mut out = Map::with_capacity(count);
    for &slot in order.iter().take(count) {
        let sorted_slot = usize::from(slot);
        if sorted_slot >= count { continue; }
        let Some(&key_idx) = keys.get(sorted_slot) else { continue; };
        let Some(key) = pool_str(cold.key_pool(), &KEY_OFFS, 0, usize::from(key_idx)) else { continue; };
        let Some(val) = pair_val(cold, pairs.start + sorted_slot).and_then(|v| val_str(cold, v)) else { continue; };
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
    let cold = cold()?;
    let wanted = key_index(cold, key)?;
    let key_set = usize::from(*MODE_KEY_SET.get(mode)?);
    let keys = cold.key_sets.get(range_at(&KEY_SET_OFFS, 0, key_set)?)?;
    let pos = keys.binary_search(&wanted).ok()?;
    let pairs = range_at(&PAIR_OFFS, 0, mode)?;
    if pos >= pairs.end - pairs.start {
        return None;
    }
    val_str(cold, pair_val(cold, pairs.start + pos)?)
}

pub(super) fn maps(theme: usize) -> TokenMaps {
    if theme >= THEME_COUNT {
        return [Map::new(), Map::new()];
    }
    let Some(cold) = cold() else { return [Map::new(), Map::new()]; };
    [mode_map(cold, theme, false), mode_map(cold, theme, true)]
}
