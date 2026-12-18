//! Desktop diagnostics shim (`capture`, `motion_log`, `viewer`, and `frame-profile` `tab_profile`).
//!
//! All diagnostic logic is decoupled behind [`host::DiagHost`] for extraction into
//! `features/diag`; this module and [`adapter`] preserve existing `crate::shell::diag::*` paths,
//! kernel slots, `Feature<App>` registration, and `App` methods for desktop callers.

mod adapter;
pub mod host;
pub mod motion_log;

#[path = "capture/mod.rs"]
mod capture_impl;
#[cfg(feature = "frame-profile")]
#[path = "tab_profile.rs"]
mod tab_profile_impl;
#[cfg(not(target_arch = "wasm32"))]
#[path = "viewer/mod.rs"]
mod viewer_impl;

pub mod capture {
    pub(crate) use super::adapter::DIAG_CAPTURE;
    pub use super::capture_impl::{DiagCapture, on_close, poll};
    #[cfg(not(target_arch = "wasm32"))]
    pub use super::capture_impl::{
        cancel_inspect, has_active_inspect, inspect_diagnostic_capture, on_frame_drawn,
        save_diagnostic_capture,
    };
}

#[cfg(not(target_arch = "wasm32"))]
pub mod viewer {
    #[cfg(feature = "perf-monitor")]
    pub(crate) use super::adapter::CAPTURE_VIEWER;
    pub(crate) use super::adapter::CaptureViewerFeature;
    pub use super::viewer_impl::{
        CaptureViewerSlot, OVERLAY_ID, close, is_single_external_runecap_for, key, layer, on_close,
        open_bytes, open_bytes_with_focus, open_picker, poll, try_open_dropped_paths,
    };

    pub(crate) fn on_open_files(
        s: &mut crate::App,
        paths: &[std::path::PathBuf],
        tx: &mut rune::Tx,
    ) {
        super::viewer_impl::on_open_files(s, paths, tx);
    }
}

#[cfg(feature = "frame-profile")]
pub(crate) mod tab_profile {
    pub(crate) use super::adapter::run_tab_profile as run;
    pub(crate) use super::tab_profile_impl::scope;
}
