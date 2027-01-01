//! Build-time theme catalog indexing (for macOS `cfg(bundle_themes)`) and reloc-free packed
//! table emission (for embedded native builds) with zero external build dependencies.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

#[allow(dead_code)]
#[path = "../opencode-kit/src/json/packed.rs"]
mod packed;

use crate::{
    DEFAULT_THEME_ID, RawEntry, Scanner, collect_strings, find_last_val, unescape_json_str,
    write_if_changed,
};

const DEFAULT_THEME_NAME: &str = "OpenCode";
const FIXED_VAL_LEN: usize = 9;

struct ThemeSpan {
    id: String,
    name: String,
    offset: u32,
    len: u32,
}

fn fnv1a_128(bytes: &[u8]) -> (u64, u64) {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    ((hash >> 64) as u64, hash as u64)
}

fn index_themes(themes_min: &[u8]) -> Result<(&[u8], Vec<ThemeSpan>), String> {
    let mut scanner = Scanner { src: themes_min, pos: 0 };
    scanner.expect_byte(b'[')?;
    scanner.skip_ws();
    if scanner.peek() == Some(b']') {
        scanner.pos += 1;
        scanner.skip_ws();
        if scanner.pos != themes_min.len() {
            return Err(format!("trailing bytes at offset {}", scanner.pos));
        }
        return Err("missing \"oc-2\" entry".to_owned());
    }
    let mut oc2: Option<&[u8]> = None;
    let mut entries = Vec::new();
    loop {
        scanner.skip_ws();
        let start = scanner.pos;
        let fields = scanner.parse_object()?;
        let end = scanner.pos;
        let id_raw = find_last_val(&fields, "id")
            .ok_or_else(|| format!("theme entry at offset {start} is missing \"id\""))?;
        let name_raw = find_last_val(&fields, "name")
            .ok_or_else(|| format!("theme entry at offset {start} is missing \"name\""))?;
        let id = unescape_json_str(id_raw)?;
        let name = unescape_json_str(name_raw)?;
        if id == DEFAULT_THEME_ID {
            if oc2.is_none() {
                oc2 = Some(&themes_min[start..end]);
            }
        } else {
            let offset = u32::try_from(start).map_err(|_| "theme offset overflow".to_owned())?;
            let len = u32::try_from(end - start).map_err(|_| "theme length overflow".to_owned())?;
            entries.push(ThemeSpan { id, name, offset, len });
        }
        scanner.skip_ws();
        match scanner.bump() {
            Some(b',') => {}
            Some(b']') => break,
            _ => return Err(format!("expected ',' or ']' at offset {}", scanner.pos)),
        }
    }
    scanner.skip_ws();
    if scanner.pos != themes_min.len() {
        return Err(format!("trailing bytes at offset {}", scanner.pos));
    }
    let oc2 = oc2.ok_or_else(|| "missing \"oc-2\" entry".to_owned())?;
    Ok((oc2, entries))
}

pub(super) fn render_themes_index(themes_min: &[u8]) -> Result<String, String> {
    let (oc2_bytes, entries) = index_themes(themes_min)?;
    let oc2 = std::str::from_utf8(oc2_bytes)
        .map_err(|_| "themes.min.json oc-2 entry is not valid UTF-8".to_owned())?;
    let (hash_hi, hash_lo) = fnv1a_128(themes_min);
    let mut code = String::new();
    writeln!(code, "const EXPECTED_LEN: usize = {};", themes_min.len()).ok();
    writeln!(code, "const EXPECTED_HASH_HI: u64 = 0x{hash_hi:016x};").ok();
    writeln!(code, "const EXPECTED_HASH_LO: u64 = 0x{hash_lo:016x};").ok();
    writeln!(code, "static DEFAULT_OC2_JSON: &str = {oc2:?};").ok();
    code.push_str("static ENTRIES: &[(&str, &str, u32, u32)] = &[\n");
    for entry in &entries {
        writeln!(code, "    ({:?}, {:?}, {}, {}),", entry.id, entry.name, entry.offset, entry.len)
            .ok();
    }
    code.push_str("];\n");
    Ok(code)
}

struct ParsedTheme {
    id: String,
    name: String,
    modes: [Vec<(String, String)>; 2],
}

struct PackedTables {
    theme_count: usize,
    key_count: usize,
    fixed_val_count: usize,
    val_tail_base: usize,
    key_pool: Vec<u8>,
    key_offs: Vec<u16>,
    val_pool: Vec<u8>,
    val_offs: Vec<u16>,
    meta_pool: Vec<u8>,
    meta_offs: Vec<u16>,
    key_sets: Vec<u16>,
    key_set_order: Vec<u16>,
    key_set_offs: Vec<u16>,
    mode_key_set: Vec<u16>,
    pair_vals: Vec<u8>,
    pair_offs: Vec<u16>,
}

