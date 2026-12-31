//! Zero-dependency RFC 8259 parser for schema-hashed dense web locale catalogs emitted by
//! `scripts/web-i18n.mjs`: `["<fnv1a64_hex16>", <bootMap>, [<string|null|run>, ...]]`.

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;
const MAX_SKIP_DEPTH: usize = 16;
const MISSING_SPAN: [u8; 8] = [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0];

const fn keys_hash_hex(keys: &[&str]) -> [u8; 16] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hash = FNV_OFFSET_BASIS;
    let mut i = 0;
    while i < keys.len() {
        let mut bytes = keys[i].as_bytes();
        while let &[b0, b1, b2, b3, ref rest @ ..] = bytes {
            hash = (hash ^ b0 as u64).wrapping_mul(FNV_PRIME);
            hash = (hash ^ b1 as u64).wrapping_mul(FNV_PRIME);
            hash = (hash ^ b2 as u64).wrapping_mul(FNV_PRIME);
            hash = (hash ^ b3 as u64).wrapping_mul(FNV_PRIME);
            bytes = rest;
        }
        while let &[byte, ref rest @ ..] = bytes {
            hash = (hash ^ byte as u64).wrapping_mul(FNV_PRIME);
            bytes = rest;
        }
        hash = (hash ^ 0xff).wrapping_mul(FNV_PRIME);
        i += 1;
    }
    let mut out = [0u8; 16];
    let mut k = 0;
    while k < 16 {
        out[k] = HEX[((hash >> ((15 - k) * 4)) & 0x0f) as usize];
        k += 1;
    }
    out
}

const KEYS_HASH_BYTES: [u8; 16] = keys_hash_hex(crate::KEYS);

/// Lowercase 16-hex-digit FNV-1a-64 digest of `crate::KEYS` (each key followed by `0xff`), matching
/// the schema tag emitted by `scripts/web-i18n.mjs`.
pub(crate) const KEYS_HASH_HEX: &str = match core::str::from_utf8(&KEYS_HASH_BYTES) {
    Ok(s) => s,
    Err(_) => panic!("hex digits are valid ASCII"),
};

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> { self.bytes.get(self.pos).copied() }

    fn skip_ws(&mut self) {
        while self.bytes.get(self.pos).is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), String> {
        self.skip_ws();
        if self.peek() != Some(expected) {
            return Err(format!("expected '{}' at byte {}", expected as char, self.pos));
        }
        self.pos += 1;
        Ok(())
    }

    fn expect_bytes(&mut self, literal: &[u8]) -> Result<(), String> {
        let tail = self.bytes.get(self.pos..).ok_or_else(|| "unexpected end of JSON".to_owned())?;
        if !tail.starts_with(literal) { return Err(format!("unexpected JSON token at byte {}", self.pos)); }
        self.pos += literal.len();
        Ok(())
    }

    fn next_step(&mut self, close: u8) -> Result<bool, String> {
        self.skip_ws();
        match self.peek() {
            Some(b',') => { self.pos += 1; Ok(true) }
            Some(b) if b == close => { self.pos += 1; Ok(false) }
            _ => Err(format!("expected ',' or '{}' at byte {}", close as char, self.pos)),
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let mut value = 0u16;
        for _ in 0..4 {
            let b = self.peek().ok_or_else(|| "truncated unicode escape".to_owned())?;
            let digit = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return Err(format!("invalid hex digit at byte {}", self.pos)),
            };
            self.pos += 1;
            value = (value << 4) | u16::from(digit);
        }
        Ok(value)
    }

    fn parse_escape(&mut self) -> Result<char, String> {
        let esc = self.peek().ok_or_else(|| "truncated escape sequence".to_owned())?;
        self.pos += 1;
        match esc {
            b'"' => Ok('"'),
            b'\\' => Ok('\\'),
            b'/' => Ok('/'),
            b'b' => Ok('\x08'),
            b'f' => Ok('\x0c'),
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'u' => {
                let code = self.parse_hex4()?;
                let scalar = if (0xd800..=0xdbff).contains(&code) {
                    self.expect_bytes(b"\\u").map_err(|_| "unpaired high surrogate".to_owned())?;
                    let low = self.parse_hex4()?;
                    if !(0xdc00..=0xdfff).contains(&low) { return Err("invalid low surrogate".to_owned()); }
                    0x1_0000 + ((u32::from(code) - 0xd800) << 10) + (u32::from(low) - 0xdc00)
                } else if (0xdc00..=0xdfff).contains(&code) {
                    return Err("unpaired low surrogate".to_owned());
                } else {
                    u32::from(code)
                };
                char::from_u32(scalar).ok_or_else(|| "invalid unicode scalar".to_owned())
            }
            _ => Err(format!("invalid escape at byte {}", self.pos - 1)),
        }
    }

    fn parse_string_into(&mut self, mut out: Option<&mut String>) -> Result<(), String> {
        self.expect_byte(b'"')?;
        let mut run_start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b'"' || b == b'\\' {
                if let Some(buf) = out.as_deref_mut() {
                    buf.push_str(self.src.get(run_start..self.pos).ok_or_else(|| "invalid UTF-8 boundary".to_owned())?);
                }
                self.pos += 1;
                if b == b'"' { return Ok(()); }
                let ch = self.parse_escape()?;
                if let Some(buf) = out.as_deref_mut() { buf.push(ch); }
                run_start = self.pos;
                continue;
            }
            if b < 0x20 { return Err(format!("unescaped control character at byte {}", self.pos)); }
            self.pos += 1;
        }
        Err("unterminated JSON string".to_owned())
    }

    fn skip_digits(&mut self) -> bool {
        let start = self.pos;
        while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) { self.pos += 1; }
        self.pos > start
    }

    fn parse_run(&mut self, first: u8) -> Result<usize, String> {
        let mut run = usize::from(first - b'0');
        self.pos += 1;
        while let Some(b) = self.peek().filter(u8::is_ascii_digit) {
            run = run
                .checked_mul(10)
                .and_then(|n| n.checked_add(usize::from(b - b'0')))
                .ok_or_else(|| "fallback run count overflow".to_owned())?;
            self.pos += 1;
        }
        Ok(run)
    }

    fn skip_number(&mut self) -> Result<(), String> {
        if self.peek() == Some(b'-') { self.pos += 1; }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => { self.skip_digits(); }
            _ => return Err(format!("invalid JSON number at byte {}", self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.skip_digits() { return Err(format!("invalid JSON fraction at byte {}", self.pos)); }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) { self.pos += 1; }
            if !self.skip_digits() { return Err(format!("invalid JSON exponent at byte {}", self.pos)); }
        }
        Ok(())
    }

    fn skip_value(&mut self, depth: usize) -> Result<(), String> {
        if depth > MAX_SKIP_DEPTH { return Err("JSON nesting too deep".to_owned()); }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => self.parse_string_into(None),
            Some(b @ (b'{' | b'[')) => {
                let object = b == b'{';
                let close = if object { b'}' } else { b']' };
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(close) { self.pos += 1; return Ok(()); }
                loop {
                    if object { self.parse_string_into(None)?; self.expect_byte(b':')?; }
                    self.skip_value(depth + 1)?;
                    if !self.next_step(close)? { return Ok(()); }
                }
            }
            Some(b't') => self.expect_bytes(b"true"),
            Some(b'f') => self.expect_bytes(b"false"),
            Some(b'n') => self.expect_bytes(b"null"),
            Some(b'-' | b'0'..=b'9') => self.skip_number(),
            _ => Err(format!("unexpected JSON value at byte {}", self.pos)),
        }
    }
}

