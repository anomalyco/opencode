//! Virtualized diff viewer, state, and in-diff search backed by [`rune_kit::diff`].

pub mod find;
pub(crate) mod highlight;
pub mod overview;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod split_bridge;
pub mod state;
pub mod view;

pub use find::DiffFind;
pub use overview::{BandKind, DiffOverview, OverviewBand, OverviewTick, RAIL_W, RailEvent, RailMode};
pub use state::{ACTIVE_FULL_TEXT_BYTES, DiffDocState, ExpandMode, PreparedDiffDoc, SharedFileDiffs};
pub use view::{DiffViewer, default_file_header};