fn to_u16(val: usize, label: &str) -> Result<u16, String> {
    u16::try_from(val).map_err(|_| format!("{label} exceeds u16::MAX ({val})"))
}

fn parse_mode(fields: &[RawEntry<'_>], id: &str, mode: &str) -> Result<Vec<(String, String)>, String> {
    match find_last_val(fields, mode) {
        Some(raw) => collect_strings(&format!("{id}.{mode}"), raw),
        None => Ok(Vec::new()),
    }
}

fn parse_packed_themes(themes_src: &[u8]) -> Result<Vec<ParsedTheme>, String> {
    let mut scanner = Scanner { src: themes_src, pos: 0 };
    scanner.expect_byte(b'[')?;
    scanner.skip_ws();
    if scanner.peek() == Some(b']') {
        scanner.pos += 1;
        scanner.skip_ws();
        if scanner.pos != themes_src.len() {
            return Err(format!("trailing bytes at offset {}", scanner.pos));
        }
        return Err("missing \"oc-2\" entry".to_owned());
    }
    let mut oc2: Option<ParsedTheme> = None;
    let mut others = Vec::new();
    loop {
        scanner.skip_ws();
        let start = scanner.pos;
        let fields = scanner.parse_object()?;
        let id = unescape_json_str(
            find_last_val(&fields, "id")
                .ok_or_else(|| format!("theme entry at offset {start} is missing \"id\""))?,
        )?;
        let name = unescape_json_str(
            find_last_val(&fields, "name")
                .ok_or_else(|| format!("theme entry at offset {start} is missing \"name\""))?,
        )?;
        let light = parse_mode(&fields, &id, "light")?;
        let dark = parse_mode(&fields, &id, "dark")?;
        if id == DEFAULT_THEME_ID {
            if oc2.is_none() {
                oc2 = Some(ParsedTheme {
                    id: DEFAULT_THEME_ID.to_owned(),
                    name: DEFAULT_THEME_NAME.to_owned(),
                    modes: [light, dark],
                });
            }
        } else {
            others.push(ParsedTheme { id, name, modes: [light, dark] });
        }
        scanner.skip_ws();
        match scanner.bump() {
            Some(b',') => {}
            Some(b']') => break,
            _ => return Err(format!("expected ',' or ']' at offset {}", scanner.pos)),
        }
    }
    scanner.skip_ws();
    if scanner.pos != themes_src.len() {
        return Err(format!("trailing bytes at offset {}", scanner.pos));
    }
    let default = oc2.ok_or_else(|| "missing \"oc-2\" entry".to_owned())?;
    let mut ordered = Vec::with_capacity(others.len() + 1);
    ordered.push(default);
    ordered.extend(others);
    Ok(ordered)
}

fn pack_themes(themes: &[ParsedTheme]) -> Result<PackedTables, String> {
    let mut key_set: BTreeSet<&str> = BTreeSet::new();
    let mut val_set: BTreeSet<&str> = BTreeSet::new();
    let mut pair_count = 0usize;
    for theme in themes {
        for mode in &theme.modes {
            pair_count += mode.len();
            for (key, val) in mode {
                key_set.insert(key.as_str());
                val_set.insert(val.as_str());
            }
        }
    }

    let key_count = key_set.len();
    let mut key_pool = Vec::new();
    let mut key_offs = Vec::with_capacity(key_count + 1);
    key_offs.push(0);
    let mut key_to_idx: BTreeMap<&str, u16> = BTreeMap::new();
    for key in key_set {
        let idx = to_u16(key_to_idx.len(), "KEY_POOL count")?;
        key_pool.extend_from_slice(key.as_bytes());
        key_offs.push(to_u16(key_pool.len(), "KEY_OFFS")?);
        key_to_idx.insert(key, idx);
    }

    let mut fixed_vals: Vec<&str> = Vec::new();
    let mut tail_vals: Vec<&str> = Vec::new();
    for val in val_set {
        if val.len() == FIXED_VAL_LEN {
            fixed_vals.push(val);
        } else {
            tail_vals.push(val);
        }
    }
    let fixed_val_count = fixed_vals.len();
    let mut val_pool = Vec::new();
    let mut val_to_idx: BTreeMap<&str, u16> = BTreeMap::new();
    for val in fixed_vals {
        let idx = to_u16(val_to_idx.len(), "VAL_POOL count")?;
        val_pool.extend_from_slice(val.as_bytes());
        val_to_idx.insert(val, idx);
    }
    let val_tail_base = val_pool.len();
    let mut val_offs = Vec::with_capacity(tail_vals.len() + 1);
    val_offs.push(0);
    for val in tail_vals {
        let idx = to_u16(val_to_idx.len(), "VAL_POOL count")?;
        val_pool.extend_from_slice(val.as_bytes());
        val_offs.push(to_u16(val_pool.len() - val_tail_base, "VAL_OFFS")?);
        val_to_idx.insert(val, idx);
    }

    let mode_count = themes.len() * 2;
    let mut meta_pool = Vec::new();
    let mut meta_offs = Vec::with_capacity(mode_count + 1);
    meta_offs.push(0);
    for theme in themes {
        for field in [theme.id.as_str(), theme.name.as_str()] {
            meta_pool.extend_from_slice(field.as_bytes());
            meta_offs.push(to_u16(meta_pool.len(), "META_OFFS")?);
        }
    }

    let mut key_sets: Vec<u16> = Vec::new();
    let mut key_set_order: Vec<u16> = Vec::new();
    let mut key_set_offs: Vec<u16> = vec![0];
    let mut key_set_map: BTreeMap<(Vec<u16>, Vec<u16>), u16> = BTreeMap::new();
    let mut mode_key_set: Vec<u16> = Vec::with_capacity(mode_count);
    let mut pair_vals: Vec<u8> = Vec::with_capacity(pair_count * 2);
    let mut pair_offs: Vec<u16> = Vec::with_capacity(mode_count + 1);
    pair_offs.push(0);
    let mut written_pairs = 0usize;

    for theme in themes {
        for mode in &theme.modes {
            let mut pairs: Vec<(u16, u16, u16)> = Vec::with_capacity(mode.len());
            for (orig_pos, (key, val)) in mode.iter().enumerate() {
                let &ki = key_to_idx.get(key.as_str()).ok_or_else(|| format!("missing key {key:?}"))?;
                let &vi = val_to_idx.get(val.as_str()).ok_or_else(|| format!("missing value for {key:?}"))?;
                pairs.push((ki, vi, to_u16(orig_pos, "KEY_SET_ORDER position")?));
            }
            pairs.sort_unstable_by_key(|&(ki, _, _)| ki);
            let mut mode_keys: Vec<u16> = Vec::with_capacity(pairs.len());
            let mut mode_order: Vec<u16> = vec![0; pairs.len()];
            for (sorted_slot, &(ki, _, orig_pos)) in pairs.iter().enumerate() {
                mode_keys.push(ki);
                mode_order[usize::from(orig_pos)] = to_u16(sorted_slot, "KEY_SET_ORDER slot")?;
            }
            let next_set = key_set_map.len();
            let set_idx = match key_set_map.entry((mode_keys, mode_order)) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let idx = to_u16(next_set, "KEY_SETS count")?;
                    let (keys_vec, order_vec) = entry.key();
                    key_sets.extend_from_slice(keys_vec);
                    key_set_order.extend_from_slice(order_vec);
                    key_set_offs.push(to_u16(key_sets.len(), "KEY_SETS length")?);
                    *entry.insert(idx)
                }
            };
            mode_key_set.push(set_idx);
            for &(_, vi, _) in &pairs {
                pair_vals.extend_from_slice(&vi.to_le_bytes());
            }
            written_pairs += pairs.len();
            pair_offs.push(to_u16(written_pairs, "PAIR_OFFS")?);
        }
    }

    Ok(PackedTables {
        theme_count: themes.len(),
        key_count,
        fixed_val_count,
        val_tail_base,
        key_pool,
        key_offs,
        val_pool,
        val_offs,
        meta_pool,
        meta_offs,
        key_sets,
        key_set_order,
        key_set_offs,
        mode_key_set,
        pair_vals,
        pair_offs,
    })
}