fn push_missing(spans: &mut Vec<u8>, count: usize) {
    for _ in 0..count {
        spans.extend_from_slice(&MISSING_SPAN);
    }
}

/// Parses a dense web locale tuple `["<fnv1a64_hex16>", <boot>, [<string|null|run>, ...]]` into
/// the `(text, spans)` buffers expected by `rune_i18n::Catalog::load_blob_owned`, expanding
/// positive integer `run` gaps, legacy `null` entries, and elided trailing slots into missing
/// `(u32::MAX, 0)` spans.
pub(crate) fn parse_dense_catalog(json: &str, expected_hash: &str, key_count: usize) -> Result<(String, Vec<u8>), String> {
    let mut parser = Parser { src: json, bytes: json.as_bytes(), pos: 0 };
    parser.expect_byte(b'[')?;
    let mut hash = String::with_capacity(expected_hash.len());
    parser.parse_string_into(Some(&mut hash))?;
    if hash != expected_hash { return Err("catalog schema hash mismatch".to_owned()); }
    parser.expect_byte(b',')?;
    parser.skip_value(0)?;
    parser.expect_byte(b',')?;
    parser.expect_byte(b'[')?;
    let mut text = String::with_capacity(json.len().saturating_sub(parser.pos));
    let mut spans = Vec::with_capacity(key_count.checked_mul(8).ok_or_else(|| "catalog key count overflow".to_owned())?);
    let mut count = 0usize;
    parser.skip_ws();
    if parser.peek() == Some(b']') {
        parser.pos += 1;
    } else {
        loop {
            let remaining = key_count - count;
            if remaining == 0 { return Err("catalog array exceeds expected key count".to_owned()); }
            parser.skip_ws();
            match parser.peek() {
                Some(b'n') => {
                    parser.expect_bytes(b"null")?;
                    push_missing(&mut spans, 1);
                    count += 1;
                }
                Some(first @ b'1'..=b'9') => {
                    let run = parser.parse_run(first)?;
                    if run > remaining { return Err("catalog array exceeds expected key count".to_owned()); }
                    push_missing(&mut spans, run);
                    count += run;
                }
                Some(b'"') => {
                    let start = u32::try_from(text.len()).ok().filter(|&n| n != u32::MAX).ok_or_else(|| "catalog text too large".to_owned())?;
                    parser.parse_string_into(Some(&mut text))?;
                    let len = u32::try_from(text.len() - start as usize).map_err(|_| "catalog text too large".to_owned())?;
                    spans.extend_from_slice(&start.to_le_bytes());
                    spans.extend_from_slice(&len.to_le_bytes());
                    count += 1;
                }
                _ => return Err("expected string, null, or positive integer in catalog array".to_owned()),
            }
            if !parser.next_step(b']')? { break; }
        }
    }
    push_missing(&mut spans, key_count - count);
    parser.expect_byte(b']')?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() { return Err("trailing data after dense catalog".to_owned()); }
    Ok((text, spans))
}
