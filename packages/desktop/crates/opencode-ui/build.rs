//! Pre-parses `apps/desktop/assets/theme.json` and the bundled default `oc-2` overlay from
//! `themes.json` into compact RGBA tables (and minifies `themes.json`) with zero build deps.

#![forbid(unsafe_code)]

use std::env;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const THEME_SRC: &str = "../../apps/desktop/assets/theme.json";
const THEMES_SRC: &str = "../../apps/desktop/assets/themes.json";
const DEFAULT_THEME_ID: &str = "oc-2";

enum State {
    Outside,
    InString,
    Escaped,
}

fn strip_json_whitespace(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut state = State::Outside;
    for &b in input {
        match state {
            State::Outside => match b {
                b' ' | b'\t' | b'\r' | b'\n' => {}
                b'"' => {
                    state = State::InString;
                    out.push(b);
                }
                _ => out.push(b),
            },
            State::InString => {
                state = match b {
                    b'\\' => State::Escaped,
                    b'"' => State::Outside,
                    _ => State::InString,
                };
                out.push(b);
            }
            State::Escaped => {
                state = State::InString;
                out.push(b);
            }
        }
    }
    out
}

struct Scanner<'a> {
    src: &'a [u8],
    pos: usize,
}

struct RawEntry<'a> {
    key: String,
    raw_val: &'a [u8],
}

impl<'a> Scanner<'a> {
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), String> {
        self.skip_ws();
        if self.bump() == Some(expected) {
            return Ok(());
        }
        let want = char::from(expected);
        Err(format!("expected '{want}' at offset {}", self.pos))
    }

    fn consume_literal(&mut self, literal: &[u8]) -> Result<(), String> {
        if self.src.get(self.pos..).unwrap_or_default().starts_with(literal) {
            self.pos += literal.len();
            return Ok(());
        }
        Err(format!("invalid literal at offset {}", self.pos))
    }

    fn raw_string(&mut self) -> Result<&'a [u8], String> {
        self.skip_ws();
        let start = self.pos;
        if self.bump() != Some(b'"') {
            return Err(format!("expected '\"' at offset {start}"));
        }
        loop {
            match self.bump() {
                Some(b'"') => return Ok(&self.src[start..self.pos]),
                Some(b'\\') => {
                    if self.bump().is_none() {
                        return Err(format!("unterminated escape at offset {}", self.pos));
                    }
                }
                Some(b) if b < 0x20 => {
                    return Err(format!("unescaped control byte at offset {}", self.pos));
                }
                Some(_) => {}
                None => return Err(format!("unterminated string at offset {start}")),
            }
        }
    }

    fn skip_digits(&mut self) -> Result<(), String> {
        if !self.src.get(self.pos).is_some_and(u8::is_ascii_digit) {
            return Err(format!("expected digit at offset {}", self.pos));
        }
        while self.src.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        Ok(())
    }

    fn skip_number(&mut self) -> Result<(), String> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => self.skip_digits()?,
            _ => return Err(format!("invalid number at offset {}", self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.skip_digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.skip_digits()?;
        }
        Ok(())
    }

    fn skip_object(&mut self) -> Result<(), String> {
        self.expect_byte(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.raw_string()?;
            self.expect_byte(b':')?;
            self.raw_value()?;
            self.skip_ws();
            match self.bump() {
                Some(b',') => {}
                Some(b'}') => return Ok(()),
                _ => return Err(format!("expected ',' or '}}' at offset {}", self.pos)),
            }
        }
    }

    fn skip_array(&mut self) -> Result<(), String> {
        self.expect_byte(b'[')?;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.raw_value()?;
            self.skip_ws();
            match self.bump() {
                Some(b',') => {}
                Some(b']') => return Ok(()),
                _ => return Err(format!("expected ',' or ']' at offset {}", self.pos)),
            }
        }
    }

    fn raw_value(&mut self) -> Result<&'a [u8], String> {
        self.skip_ws();
        let start = self.pos;
        match self.peek() {
            Some(b'"') => {
                self.raw_string()?;
            }
            Some(b'{') => self.skip_object()?,
            Some(b'[') => self.skip_array()?,
            Some(b't') => self.consume_literal(b"true")?,
            Some(b'f') => self.consume_literal(b"false")?,
            Some(b'n') => self.consume_literal(b"null")?,
            Some(b'-' | b'0'..=b'9') => self.skip_number()?,
            Some(_) => return Err(format!("unexpected byte at offset {start}")),
            None => return Err("unexpected end of JSON".to_owned()),
        }
        Ok(&self.src[start..self.pos])
    }

    fn parse_object(&mut self) -> Result<Vec<RawEntry<'a>>, String> {
        self.expect_byte(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        loop {
            let key = unescape_json_str(self.raw_string()?)?;
            self.expect_byte(b':')?;
            let raw_val = self.raw_value()?;
            entries.push(RawEntry { key, raw_val });
            self.skip_ws();
            match self.bump() {
                Some(b',') => {}
                Some(b'}') => return Ok(entries),
                _ => return Err(format!("expected ',' or '}}' at offset {}", self.pos)),
            }
        }
    }
}

