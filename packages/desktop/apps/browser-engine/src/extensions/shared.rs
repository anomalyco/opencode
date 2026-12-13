//! Shared pure-Rust extension integrity, manifest, and icon primitives from `crates/browser-extensions`.

#![forbid(unsafe_code)]
#![allow(dead_code, unexpected_cfgs)]

#[path = "../../../../crates/browser-extensions/src/icon.rs"]
pub(super) mod icon;
#[path = "../../../../crates/browser-extensions/src/integrity.rs"]
pub(super) mod integrity;
#[path = "../../../../crates/browser-extensions/src/manifest.rs"]
pub(super) mod manifest;