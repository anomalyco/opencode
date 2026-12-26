//! Desktop host adapter for `opencode-feature-export-logs` (`features/export-logs`).
//!
//! Writes a strictly anonymized `opencode-debug-<UTC>.zip` into Downloads (`Help › Export Logs…`)
//! with structured diagnostics, redacted last-24h logs, allowlisted updater apply logs, and
//! `manifest.json`, then reveals the archive in the OS file manager with toast feedback. On
//! `wasm32`, exposes zero-sized no-op stubs without pulling in the native feature crate.

#![forbid(unsafe_code)]

mod adapter;

pub(crate) use adapter::{EXPORT_LOGS, poll};