fn parse_hex4(chars: &mut std::str::Chars<'_>) -> Result<u16, String> {
    let mut val = 0u16;
    for _ in 0..4 {
        let digit = chars
            .next()
            .and_then(|c| c.to_digit(16))
            .ok_or_else(|| "invalid \\u escape".to_owned())?;
        val = (val << 4) | (digit as u16);
    }
    Ok(val)
}

fn unescape_json_str(raw: &[u8]) -> Result<String, String> {
    let inner = raw
        .strip_prefix(b"\"")
        .and_then(|s| s.strip_suffix(b"\""))
        .ok_or_else(|| "expected JSON string".to_owned())?;
    let text = std::str::from_utf8(inner).map_err(|_| "invalid UTF-8 in string".to_owned())?;
    if !text.contains('\\') {
        return Ok(text.to_owned());
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let esc = chars.next().ok_or_else(|| "unterminated escape".to_owned())?;
        match esc {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let first = parse_hex4(&mut chars)?;
                let code = if (0xD800..=0xDBFF).contains(&first) {
                    if chars.next() != Some('\\') || chars.next() != Some('u') {
                        return Err("unpaired high surrogate in string".to_owned());
                    }
                    let second = parse_hex4(&mut chars)?;
                    if !(0xDC00..=0xDFFF).contains(&second) {
                        return Err("invalid low surrogate in string".to_owned());
                    }
                    0x10000 + (((u32::from(first) - 0xD800) << 10) | (u32::from(second) - 0xDC00))
                } else {
                    u32::from(first)
                };
                let decoded = char::from_u32(code)
                    .ok_or_else(|| "invalid unicode scalar in string".to_owned())?;
                out.push(decoded);
            }
            _ => return Err(format!("invalid escape '\\{esc}'")),
        }
    }
    Ok(out)
}

fn parse_root_object(src: &[u8]) -> Result<Vec<RawEntry<'_>>, String> {
    let mut scanner = Scanner { src, pos: 0 };
    let entries = scanner.parse_object()?;
    scanner.skip_ws();
    if scanner.pos != src.len() {
        return Err(format!("trailing bytes at offset {}", scanner.pos));
    }
    Ok(entries)
}

fn find_last_val<'a>(entries: &[RawEntry<'a>], name: &str) -> Option<&'a [u8]> {
    entries.iter().rev().find(|entry| entry.key == name).map(|entry| entry.raw_val)
}

type StringPairs = Vec<(String, String)>;
struct ModeTable {
    keys: Vec<String>,
    idx: [Vec<u8>; 2],
    refs: [Vec<u8>; 2],
}

