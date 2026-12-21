//! Headless runtime primitives and explicit state machines shared across OpenCode Rune hosts.
//!
//! Kept strictly free of UI widgets, `rune::El`/`Cx`/`Color`, `session-view`, and storage
//! backends so desktop, web (`wasm32`), and embedded hosts can share the exact same domain
//! transitions and multi-server runtime structures.

#![forbid(unsafe_code)]

pub mod catalog;
pub mod composer_mode;
pub mod detail;
pub mod draft;
pub mod idle;
pub mod machines;
pub mod pairing;
pub mod pins;
pub mod recent_page;
pub mod saved_list;
pub mod sections;
pub mod server_machine;
pub mod session_cost;
pub mod transcript_edits;
pub mod types;
pub mod window;

#[cfg(opencode_client_core)]
pub use opencode_client_core as client_core;

pub use catalog::{Catalog, CatalogEpochs, CostDelta, RowPush};
pub use draft::{DehydratedFile, Entry, SavedDraft};
pub use types::{
    ContextFile, DockPlacement, NotifyKind, NotifyKinds, SendResult, TabStatus, TabSummary,
    ZOOM_LEVELS, ZOOM_MAX, ZOOM_MIN, step_zoom,
};
