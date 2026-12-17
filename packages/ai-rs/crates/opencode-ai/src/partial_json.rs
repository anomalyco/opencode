//! Incremental/partial JSON parser for streaming tool arguments.
#![cfg_attr(not(test), allow(dead_code))]
//!
//! Port of `packages/ai/src/protocols/utils/partial-json.ts` (originally adapted from
//! `partial-json-parser-js`, MIT License).

use std::borrow::Cow;

use serde_json::{Map, Number, Value};

/// Bitflags controlling which incomplete JSON constructs [`parse_partial_json`] accepts.
pub mod allow {
    pub const STR: u32 = 0b0000_0000_0001;
    pub const NUM: u32 = 0b0000_0000_0010;
    pub const ARR: u32 = 0b0000_0000_0100;
    pub const OBJ: u32 = 0b0000_0000_1000;
    pub const NULL: u32 = 0b0000_0001_0000;
    pub const BOOL: u32 = 0b0000_0010_0000;
    pub const NAN: u32 = 0b0000_0100_0000;
    pub const INFINITY: u32 = 0b0000_1000_0000;
    pub const NEG_INFINITY: u32 = 0b0001_0000_0000;

    pub const INF: u32 = INFINITY | NEG_INFINITY;
    pub const SPECIAL: u32 = NULL | BOOL | INF | NAN;
    pub const ATOM: u32 = STR | NUM | SPECIAL;
    pub const COLLECTION: u32 = ARR | OBJ;
    pub const ALL: u32 = ATOM | COLLECTION;
}

/// Failure returned by [`parse_partial_json`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PartialJsonError {
    #[error("{0}")]
    Empty(String),
    #[error("{0}")]
    Partial(String),
    #[error("{0}")]
    Malformed(String),
}

/// Repair invalid string escapes and raw ASCII control characters (`<= 0x1f`) inside JSON strings.
///
/// Borrows `input` when it needs no repair.
pub fn repair_json(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut repaired: Option<String> = None;
    let mut copied = 0;
    let mut quoted = false;
    let mut index = 0;

    while index < bytes.len() {
        let b = bytes[index];
        if !quoted {
            quoted = b == b'"';
            index += 1;
            continue;
        }
        let replacement = match b {
            b'"' => {
                quoted = false;
                None
            }
            b'\\' => {
                let next = bytes.get(index + 1).copied();
                if next == Some(b'u')
                    && bytes
                        .get(index + 2..index + 6)
                        .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
                {
                    index += 6;
                    continue;
                }
                if matches!(
                    next,
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' | b'u')
                ) {
                    index += 2;
                    continue;
                }
                Some(Cow::Borrowed("\\\\"))
            }
            0x00..=0x1f => Some(Cow::Owned(format!("\\u{b:04x}"))),
            _ => None,
        };
        if let Some(replacement) = replacement {
            let out = repaired.get_or_insert_with(|| String::with_capacity(input.len() + 8));
            out.push_str(&input[copied..index]);
            out.push_str(&replacement);
            copied = index + 1;
        }
        index += 1;
    }

    match repaired {
        Some(mut out) => {
            out.push_str(&input[copied..]);
            Cow::Owned(out)
        }
        None => Cow::Borrowed(input),
    }
}

/// Parse complete or incomplete JSON, restricted by `allow_partial` bitflags.
pub fn parse_partial_json(
    json_string: &str,
    allow_partial: u32,
) -> std::result::Result<Value, PartialJsonError> {
    let input = json_string.trim();
    if input.is_empty() {
        return Err(PartialJsonError::Empty(format!("{json_string} is empty")));
    }
    if let Ok(val) = serde_json::from_str::<Value>(input) {
        return Ok(val);
    }

    let repaired = repair_json(input);
    let changed = matches!(repaired, Cow::Owned(_));
    if changed && let Ok(val) = serde_json::from_str::<Value>(&repaired) {
        return Ok(val);
    }

    match Parser::new(input, allow_partial).parse_any() {
        Ok(val) => Ok(val),
        Err(err) => {
            if changed {
                Parser::new(&repaired, allow_partial).parse_any()
            } else {
                Err(err)
            }
        }
    }
}