const DEFAULT_OC2_RUNTIME: &str = r##"
const fn find_nul(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if hay.is_empty() { return None; }
    let (mut i, mut idx) = (0, 0);
    while i <= hay.len() {
        let mut j = i;
        while j < hay.len() && hay[j] != 0 { j += 1; }
        if j - i == needle.len() {
            let mut k = 0;
            while k < needle.len() && hay[i + k] == needle[k] { k += 1; }
            if k == needle.len() { return Some(idx); }
        }
        i = j + 1;
        idx += 1;
    }
    None
}
const fn slot_in(pal: &[u8], base: &[u8], oc2: &[u8], name: &str) -> Option<u16> {
    let n = name.as_bytes();
    if let Some(i) = find_nul(oc2, n) { return Some((PAL_LEN + BASE_LEN + i) as u16); }
    if let Some(i) = find_nul(base, n) { return Some((PAL_LEN + i) as u16); }
    if let Some(i) = find_nul(pal, n) { return Some(i as u16); }
    None
}
pub(crate) const fn slot(name: &str) -> u16 {
    match slot_in(PAL_NAMES_CONST.as_bytes(), BASE_NAMES_CONST.as_bytes(), OC2_NAMES_CONST.as_bytes(), name) {
        Some(s) => s,
        None => panic!("unknown default oc-2 theme token"),
    }
}
fn rgba(i: usize) -> [u8; 4] { [COLORS[0][i], COLORS[1][i], COLORS[2][i], COLORS[3][i]] }
pub(crate) fn color_at(mode: usize, slot: u16) -> rune::Color {
    let s = usize::from(slot);
    let idx = if s < PAL_LEN { s } else if s < PAL_LEN + BASE_LEN { usize::from(BASE_IDX[mode][s - PAL_LEN]) } else { usize::from(OC2_IDX[mode][s - PAL_LEN - BASE_LEN]) };
    let [r, g, b, a] = rgba(idx);
    rune::Color::srgba_u8(r, g, b, a)
}
pub(crate) fn color(dark: bool, name: &str) -> Option<rune::Color> {
    let s = slot_in(PAL_NAMES.as_bytes(), BASE_NAMES.as_bytes(), OC2_NAMES.as_bytes(), name)?;
    let mode = usize::from(dark);
    Some(rune::theme::for_blend(color_at(mode, s), color_at(mode, BLEND_BG_SLOT)))
}
fn color_object(names: &str, indices: impl IntoIterator<Item = usize>, refs: Option<&[u8]>) -> serde_json::Value {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let pal: Vec<&str> = if refs.is_some() { PAL_NAMES.split('\0').collect() } else { Vec::new() };
    let mut map = serde_json::Map::new();
    for (i, (name, idx)) in names.split('\0').zip(indices).enumerate() {
        let val = if refs.is_some_and(|bits| (bits[i >> 3] >> (i & 7)) & 1 != 0) {
            pal[idx].to_owned()
        } else {
            let mut hex = String::with_capacity(9);
            hex.push('#');
            for byte in rgba(idx) {
                hex.push(char::from(HEX[usize::from(byte >> 4)]));
                hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
            }
            hex
        };
        map.insert(name.to_owned(), serde_json::Value::String(val));
    }
    serde_json::Value::Object(map)
}
pub(crate) fn base_value() -> serde_json::Value {
    let mut blend = serde_json::Map::with_capacity(2);
    blend.insert("mode".into(), serde_json::Value::String("srgb".into()));
    blend.insert("over".into(), serde_json::Value::String("background-bg-base".into()));
    let mut out = serde_json::Map::with_capacity(6);
    out.insert("name".into(), serde_json::Value::String(BASE_NAME.into()));
    out.insert("blend".into(), serde_json::Value::Object(blend));
    out.insert("palette".into(), color_object(PAL_NAMES, 0..PAL_LEN, None));
    out.insert("light".into(), color_object(BASE_NAMES, BASE_IDX[0].iter().copied().map(usize::from), Some(&BASE_IS_REF[0])));
    out.insert("dark".into(), color_object(BASE_NAMES, BASE_IDX[1].iter().copied().map(usize::from), Some(&BASE_IS_REF[1])));
    if let Ok(nums) = serde_json::from_str::<serde_json::Value>(NUMBERS_JSON) { out.insert("numbers".into(), nums); }
    serde_json::Value::Object(out)
}
#[cfg(target_arch = "wasm32")]
pub(crate) fn oc2_json() -> &'static str {
    static JSON: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    JSON.get_or_init(|| {
        let mut out = serde_json::Map::with_capacity(4);
        out.insert("id".into(), serde_json::Value::String(crate::themes::DEFAULT.into()));
        out.insert("name".into(), serde_json::Value::String(OC2_NAME.into()));
        out.insert("light".into(), color_object(OC2_NAMES, OC2_IDX[0].iter().copied().map(usize::from), None));
        out.insert("dark".into(), color_object(OC2_NAMES, OC2_IDX[1].iter().copied().map(usize::from), None));
        serde_json::Value::Object(out).to_string()
    })
}
"##;

