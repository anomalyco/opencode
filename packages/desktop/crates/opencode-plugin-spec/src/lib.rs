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

struct StringEnumVisitor {
    name: &'static str,
    expected: &'static [&'static str],
    parse: fn(&str) -> Option<usize>,
}

impl Visitor<'_> for StringEnumVisitor {
    type Value = Result<usize, String>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }

    fn visit_str<E: Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok((self.parse)(v).ok_or_else(|| unknown_enum_variant(self.name, v, self.expected)))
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
fn unknown_enum_variant(name: &'static str, got: &str, expected: &'static [&'static str]) -> String {
    format!("unknown {name} `{got}`, expected one of: {}", expected.join(", "))
}

/// Shared `Deserialize` entry point called by `string_enum!` expansions so every enum shares one
/// non-generic serde visitor per deserializer type.
#[doc(hidden)]
#[inline(never)]
pub fn deserialize_string_enum<'de, D: Deserializer<'de>>(
    deserializer: D,
    name: &'static str,
    expected: &'static [&'static str],
    parse: fn(&str) -> Option<usize>,
) -> Result<usize, D::Error> {
    deserializer.deserialize_str(StringEnumVisitor { name, expected, parse })?.map_err(D::Error::custom)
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
