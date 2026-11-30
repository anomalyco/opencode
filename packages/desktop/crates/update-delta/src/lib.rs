//! Binary delta bundle patching (`ocpatch-v1`: `bidiff`/`bipatch` + Zstd) for OpenCode (Rune)
//! desktop updates.
//!
//! Default features compile only the streaming `apply` path so the desktop app carries no
//! suffix-array diff generator. Enable feature `diff` for patch generation and `cli` for the
//! `update-delta` command-line tool used in CI.

#![forbid(unsafe_code)]

pub mod apply;
#[cfg(feature = "diff")]
pub mod diff;
pub mod format;

pub use apply::{ApplyStats, apply_patch, inspect_patch};
#[cfg(feature = "diff")]
pub use diff::{DiffOptions, DiffStats, ReheaderStats, create_patch, reheader_patch};
pub use format::{Entry, FORMAT_NAME, MAGIC, PatchManifest};