fn find_oc2(themes_src: &[u8]) -> Result<(String, &[u8], &[u8]), String> {
    let mut scanner = Scanner { src: themes_src, pos: 0 };
    scanner.expect_byte(b'[')?;
    scanner.skip_ws();
    if scanner.peek() == Some(b']') { return Err("missing \"oc-2\" entry".to_owned()); }
    loop {
        let entries = scanner.parse_object()?;
        if find_last_val(&entries, "id").map(unescape_json_str).transpose()?.as_deref() == Some(DEFAULT_THEME_ID) {
            if let Some(extra) = entries.iter().find(|e| !matches!(e.key.as_str(), "id" | "name" | "light" | "dark")) {
                return Err(format!("oc-2 entry has unexpected field {:?}", extra.key));
            }
            let name = find_last_val(&entries, "name").map(unescape_json_str).transpose()?.ok_or_else(|| "oc-2 entry is missing \"name\"".to_owned())?;
            let light = find_last_val(&entries, "light").ok_or_else(|| "oc-2 entry is missing \"light\"".to_owned())?;
            let dark = find_last_val(&entries, "dark").ok_or_else(|| "oc-2 entry is missing \"dark\"".to_owned())?;
            return Ok((name, light, dark));
        }
        scanner.skip_ws();
        match scanner.bump() {
            Some(b',') => {}
            Some(b']') => return Err("missing \"oc-2\" entry".to_owned()),
            _ => return Err(format!("expected ',' or ']' at offset {}", scanner.pos)),
        }
    }
}

fn parse_hex_rgba(raw: &str) -> Option<[u8; 4]> {
    let hex = raw.strip_prefix('#')?;
    if hex.len() != 8 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) { return None; }
    u32::from_str_radix(hex, 16).ok().map(u32::to_be_bytes)
}

fn collect_strings(section: &str, raw: &[u8]) -> Result<StringPairs, String> {
    let entries = parse_root_object(raw).map_err(|e| format!("{section}: {e}"))?;
    let mut out: StringPairs = Vec::with_capacity(entries.len());
    for entry in entries {
        if !entry.raw_val.starts_with(b"\"") { return Err(format!("{section}.{} must be a string", entry.key)); }
        let val = unescape_json_str(entry.raw_val).map_err(|e| format!("{section}.{}: {e}", entry.key))?;
        if let Some(slot) = out.iter_mut().find(|(k, _)| *k == entry.key) { slot.1 = val; } else { out.push((entry.key, val)); }
    }
    Ok(out)
}

fn intern_color(colors: &mut Vec<[u8; 4]>, rgba: [u8; 4]) -> Result<u8, String> {
    let idx = colors.iter().position(|c| *c == rgba).unwrap_or_else(|| { colors.push(rgba); colors.len() - 1 });
    u8::try_from(idx).map_err(|_| "default theme exceeds 256 RGBA color slots".to_owned())
}

