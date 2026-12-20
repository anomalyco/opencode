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