fn emit_bin_static(out: &mut String, name: &str, file: &str, len: usize) {
    writeln!(
        out,
        "static {name}: [u8; {len}] = *include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{file}\"));"
    )
    .ok();
}

fn emit_u16_static(out: &mut String, name: &str, values: &[u16]) {
    writeln!(out, "static {name}: [u16; {}] = [", values.len()).ok();
    for chunk in values.chunks(16) {
        out.push_str("    ");
        for (i, val) in chunk.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            write!(out, "{val},").ok();
        }
        out.push('\n');
    }
    out.push_str("];\n");
}

fn encode_cold_raw(tables: &PackedTables) -> Vec<u8> {
    let cap = tables.key_pool.len()
        + tables.val_pool.len()
        + tables.pair_vals.len()
        + (tables.key_sets.len() + tables.key_set_order.len()) * 2;
    let mut raw = Vec::with_capacity(cap);
    raw.extend_from_slice(&tables.key_pool);
    raw.extend_from_slice(&tables.val_pool);
    raw.extend_from_slice(&tables.pair_vals);
    for &val in &tables.key_sets {
        raw.extend_from_slice(&val.to_le_bytes());
    }
    for &val in &tables.key_set_order {
        raw.extend_from_slice(&val.to_le_bytes());
    }
    raw
}