fn resolve_token(label: &str, mode: &str, key: &str, val: &str, palette: &[String], colors: &mut Vec<[u8; 4]>) -> Result<(u8, bool), String> {
    if let Some(rgba) = parse_hex_rgba(val) { return Ok((intern_color(colors, rgba)?, false)); }
    if val.starts_with('#') { return Err(format!("{label}.{mode}.{key}: expected lowercase #rrggbbaa, got {val:?}")); }
    let pi = palette.iter().position(|k| k == val).ok_or_else(|| format!("{label}.{mode}.{key}: unknown color {val:?}"))?;
    let idx = u8::try_from(pi).map_err(|_| "default theme palette exceeds 256 entries".to_owned())?;
    Ok((idx, true))
}

fn resolve_mode_pairs(label: &str, light_raw: &[u8], dark_raw: &[u8], palette: &[String], colors: &mut Vec<[u8; 4]>) -> Result<ModeTable, String> {
    let light = collect_strings(&format!("{label}.light"), light_raw)?;
    let dark = collect_strings(&format!("{label}.dark"), dark_raw)?;
    if light.len() != dark.len() { return Err(format!("{label}: light and dark key counts differ")); }
    let (mut keys, mut l_idx, mut d_idx) = (Vec::with_capacity(light.len()), Vec::with_capacity(light.len()), Vec::with_capacity(light.len()));
    let (mut l_ref, mut d_ref) = (vec![0u8; light.len().div_ceil(8)], vec![0u8; light.len().div_ceil(8)]);
    for (i, (key, lval)) in light.into_iter().enumerate() {
        let (_, dval) = dark.iter().find(|(dk, _)| *dk == key).ok_or_else(|| format!("{label}.dark: missing key {key:?}"))?;
        let (li, lr) = resolve_token(label, "light", &key, &lval, palette, colors)?;
        let (di, dr) = resolve_token(label, "dark", &key, dval, palette, colors)?;
        l_idx.push(li);
        d_idx.push(di);
        if lr { l_ref[i >> 3] |= 1 << (i & 7); }
        if dr { d_ref[i >> 3] |= 1 << (i & 7); }
        keys.push(key);
    }
    Ok(ModeTable { keys, idx: [l_idx, d_idx], refs: [l_ref, d_ref] })
}

fn join_nul(keys: &[String]) -> Result<String, String> {
    if let Some(bad) = keys.iter().find(|k| k.is_empty() || k.contains('\0')) { return Err(format!("invalid token key {bad:?}")); }
    Ok(keys.join("\0"))
}

fn emit_byte_row(out: &mut String, bytes: &[u8]) {
    out.push_str("    [\n");
    for chunk in bytes.chunks(16) {
        out.push_str("        ");
        for (i, byte) in chunk.iter().enumerate() {
            if i > 0 { out.push(' '); }
            write!(out, "0x{byte:02x},").ok();
        }
        out.push('\n');
    }
    out.push_str("    ],\n");
}