const MAX_NESTING_DEPTH: usize = 128;

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    index: usize,
    allow: u32,
    depth: usize,
    depth_exceeded: bool,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, allow: u32) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            index: 0,
            allow,
            depth: 0,
            depth_exceeded: false,
        }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.index..]
    }

    fn skip_blank(&mut self) {
        while self.index < self.bytes.len()
            && matches!(self.bytes[self.index], b' ' | b'\n' | b'\r' | b'\t')
        {
            self.index += 1;
        }
    }

    fn mark_partial(&self, message: &str) -> PartialJsonError {
        PartialJsonError::Partial(format!("{message} at position {}", self.index))
    }

    fn mark_malformed(&self, message: &str) -> PartialJsonError {
        PartialJsonError::Malformed(format!("{message} at position {}", self.index))
    }

    fn parse_any(&mut self) -> std::result::Result<Value, PartialJsonError> {
        self.skip_blank();
        if self.index >= self.bytes.len() {
            return Err(self.mark_partial("Unexpected end of input"));
        }
        match self.bytes[self.index] {
            b'"' => self.parse_str().map(Value::String),
            b'{' => self.parse_obj().map(Value::Object),
            b'[' => self.parse_arr().map(Value::Array),
            _ => {
                let rem = self.rest();
                if rem.starts_with("null")
                    || (self.allow & allow::NULL != 0 && rem.len() < 4 && "null".starts_with(rem))
                {
                    self.index = (self.index + 4).min(self.bytes.len());
                    return Ok(Value::Null);
                }
                if rem.starts_with("true")
                    || (self.allow & allow::BOOL != 0 && rem.len() < 4 && "true".starts_with(rem))
                {
                    self.index = (self.index + 4).min(self.bytes.len());
                    return Ok(Value::Bool(true));
                }
                if rem.starts_with("false")
                    || (self.allow & allow::BOOL != 0 && rem.len() < 5 && "false".starts_with(rem))
                {
                    self.index = (self.index + 5).min(self.bytes.len());
                    return Ok(Value::Bool(false));
                }
                self.parse_num()
            }
        }
    }

    fn parse_str(&mut self) -> std::result::Result<String, PartialJsonError> {
        if self.bytes.get(self.index) != Some(&b'"') {
            return Err(self.mark_malformed("Expected string literal"));
        }
        let start = self.index;
        let mut escape = false;
        self.index += 1; // opening '"'

        while self.index < self.bytes.len() {
            let b = self.bytes[self.index];
            if b == b'"' && !escape {
                break;
            }
            if b == b'\\' {
                escape = !escape;
            } else {
                escape = false;
            }
            self.index += 1;
        }

        if self.index < self.bytes.len() && self.bytes[self.index] == b'"' {
            let end = self.index + 1;
            self.index = end;
            let raw = &self.src[start..end];
            return serde_json::from_str::<String>(raw)
                .map_err(|err| self.mark_malformed(&err.to_string()));
        }

        if self.allow & allow::STR != 0 {
            let slice_end = if escape && self.index > start + 1 {
                self.index - 1
            } else {
                self.index
            };
            let candidate = format!("{}\"", &self.src[start..slice_end]);
            if let Ok(decoded) = serde_json::from_str::<String>(&candidate) {
                return Ok(decoded);
            }
            if let Some(last_bs) = self.src[start..slice_end].rfind('\\') {
                let fallback = format!("{}\"", &self.src[start..start + last_bs]);
                if let Ok(decoded) = serde_json::from_str::<String>(&fallback) {
                    return Ok(decoded);
                }
            }
            return Err(self.mark_malformed("Invalid partial string literal"));
        }

        Err(self.mark_partial("Unterminated string literal"))
    }

    fn parse_obj(&mut self) -> std::result::Result<Map<String, Value>, PartialJsonError> {
        if self.depth >= MAX_NESTING_DEPTH {
            self.depth_exceeded = true;
            return Err(self.mark_malformed("Maximum nesting depth exceeded"));
        }
        self.depth += 1;
        let result = self.parse_obj_inner();
        self.depth -= 1;
        result
    }

    fn parse_obj_inner(&mut self) -> std::result::Result<Map<String, Value>, PartialJsonError> {
        self.index += 1; // '{'
        self.skip_blank();
        let mut object = Map::new();

        while self.index < self.bytes.len() && self.bytes[self.index] != b'}' {
            self.skip_blank();
            if self.index >= self.bytes.len() {
                if self.allow & allow::OBJ != 0 {
                    return Ok(object);
                }
                return Err(self.mark_partial("Expected '}' at end of object"));
            }
            let key = match self.parse_str() {
                Ok(k) => k,
                Err(_) if !self.depth_exceeded && self.allow & allow::OBJ != 0 => {
                    return Ok(object);
                }
                Err(err) => return Err(err),
            };
            self.skip_blank();
            if self.index >= self.bytes.len() {
                if self.allow & allow::OBJ != 0 {
                    return Ok(object);
                }
                return Err(self.mark_partial("Expected ':' after object key"));
            }
            if self.bytes[self.index] != b':' {
                if self.allow & allow::OBJ != 0 {
                    return Ok(object);
                }
                return Err(self.mark_malformed("Expected ':' after object key"));
            }
            self.index += 1; // ':'
            match self.parse_any() {
                Ok(val) => {
                    object.insert(key, val);
                }
                Err(_) if !self.depth_exceeded && self.allow & allow::OBJ != 0 => {
                    return Ok(object);
                }
                Err(err) => return Err(err),
            }
            self.skip_blank();
            if self.index < self.bytes.len() && self.bytes[self.index] == b',' {
                self.index += 1;
            }
        }

        if self.index >= self.bytes.len() {
            if self.allow & allow::OBJ != 0 {
                return Ok(object);
            }
            return Err(self.mark_partial("Expected '}' at end of object"));
        }

        self.index += 1; // '}'
        Ok(object)
    }

    fn parse_arr(&mut self) -> std::result::Result<Vec<Value>, PartialJsonError> {
        if self.depth >= MAX_NESTING_DEPTH {
            self.depth_exceeded = true;
            return Err(self.mark_malformed("Maximum nesting depth exceeded"));
        }
        self.depth += 1;
        let result = self.parse_arr_inner();
        self.depth -= 1;
        result
    }

    fn parse_arr_inner(&mut self) -> std::result::Result<Vec<Value>, PartialJsonError> {
        self.index += 1; // '['
        let mut array = Vec::new();
        self.skip_blank();

        while self.index < self.bytes.len() && self.bytes[self.index] != b']' {
            match self.parse_any() {
                Ok(val) => array.push(val),
                Err(_) if !self.depth_exceeded && self.allow & allow::ARR != 0 => return Ok(array),
                Err(err) => return Err(err),
            }
            self.skip_blank();
            if self.index < self.bytes.len() && self.bytes[self.index] == b',' {
                self.index += 1;
                self.skip_blank();
            }
        }

        if self.index >= self.bytes.len() {
            if self.allow & allow::ARR != 0 {
                return Ok(array);
            }
            return Err(self.mark_partial("Expected ']' at end of array"));
        }

        self.index += 1; // ']'
        Ok(array)
    }

    fn parse_num(&mut self) -> std::result::Result<Value, PartialJsonError> {
        if self.index == 0 {
            if self.src == "-" {
                return Err(self.mark_malformed("Not sure what '-' is"));
            }
            if let Ok(num) = serde_json::from_str::<Number>(self.src) {
                self.index = self.bytes.len();
                return Ok(Value::Number(num));
            }
            if self.allow & allow::NUM != 0
                && let Some(pos) = self.src.rfind(['e', 'E'])
                && let Ok(num) = serde_json::from_str::<Number>(&self.src[..pos])
            {
                self.index = self.bytes.len();
                return Ok(Value::Number(num));
            }
            return Err(self.mark_malformed("Invalid number literal"));
        }

        let start = self.index;
        if self.bytes[self.index] == b'-' {
            self.index += 1;
        }
        while self.index < self.bytes.len() && !matches!(self.bytes[self.index], b',' | b']' | b'}')
        {
            self.index += 1;
        }
        if self.index == self.bytes.len() && (self.allow & allow::NUM == 0) {
            return Err(self.mark_partial("Unterminated number literal"));
        }

        let token = self.src[start..self.index].trim();
        if let Ok(num) = serde_json::from_str::<Number>(token) {
            return Ok(Value::Number(num));
        }
        if token == "-" {
            return Err(self.mark_partial("Not sure what '-' is"));
        }
        if let Some(pos) = token.rfind(['e', 'E'])
            && let Ok(num) = serde_json::from_str::<Number>(&token[..pos])
        {
            return Ok(Value::Number(num));
        }
        Err(self.mark_malformed("Invalid number literal"))
    }
}
