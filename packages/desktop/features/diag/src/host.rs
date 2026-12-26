//! Object-safe host boundary and pure-data DTOs for diagnostic capture, offline capture viewing,
//! and live motion logging.
//!
//! The opt-in `frame-profile` tab profiler (`tab_profile.rs`) is a desktop benchmark that stays
//! in `apps/desktop` alongside `adapter.rs` and `mod.rs` rather than crossing `DiagHost`.
//!
//! All non-view helpers operate on `&dyn DiagHost` / `&mut dyn DiagHost`. Thin generic
//! `H: DiagHost + 'static` bounds appear only at `rune::El`, `Cx<H>`, `Runtime<H>`, and
//! `CaptureViewer::view` edges.

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use opencode_kernel::{AppEnv, AppFeedback, AppOverlays};
#[cfg(not(target_arch = "wasm32"))]
use rune::{FileDialogOptions, FileDialogResult, Tx, Waker};

#[cfg(not(target_arch = "wasm32"))]
use super::capture::DiagCapture;
#[cfg(not(target_arch = "wasm32"))]
use super::motion_log::Events;
#[cfg(not(target_arch = "wasm32"))]
use super::viewer::CaptureViewerSlot;

/// Callback invoked on the UI thread when a native open- or save-file dialog completes.
#[cfg(not(target_arch = "wasm32"))]
pub type FileDialogDone = Box<dyn FnOnce(&mut dyn DiagHost, FileDialogResult, &mut Tx)>;

/// Build provenance stamped into `.runecap` v1 capture metadata by the host application.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
pub struct BuildIdentity {
    pub version: &'static str,
    pub channel: &'static str,
    pub commit: Option<&'static str>,
}

/// Object-safe host boundary for diagnostic `capture`, `viewer`, and `motion_log`.
pub trait DiagHost: AppEnv + AppFeedback + AppOverlays {
    // --- Shared window & dialog hooks ---

    /// Clones the raw window waker (tracked), without persistence-tick wrapping.
    #[cfg(not(target_arch = "wasm32"))]
    fn diag_waker(&self) -> Option<Waker>;

    /// Clones the raw window waker without creating a reactive subscription (for `on_frame_drawn`).
    #[cfg(not(target_arch = "wasm32"))]
    fn diag_waker_untracked(&self) -> Option<Waker>;

    /// Default starting folder for `.runecap` open/save file dialogs (Downloads, falling back to Logs).
    #[cfg(not(target_arch = "wasm32"))]
    fn capture_dialog_dir(&self) -> Option<PathBuf>;

    #[cfg(not(target_arch = "wasm32"))]
    fn window_hidden(&self) -> bool;

    #[cfg(not(target_arch = "wasm32"))]
    fn window_is_settings(&self) -> bool;

    // --- Diagnostic capture slot & feedback ---

    #[cfg(not(target_arch = "wasm32"))]
    fn capture_untracked(&self) -> Option<&DiagCapture>;

    #[cfg(not(target_arch = "wasm32"))]
    fn capture_try_mut(&mut self) -> Option<&mut DiagCapture>;

    #[cfg(not(target_arch = "wasm32"))]
    fn capture_or_default_mut(&mut self) -> &mut DiagCapture;

    #[cfg(not(target_arch = "wasm32"))]
    fn build_identity(&self) -> BuildIdentity;

    #[cfg(not(target_arch = "wasm32"))]
    fn toast_waiting(&mut self, title: &str) -> u64;

    #[cfg(not(target_arch = "wasm32"))]
    fn toast_noted(&mut self, title: String, description: String) -> u64;

    #[cfg(not(target_arch = "wasm32"))]
    fn toast_saved_reveal(
        &mut self,
        title: String,
        description: String,
        reveal_label: String,
        path: PathBuf,
    );

    #[cfg(not(target_arch = "wasm32"))]
    fn toast_dismiss(&mut self, id: u64);

    #[cfg(not(target_arch = "wasm32"))]
    fn save_file_dialog(
        &mut self,
        options: FileDialogOptions,
        tx: &mut Tx,
        on_done: FileDialogDone,
    );

    // --- Offline capture viewer slot & hooks ---

    #[cfg(not(target_arch = "wasm32"))]
    fn viewer(&self) -> &CaptureViewerSlot;

    #[cfg(not(target_arch = "wasm32"))]
    fn viewer_untracked(&self) -> &CaptureViewerSlot;

    #[cfg(not(target_arch = "wasm32"))]
    fn viewer_mut(&mut self) -> &mut CaptureViewerSlot;

    #[cfg(not(target_arch = "wasm32"))]
    fn viewer_try_mut(&mut self) -> Option<&mut CaptureViewerSlot>;

    #[cfg(not(target_arch = "wasm32"))]
    fn open_file_dialog(
        &mut self,
        options: FileDialogOptions,
        tx: &mut Tx,
        on_done: FileDialogDone,
    );

    #[cfg(not(target_arch = "wasm32"))]
    fn blur_composer(&mut self);

    #[cfg(not(target_arch = "wasm32"))]
    fn top_overlay_id(&self) -> Option<&'static str>;

    #[cfg(not(target_arch = "wasm32"))]
    fn is_internal_dragged_path(&self, path: &Path) -> bool;

    #[cfg(not(target_arch = "wasm32"))]
    fn record_glitches(&self) -> bool;

    // --- Motion log hooks ---

    #[cfg(not(target_arch = "wasm32"))]
    fn motion_events(&self) -> &Events;

    #[cfg(not(target_arch = "wasm32"))]
    fn active_session_at_end(&self) -> bool;

    /// Raw unscaled window zoom (`*self.zoom`, without OS text-scale adjustment).
    #[cfg(not(target_arch = "wasm32"))]
    fn raw_zoom(&self) -> f32;

    #[cfg(not(target_arch = "wasm32"))]
    fn motion_log_path(&self) -> Option<PathBuf>;
}