fn render_default_oc2(base_src: &[u8], themes_src: &[u8]) -> Result<String, String> {
    let base = parse_root_object(base_src).map_err(|e| format!("theme.json: {e}"))?;
    if let Some(extra) = base.iter().find(|e| !matches!(e.key.as_str(), "name" | "blend" | "palette" | "light" | "dark" | "numbers")) {
        return Err(format!("theme.json: unexpected top-level field {:?}", extra.key));
    }
    let base_name = find_last_val(&base, "name").map(unescape_json_str).transpose()?.unwrap_or_else(|| "theme".to_owned());
    let blend_raw = find_last_val(&base, "blend").ok_or_else(|| "theme.json: missing \"blend\"".to_owned())?;
    let blend = parse_root_object(blend_raw).map_err(|e| format!("theme.json blend: {e}"))?;
    if find_last_val(&blend, "mode").map(unescape_json_str).transpose()?.as_deref() != Some("srgb")
        || find_last_val(&blend, "over").map(unescape_json_str).transpose()?.as_deref() != Some("background-bg-base")
    {
        return Err("theme.json: blend must be mode=\"srgb\", over=\"background-bg-base\"".to_owned());
    }
    let palette = match find_last_val(&base, "palette") {
        Some(raw) => collect_strings("theme.json palette", raw)?,
        None => Vec::new(),
    };
    let (mut pal_keys, mut colors) = (Vec::with_capacity(palette.len()), Vec::with_capacity(palette.len() + 32));
    for (key, val) in palette {
        colors.push(parse_hex_rgba(&val).ok_or_else(|| format!("theme.json palette.{key}: expected lowercase #rrggbbaa, got {val:?}"))?);
        pal_keys.push(key);
    }
    if colors.len() > 256 { return Err("default theme palette exceeds 256 entries".to_owned()); }
    let base_light = find_last_val(&base, "light").ok_or_else(|| "theme.json: missing \"light\"".to_owned())?;
    let base_dark = find_last_val(&base, "dark").ok_or_else(|| "theme.json: missing \"dark\"".to_owned())?;
    let base_tbl = resolve_mode_pairs("theme.json", base_light, base_dark, &pal_keys, &mut colors)?;
    let (oc2_name, oc2_light, oc2_dark) = find_oc2(themes_src).map_err(|e| format!("themes.json: {e}"))?;
    let oc2_tbl = resolve_mode_pairs("themes.json oc-2", oc2_light, oc2_dark, &pal_keys, &mut colors)?;
    if oc2_tbl.refs[0].iter().chain(&oc2_tbl.refs[1]).any(|&b| b != 0) {
        return Err("themes.json oc-2: palette references are not supported".to_owned());
    }
    if pal_keys.len() + base_tbl.keys.len() + oc2_tbl.keys.len() > usize::from(u16::MAX) {
        return Err("default theme exceeds 65535 tokens".to_owned());
    }
    let blend_bg_slot = oc2_tbl.keys.iter().position(|k| k == "background-bg-base").map(|i| pal_keys.len() + base_tbl.keys.len() + i)
        .or_else(|| base_tbl.keys.iter().position(|k| k == "background-bg-base").map(|i| pal_keys.len() + i))
        .or_else(|| pal_keys.iter().position(|k| k == "background-bg-base"))
        .ok_or_else(|| "default theme is missing \"background-bg-base\"".to_owned())?;
    let numbers_json = match find_last_val(&base, "numbers") {
        Some(raw) => {
            parse_root_object(raw).map_err(|e| format!("theme.json numbers: {e}"))?;
            String::from_utf8(strip_json_whitespace(raw)).map_err(|_| "theme.json numbers: invalid UTF-8".to_owned())?
        }
        None => String::new(),
    };
    let (pal_names, base_names, oc2_names) = (join_nul(&pal_keys)?, join_nul(&base_tbl.keys)?, join_nul(&oc2_tbl.keys)?);
    let mut code = String::from("// Generated by build.rs from apps/desktop/assets/{theme,themes}.json. Do not edit.\n");
    writeln!(code, "const PAL_LEN: usize = {};\nconst BASE_LEN: usize = {};", pal_keys.len(), base_tbl.keys.len()).ok();
    writeln!(code, "pub(crate) const BLEND_BG_SLOT: u16 = {blend_bg_slot};").ok();
    writeln!(code, "const PAL_NAMES_CONST: &str = {pal_names:?};\nstatic PAL_NAMES: &str = PAL_NAMES_CONST;").ok();
    writeln!(code, "const BASE_NAMES_CONST: &str = {base_names:?};\nstatic BASE_NAMES: &str = BASE_NAMES_CONST;").ok();
    writeln!(code, "const OC2_NAMES_CONST: &str = {oc2_names:?};\nstatic OC2_NAMES: &str = OC2_NAMES_CONST;").ok();
    writeln!(code, "static BASE_NAME: &str = {base_name:?};\n#[cfg(target_arch = \"wasm32\")]\nstatic OC2_NAME: &str = {oc2_name:?};").ok();
    writeln!(code, "static NUMBERS_JSON: &str = {numbers_json:?};\nstatic COLORS: [[u8; {}]; 4] = [", colors.len()).ok();
    for ch in 0..4 {
        let plane: Vec<u8> = colors.iter().map(|rgba| rgba[ch]).collect();
        emit_byte_row(&mut code, &plane);
    }
    writeln!(code, "];\nstatic BASE_IDX: [[u8; {}]; 2] = [", base_tbl.keys.len()).ok();
    emit_byte_row(&mut code, &base_tbl.idx[0]);
    emit_byte_row(&mut code, &base_tbl.idx[1]);
    writeln!(code, "];\nstatic BASE_IS_REF: [[u8; {}]; 2] = [", base_tbl.keys.len().div_ceil(8)).ok();
    emit_byte_row(&mut code, &base_tbl.refs[0]);
    emit_byte_row(&mut code, &base_tbl.refs[1]);
    writeln!(code, "];\nstatic OC2_IDX: [[u8; {}]; 2] = [", oc2_tbl.keys.len()).ok();
    emit_byte_row(&mut code, &oc2_tbl.idx[0]);
    emit_byte_row(&mut code, &oc2_tbl.idx[1]);
    code.push_str("];\n");
    code.push_str(DEFAULT_OC2_RUNTIME);
    Ok(code)
}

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

