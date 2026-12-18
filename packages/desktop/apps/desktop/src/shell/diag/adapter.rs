//! Desktop host adapter implementing [`DiagHost`] and kernel/slot/method wiring for
//! `opencode-feature-diag` (`features/diag`).
//!
//! Stays in `apps/desktop` alongside `mod.rs` and the desktop-only `tab_profile.rs` benchmark.

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use opencode_feature_diag::capture::DiagCapture;
use opencode_feature_diag::host::DiagHost;
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_diag::host::{BuildIdentity, FileDialogDone};
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_diag::motion_log::Events;
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_diag::viewer::CaptureViewerSlot;
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_diag::{capture, viewer};
use opencode_kernel::Slot;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::{CommandEntry, EscapeLayer, Feature, KernelBuilder, OverlayRegistration};
#[cfg(not(target_arch = "wasm32"))]
use rune::{FileDialogOptions, Tx, Waker};

use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::{Route, status_toast};

/// Per-window `.runecap` capture state machine slot.
pub(crate) static DIAG_CAPTURE: Slot<DiagCapture> = Slot::new();

/// Per-window `.runecap` viewer state slot.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) static CAPTURE_VIEWER: Slot<CaptureViewerSlot> = Slot::new();

impl DiagHost for App {
    #[cfg(not(target_arch = "wasm32"))]
    fn diag_waker(&self) -> Option<Waker> {
        (*self.waker).clone()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn diag_waker_untracked(&self) -> Option<Waker> {
        rune::Tracked::untracked(&self.waker).clone()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn capture_dialog_dir(&self) -> Option<PathBuf> {
        crate::dirs::downloads().or_else(crate::dirs::logs)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn window_hidden(&self) -> bool {
        self.window.hidden
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn window_is_settings(&self) -> bool {
        self.window.is_settings()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn capture_untracked(&self) -> Option<&DiagCapture> {
        self.kernel.slots.try_untracked(&DIAG_CAPTURE)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn capture_try_mut(&mut self) -> Option<&mut DiagCapture> {
        self.kernel.slots.try_get_mut(&DIAG_CAPTURE)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn capture_or_default_mut(&mut self) -> &mut DiagCapture {
        self.kernel.slots.get_or_default(&DIAG_CAPTURE)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn build_identity(&self) -> BuildIdentity {
        BuildIdentity {
            version: crate::updater::build_version(),
            channel: crate::updater::build_channel(),
            commit: crate::updater::build_commit(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn toast_waiting(&mut self, title: &str) -> u64 {
        status_toast::waiting(self, title)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn toast_noted(&mut self, title: String, description: String) -> u64 {
        let (title, description) = status_toast::noted(self, title, description);
        let entry = status_toast::Entry::new(title, description, false);
        status_toast::show(self, entry, Some(status_toast::DURATION))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn toast_saved_reveal(
        &mut self,
        title: String,
        description: String,
        reveal_label: String,
        path: PathBuf,
    ) {
        let (title, description) = status_toast::noted(self, title, description);
        let reveal = status_toast::ToastAction::Reveal(reveal_label, path);
        let entry = status_toast::Entry {
            icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
            action: Some(reveal),
            ..status_toast::Entry::new(title, description, false)
        };
        status_toast::show(self, entry, Some(status_toast::DURATION));
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn toast_dismiss(&mut self, id: u64) {
        status_toast::dismiss_id(self, id);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn save_file_dialog(
        &mut self,
        options: FileDialogOptions,
        tx: &mut Tx,
        on_done: FileDialogDone,
    ) {
        tx.save_file(options, move |s: &mut App, answer, tx: &mut Tx| {
            on_done(s, answer, tx);
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn viewer(&self) -> &CaptureViewerSlot {
        self.kernel.slots.get(&CAPTURE_VIEWER)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn viewer_untracked(&self) -> &CaptureViewerSlot {
        self.kernel.slots.untracked(&CAPTURE_VIEWER)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn viewer_mut(&mut self) -> &mut CaptureViewerSlot {
        self.kernel.slots.get_mut(&CAPTURE_VIEWER)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn viewer_try_mut(&mut self) -> Option<&mut CaptureViewerSlot> {
        self.kernel.slots.try_get_mut(&CAPTURE_VIEWER)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn open_file_dialog(
        &mut self,
        options: FileDialogOptions,
        tx: &mut Tx,
        on_done: FileDialogDone,
    ) {
        tx.open_file(options, move |s: &mut App, answer, tx: &mut Tx| {
            on_done(s, answer, tx);
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn blur_composer(&mut self) {
        self.composer.focused = false;
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn top_overlay_id(&self) -> Option<&'static str> {
        self.kernel.overlays.top().map(|top| top.id)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_internal_dragged_path(&self, path: &Path) -> bool {
        self.kernel
            .slots
            .untracked(&crate::open_in::OPEN_IN)
            .is_dragged_path(path)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn record_glitches(&self) -> bool {
        self.settings.record_glitches
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn motion_events(&self) -> &Events {
        &self.diag.motion_events
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn active_session_at_end(&self) -> bool {
        match &*self.route {
            Route::Session { id, .. } => self.timeline_fx.ends.at_end(id),
            _ => false,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn raw_zoom(&self) -> f32 {
        *self.zoom
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn motion_log_path(&self) -> Option<PathBuf> {
        crate::dirs::motion_log()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl App {
    /// Starts a strict privacy-safe `.runecap` v1 diagnostic capture saved to disk
    /// (`diag.save_capture`).
    pub(crate) fn save_diagnostic_capture(&mut self) {
        capture::save_diagnostic_capture(self);
    }

    /// Starts a strict privacy-safe `.runecap` v1 live capture for main-window inspection
    /// (`diag.inspect_capture`).
    pub(crate) fn inspect_diagnostic_capture(&mut self, return_focus: Option<String>, tx: &mut Tx) {
        capture::inspect_diagnostic_capture(self, return_focus, tx);
    }
}

/// Kernel feature registration for the offline `.runecap` time-travel viewer drawer.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct CaptureViewerFeature;

#[cfg(not(target_arch = "wasm32"))]
impl Feature<App> for CaptureViewerFeature {
    fn id(&self) -> &'static str {
        "feature.diag_viewer"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&CAPTURE_VIEWER);
        builder.add_close("diag_viewer.closing", |s| viewer::on_close(s));
        builder.add_command(
            CommandEntry::<App>::from_key(
                "diag.open_capture",
                opencode_i18n::key!("rune.command.diag.openCapture"),
                crate::commands::order::DIAG_OPEN_CAPTURE,
                |s, tx| viewer::open_picker(s, tx),
            )
            .describe(opencode_i18n::key!(
                "rune.command.diag.openCapture.description"
            )),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(viewer::OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    viewer::layer(s, p, cx)
                })
                .with_key(|s, ev, tx| viewer::key(s, ev, tx))
                .with_dismiss(|s, tx| viewer::close(s, tx)),
        );
        builder.register_escape_layer(EscapeLayer::<App>::new(
            "escape.diag_capture_inspect",
            crate::overlays::escape_band::CHROME,
            |s| capture::has_active_inspect(s),
            |s, _, tx| capture::cancel_inspect(s, tx),
        ));
        // Formats load failures through `I18N` and advances active viewer playback timers.
        builder
            .schedule(
                crate::tick::stage::INGEST_LOCAL,
                "diag_viewer.poll",
                |s, now, tx| viewer::poll(s, now, tx),
            )
            .after("language.poll");
    }
}
