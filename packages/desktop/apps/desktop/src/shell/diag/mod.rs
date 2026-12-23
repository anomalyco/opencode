//! Desktop host adapter for `opencode-feature-diag` (`features/diag`).
//!
//! Keeps `crate::shell::diag::*` re-exports, kernel slots, `Feature<App>` registration, and `App`
//! forwarding methods in `apps/desktop` over the decoupled feature crate. The opt-in
//! `frame-profile` tab profiler (`tab_profile`) also stays in `apps/desktop` and operates on
//! `App` directly.

mod adapter;
#[cfg(feature = "frame-profile")]
pub(crate) mod tab_profile;

pub use opencode_feature_diag::motion_log;

pub mod capture {
    pub(crate) use super::adapter::DIAG_CAPTURE;
    #[cfg(not(target_arch = "wasm32"))]
    pub use opencode_feature_diag::capture::on_frame_drawn;
    pub use opencode_feature_diag::capture::{on_close, poll};
}

#[cfg(not(target_arch = "wasm32"))]
pub mod viewer {
    #[cfg(feature = "perf-monitor")]
    pub(crate) use super::adapter::CAPTURE_VIEWER;
    pub(crate) use super::adapter::CaptureViewerFeature;
    pub use opencode_feature_diag::viewer::{
        OVERLAY_ID, is_single_external_runecap_for, try_open_dropped_paths,
    };

    pub(crate) fn on_open_files(
        s: &mut crate::App,
        paths: &[std::path::PathBuf],
        tx: &mut rune::Tx,
    ) {
        opencode_feature_diag::viewer::on_open_files(s, paths, tx);
    }
}
