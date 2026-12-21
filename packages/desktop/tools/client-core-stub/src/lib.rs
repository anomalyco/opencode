#![forbid(unsafe_code)]
//! Public placeholder for the opt-in `anomalyco/client-core-rs` integration.
//!
//! The public checkout resolves only this local empty crate so Cargo metadata and default
//! builds stay network-clean. `scripts/with-client-core.sh` overrides this package with the
//! pinned private core checkout via Cargo's `paths` configuration and enables the
//! `opencode_client_core` cfg in the integrating crates.
