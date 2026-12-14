//! Thin workspace re-export of `rune_update::delta` preserving `ocpatch-v1` constants and the
//! `update-delta` CLI used by release workflows.

#![forbid(unsafe_code)]

pub use rune_update::delta::*;
pub use rune_update::model::PatchFormat;

/// Legacy OpenCode delta wire format identifier (`"ocpatch-v1"`).
pub const FORMAT_NAME: &str = rune_update::delta::OC_FORMAT_NAME;
/// Legacy OpenCode delta 8-byte header magic (`b"OCPTCH01"`).
pub const MAGIC: &[u8; 8] = rune_update::delta::OC_MAGIC;
