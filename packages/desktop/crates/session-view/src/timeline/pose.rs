//! Threshold constants for the session timeline (`rune#6503`).

/// Distance from the timeline's top edge (points) at which older history pages begin loading
/// (`El::on_near_top_if`), matching `apps/desktop/src/session/pages/mod.rs`.
pub const NEAR_TOP_PT: f32 = 200.0;