fn compress_cold(raw: &[u8]) -> Vec<u8> {
    let num_blocks = if raw.is_empty() { 1 } else { raw.len().div_ceil(packed::BLOCK_LEN) };
    let mut tab = vec![[packed::EMPTY; packed::WAYS]; packed::HASH_SIZE];
    let mut block = vec![0u8; packed::MAX_BLOCK_OUT];
    let mut out = Vec::new();
    for i in 0..num_blocks {
        if i > 0 {
            tab.fill([packed::EMPTY; packed::WAYS]);
        }
        let len = packed::pack_slice_block_into(raw, i, &mut tab, &mut block);
        out.extend_from_slice(&block[..len]);
    }
    out
}

fn render_packed_rs(tables: &PackedTables, cold_raw_len: usize, cold_packed_len: usize) -> String {
    let mut code =
        String::from("// Generated by build_themes.rs from apps/desktop/assets/themes.json. Do not edit.\n");
    writeln!(code, "const THEME_COUNT: usize = {};", tables.theme_count).ok();
    writeln!(code, "const KEY_COUNT: usize = {};", tables.key_count).ok();
    writeln!(code, "const FIXED_VAL_LEN: usize = {FIXED_VAL_LEN};").ok();
    writeln!(code, "const FIXED_VAL_COUNT: usize = {};", tables.fixed_val_count).ok();
    writeln!(code, "const VAL_TAIL_BASE: usize = {};", tables.val_tail_base).ok();
    writeln!(code, "const COLD_RAW_LEN: usize = {cold_raw_len};").ok();
    writeln!(code, "const KEY_POOL_LEN: usize = {};", tables.key_pool.len()).ok();
    writeln!(code, "const VAL_POOL_LEN: usize = {};", tables.val_pool.len()).ok();
    writeln!(code, "const PAIR_VALS_LEN: usize = {};", tables.pair_vals.len()).ok();
    writeln!(code, "const KEY_SETS_LEN: usize = {};", tables.key_sets.len()).ok();
    writeln!(code, "const KEY_SET_ORDER_LEN: usize = {};", tables.key_set_order.len()).ok();
    emit_bin_static(&mut code, "META_POOL", "theme_meta.bin", tables.meta_pool.len());
    emit_bin_static(&mut code, "COLD_DEFLATE", "themes_cold.deflate", cold_packed_len);
    emit_u16_static(&mut code, "KEY_OFFS", &tables.key_offs);
    emit_u16_static(&mut code, "VAL_OFFS", &tables.val_offs);
    emit_u16_static(&mut code, "META_OFFS", &tables.meta_offs);
    emit_u16_static(&mut code, "KEY_SET_OFFS", &tables.key_set_offs);
    emit_u16_static(&mut code, "MODE_KEY_SET", &tables.mode_key_set);
    emit_u16_static(&mut code, "PAIR_OFFS", &tables.pair_offs);
    code
}

fn write_out(out_dir: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    let path = out_dir.join(name);
    write_if_changed(&path, bytes).map_err(|err| format!("{}: {err}", path.display()))
}

pub(super) fn write_packed(out_dir: &Path, themes_src: &[u8]) -> Result<(), String> {
    println!("cargo::rerun-if-changed=../opencode-kit/src/json/packed.rs");
    let themes = parse_packed_themes(themes_src)?;
    let tables = pack_themes(&themes)?;
    let cold_raw = encode_cold_raw(&tables);
    let cold_packed = compress_cold(&cold_raw);
    write_out(out_dir, "theme_meta.bin", &tables.meta_pool)?;
    write_out(out_dir, "themes_cold.deflate", &cold_packed)?;
    write_out(
        out_dir,
        "themes_packed.rs",
        render_packed_rs(&tables, cold_raw.len(), cold_packed.len()).as_bytes(),
    )
}