fn render_themes_index(themes_min: &[u8]) -> Result<String, String> {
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

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).ok().as_deref() != Some(bytes) {
        fs::write(path, bytes)?;
    }
    Ok(())
}

fn write_if_changed_atomic(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(dest).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = dest
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid staging path"))?;
    let tmp = dest.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    if let Err(err) = fs::write(&tmp, bytes) {
        fs::remove_file(&tmp).ok();
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, dest) {
        fs::remove_file(&tmp).ok();
        if fs::read(dest).ok().as_deref() != Some(bytes) {
            return Err(err);
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed={THEME_SRC}");
    println!("cargo:rerun-if-changed={THEMES_SRC}");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(bundle_themes)");
    println!("cargo::rustc-check-cfg=cfg(rune_wasm_split)");
    println!("cargo::rerun-if-env-changed=OPENCODE_RUNE_BUNDLE_ASSETS");
    let bundle_themes = env::var_os("CARGO_CFG_TARGET_OS").is_some_and(|v| v == "macos")
        && env::var_os("OPENCODE_RUNE_BUNDLE_ASSETS").is_some_and(|v| v == "1");
    let theme_raw = fs::read_to_string(THEME_SRC)?;
    let themes_raw = fs::read_to_string(THEMES_SRC)?;
    let themes_min = strip_json_whitespace(themes_raw.as_bytes());
    let default_oc2 = render_default_oc2(theme_raw.as_bytes(), themes_raw.as_bytes())?;
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    write_if_changed(&out_dir.join("default_oc2.rs"), default_oc2.as_bytes())?;
    if bundle_themes {
        println!("cargo::rustc-cfg=bundle_themes");
        let index = render_themes_index(&themes_min).map_err(|e| format!("themes.json: {e}"))?;
        write_if_changed(&out_dir.join("themes_index.rs"), index.as_bytes())?;
        let profile_dir = out_dir.ancestors().nth(3).ok_or_else(|| {
            format!("could not derive target profile directory from OUT_DIR={}", out_dir.display())
        })?;
        // Leave any existing `themes.min.json` untouched on unbundled builds so sibling cached
        // bundled builds keep their staged file and Cargo never hits an mtime rebuild loop.
        write_if_changed_atomic(&profile_dir.join("themes.min.json"), &themes_min)?;
    } else {
        write_if_changed(&out_dir.join("themes.min.json"), &themes_min)?;
    }
    Ok(())
}
