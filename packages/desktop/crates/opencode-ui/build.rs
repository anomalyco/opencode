//! Minifies `apps/desktop/assets/{theme,themes}.json` and pre-merges the bundled default `oc-2`
//! theme overrides at build time with zero build dependencies.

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
const DEFAULT_THEME_NAME_JSON: &[u8] = b"\"OpenCode\"";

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
    raw_key: &'a [u8],
    raw_val: &'a [u8],
}

struct OwnedEntry {
    key: String,
    raw_key: Vec<u8>,
    raw_val: Vec<u8>,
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
            let raw_key = self.raw_string()?;
            let key = unescape_json_str(raw_key)?;
            self.expect_byte(b':')?;
            let raw_val = self.raw_value()?;
            entries.push(RawEntry { key, raw_key, raw_val });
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

fn find_oc2_modes(themes_src: &[u8]) -> Result<(&[u8], &[u8]), String> {
    let mut scanner = Scanner { src: themes_src, pos: 0 };
    scanner.expect_byte(b'[')?;
    scanner.skip_ws();
    if scanner.peek() == Some(b']') {
        return Err("missing \"oc-2\" entry".to_owned());
    }
    loop {
        let entries = scanner.parse_object()?;
        let id = find_last_val(&entries, "id").map(unescape_json_str).transpose()?;
        if id.as_deref() == Some(DEFAULT_THEME_ID) {
            let light = find_last_val(&entries, "light")
                .ok_or_else(|| "oc-2 entry is missing \"light\"".to_owned())?;
            let dark = find_last_val(&entries, "dark")
                .ok_or_else(|| "oc-2 entry is missing \"dark\"".to_owned())?;
            return Ok((light, dark));
        }
        scanner.skip_ws();
        match scanner.bump() {
            Some(b',') => {}
            Some(b']') => return Err("missing \"oc-2\" entry".to_owned()),
            _ => return Err(format!("expected ',' or ']' at offset {}", scanner.pos)),
        }
    }
}

fn upsert(entries: &mut Vec<OwnedEntry>, key: String, raw_key: &[u8], raw_val: Vec<u8>) {
    if let Some(slot) = entries.iter_mut().find(|entry| entry.key == key) {
        slot.raw_key = raw_key.to_vec();
        slot.raw_val = raw_val;
    } else {
        entries.push(OwnedEntry {
            key,
            raw_key: raw_key.to_vec(),
            raw_val,
        });
    }
}

fn ensure_ascii_hex(section: &str, key: &str, raw_val: &[u8]) -> Result<(), String> {
    if !raw_val.starts_with(b"\"") {
        return Ok(());
    }
    let decoded = unescape_json_str(raw_val).map_err(|e| format!("{section}.{key}: {e}"))?;
    if decoded.starts_with('#') && !decoded.is_ascii() {
        return Err(format!("non-ASCII hex value for {section}.{key}"));
    }
    Ok(())
}

fn encode_object(entries: &[OwnedEntry]) -> Vec<u8> {
    let cap = 2 + entries.iter().map(|e| e.raw_key.len() + e.raw_val.len() + 2).sum::<usize>();
    let mut out = Vec::with_capacity(cap);
    out.push(b'{');
    for (i, entry) in entries.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(&entry.raw_key);
        out.push(b':');
        out.extend_from_slice(&entry.raw_val);
    }
    out.push(b'}');
    out
}

fn merge_mode(section: &str, base_raw: &[u8], overlay_raw: &[u8]) -> Result<Vec<u8>, String> {
    let base = parse_root_object(base_raw).map_err(|e| format!("theme.json {section}: {e}"))?;
    let overlay =
        parse_root_object(overlay_raw).map_err(|e| format!("themes.json oc-2.{section}: {e}"))?;
    let mut merged = Vec::with_capacity(base.len() + overlay.len());
    for entry in base {
        let val = strip_json_whitespace(entry.raw_val);
        ensure_ascii_hex(section, &entry.key, &val)?;
        upsert(&mut merged, entry.key, entry.raw_key, val);
    }
    for entry in overlay {
        if !entry.raw_val.starts_with(b"\"") {
            return Err(format!("themes.json oc-2.{section}.{} must be a string", entry.key));
        }
        ensure_ascii_hex(section, &entry.key, entry.raw_val)?;
        upsert(&mut merged, entry.key, entry.raw_key, entry.raw_val.to_vec());
    }
    Ok(encode_object(&merged))
}

fn merge_theme(base_src: &[u8], themes_src: &[u8]) -> Result<Vec<u8>, String> {
    let base = parse_root_object(base_src).map_err(|e| format!("theme.json: {e}"))?;
    let (oc2_light, oc2_dark) =
        find_oc2_modes(themes_src).map_err(|e| format!("themes.json: {e}"))?;
    let mut out = Vec::with_capacity(base.len() + 1);
    for entry in base {
        let val = strip_json_whitespace(entry.raw_val);
        upsert(&mut out, entry.key, entry.raw_key, val);
    }
    upsert(&mut out, "name".to_owned(), b"\"name\"", DEFAULT_THEME_NAME_JSON.to_vec());
    for (section, overlay) in [("light", oc2_light), ("dark", oc2_dark)] {
        let slot = out
            .iter_mut()
            .find(|entry| entry.key == section)
            .ok_or_else(|| format!("theme.json: missing \"{section}\""))?;
        let merged = merge_mode(section, &slot.raw_val, overlay)?;
        slot.raw_val = merged;
    }
    if let Some(palette) = out.iter().find(|entry| entry.key == "palette")
        && palette.raw_val.starts_with(b"{")
    {
        for entry in
            parse_root_object(&palette.raw_val).map_err(|e| format!("theme.json palette: {e}"))?
        {
            ensure_ascii_hex("palette", &entry.key, entry.raw_val)?;
        }
    }
    Ok(encode_object(&out))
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
    let minified = strip_json_whitespace(theme_raw.as_bytes());
    let themes_min = strip_json_whitespace(themes_raw.as_bytes());
    let merged = merge_theme(theme_raw.as_bytes(), themes_raw.as_bytes())?;
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    write_if_changed(&out_dir.join("theme.min.json"), &minified)?;
    write_if_changed(&out_dir.join("theme_oc2.min.json"), &merged)?;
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
