//! The engine-agnostic OpenCode plugin contract.
//!
//! `contract.json` is the single source of truth. `cargo run -p opencode-plugin-spec -- --write`
//! generates from it:
//!
//! - `plugins/opencode.d.ts`, `plugins/types/*.d.ts` and `plugins/tsconfig.json` for TypeScript / VS Code IntelliSense,
//! - `plugins/plugin.schema.json` for plugin.toml,
//! - `crates/opencode-plugin-spec/docs/api.md`,
//! - this crate's generated types: semantic tokens, enums, records, the `ui.*` node
//!   vocabulary and the registry of contributions, services and events.
//!
//! Nothing here knows Rune, a JavaScript runtime or the app: a host decodes plugin values with serde
//! and the node tables, and maps tokens and nodes to its own engine.

#![forbid(unsafe_code)]

use std::fmt;

use serde::de::{Deserializer, Error, Unexpected, Visitor};

mod color;
mod generated;
pub mod lenient;
mod macros;
mod props;
mod service;
mod version;

pub use color::ColorSpec;
pub use generated::*;
pub use macros::Record;
pub use props::{PropSpec, PropType, PropsSpec};
pub use service::{FieldSpec, MethodSpec, ParamSpec, ServiceSpec, SignalSpec, method_half_error, service_half_error};
pub use version::{Compat, ContractVersion};

/// Computes exclusive byte end offsets for each variant in a `", "`-joined `string_enum!` pool.
#[doc(hidden)]
pub const fn string_enum_ends<const N: usize>(items: &[&str; N]) -> [u16; N] {
    let mut ends = [0u16; N];
    let (mut pos, mut i) = (0usize, 0usize);
    while i < N {
        if i > 0 {
            pos += 2;
        }
        pos += items[i].len();
        assert!(pos <= u16::MAX as usize, "string_enum! table exceeds u16::MAX");
        ends[i] = pos as u16;
        i += 1;
    }
    ends
}

/// Returns variant `idx` from a `", "`-joined `string_enum!` pool.
#[doc(hidden)]
#[inline(never)]
pub fn string_enum_str(values: &'static str, ends: &[u16], idx: usize) -> &'static str {
    let Some(&end) = ends.get(idx) else {
        return "";
    };
    let start = if idx == 0 { 0 } else { usize::from(ends[idx - 1]) + 2 };
    values.get(start..usize::from(end)).unwrap_or("")
}

/// Returns the variant index matching `s` in a `", "`-joined `string_enum!` pool.
#[doc(hidden)]
#[inline(never)]
pub fn parse_string_enum(values: &str, ends: &[u16], s: &str) -> Option<usize> {
    let want = s.as_bytes();
    let raw = values.as_bytes();
    let mut start = 0usize;
    for (i, &end_u16) in ends.iter().enumerate() {
        let end = usize::from(end_u16);
        if end.saturating_sub(start) == want.len() && raw.get(start..end) == Some(want) {
            return Some(i);
        }
        start = end + 2;
    }
    None
}

/// Returns whether `key` is present in NUL-terminated `keys` or `callbacks`.
#[doc(hidden)]
#[inline(never)]
pub fn knows_record_key(keys: &str, callbacks: &[&str], key: &str) -> bool {
    (!key.as_bytes().contains(&0) && keys.split_terminator('\0').any(|k| k == key)) || callbacks.contains(&key)
}

struct StringEnumVisitor {
    name: &'static str,
    values: &'static str,
    ends: &'static [u16],
}

impl Visitor<'_> for StringEnumVisitor {
    type Value = Result<usize, String>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }

    fn visit_str<E: Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(parse_string_enum(self.values, self.ends, v).ok_or_else(|| unknown_enum_variant(self.name, v, self.values)))
    }

    fn visit_bytes<E: Error>(self, v: &[u8]) -> Result<Self::Value, E> {
        match std::str::from_utf8(v) {
            Ok(s) => self.visit_str(s),
            Err(_) => Err(E::invalid_value(Unexpected::Bytes(v), &self)),
        }
    }
}

#[cold]
#[inline(never)]
fn unknown_enum_variant(name: &'static str, got: &str, expected: &'static str) -> String {
    format!("unknown {name} `{got}`, expected one of: {expected}")
}

/// Shared `Deserialize` entry point called by `string_enum!` expansions so every enum shares one
/// non-generic serde visitor per deserializer type.
#[doc(hidden)]
#[inline(never)]
pub fn deserialize_string_enum<'de, D: Deserializer<'de>>(
    deserializer: D,
    name: &'static str,
    values: &'static str,
    ends: &'static [u16],
) -> Result<usize, D::Error> {
    deserializer.deserialize_str(StringEnumVisitor { name, values, ends })?.map_err(D::Error::custom)
}

/// The files an author's editor needs, by path relative to a plugins folder, for
/// `opencode-desktop --write-plugin-types <dir>`.
#[cfg(not(target_arch = "wasm32"))]
pub const AUTHOR_FILES: &[(&str, &str)] = &[
    ("tsconfig.json", include_str!("../../../plugins/tsconfig.json")),
    ("opencode.d.ts", include_str!("../../../plugins/opencode.d.ts")),
    ("types/ui.d.ts", include_str!("../../../plugins/types/ui.d.ts")),
    ("types/plugin.d.ts", include_str!("../../../plugins/types/plugin.d.ts")),
    ("plugin.schema.json", include_str!("../../../plugins/plugin.schema.json")),
];
