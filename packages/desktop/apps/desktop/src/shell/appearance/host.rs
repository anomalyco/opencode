//! Non-generic, object-safe host boundary and launch-time hooks for `shell/appearance/*`.
//!
//! All state transitions, polling, reduced-motion resolution, custom-theme discovery, language
//! switching, text-rendering selection, background-work hints, and knob synchronization operate on
//! `&dyn AppearanceHost` / `&mut dyn AppearanceHost` with zero dependency on desktop-only `App`,
//! `Route`, `Source`, `kernel.slots`, or `plugin_host`.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::SystemTime;

use opencode_feature_settings::{HardwareGpu, Settings};
#[cfg(feature = "knobs")]
use opencode_feature_settings::preferences::{PreferenceRow, SwitchWrite};
use opencode_kit::model::Transcript;
use opencode_ui::popup::Menu;
#[cfg(not(target_arch = "wasm32"))]
use rune::Waker;
use rune::{Direction, Tx};
#[cfg(all(
    feature = "knobs",
    any(
        all(not(target_arch = "wasm32"), feature = "stories"),
        all(target_arch = "wasm32", feature = "web-preview"),
    )
))]
use rune_knobs::{Group, Knob};
use rune_knobs::Knobs;
use serde_json::Value;

use super::Motion;
use super::background::Background;
#[cfg(not(target_arch = "wasm32"))]
use super::custom_themes::ObservedDir;
#[cfg(feature = "knobs")]
use super::knobs::SavedKnobs;
use super::language::Applied;
use super::text_rendering::Rendering;

/// Classification of `<data>/last-exit.bin`, read only when a leftover GPU startup probe marker
/// is present at launch.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviousExitKind {
    Clean,
    Interrupted,
    OsException,
    OutOfMemory,
    OtherFatal,
}

/// Process-wide launch and storage callbacks used before a window (`App`) exists.
///
/// Supplied lazily by `super::adapter::launch_env()` in PR 1/2 so `mod.rs` and `renderer.rs`
/// stay free of `crate::` references without modifying `lib.rs` startup wiring.
#[derive(Clone, Copy)]
pub(super) struct LaunchEnv {
    pub(super) init_features: fn(),
    pub(super) demo_requested: fn() -> bool,
    pub(super) launch_deferred: fn() -> bool,
    pub(super) storage_text: fn(&str, &str) -> Option<Arc<str>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) attended: fn() -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) harness_writes_realtime: fn() -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) data_dir: fn() -> Option<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) logs_dir: fn() -> Option<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) read_previous_exit: fn() -> Option<(PreviousExitKind, SystemTime)>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) storage_on_disk: fn() -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) storage_boot_writes_drained: fn() -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) storage_flush_close_confirmed: fn() -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) eager_fonts: fn() -> &'static [&'static [u8]],
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) lazy_pua_fonts: fn() -> &'static [&'static [u8]],
    #[cfg(target_os = "linux")]
    pub(super) saved_appearance_dark: fn() -> Option<bool>,
}

/// Focused control that fades out or unmounts when blocking work moves to the background.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BackgroundFocusOrigin {
    Hint { prior: Option<String> },
    Timeline { prior: Option<String>, ring: bool },
}

/// Non-generic, object-safe per-window host boundary for appearance, language, text rendering,
/// custom themes, background-work hints, and live knobs.
pub(crate) trait AppearanceHost {
    // --- Settings & persistence ---

    fn settings(&self) -> &Settings;
    fn settings_untracked(&self) -> &Settings;
    fn settings_mut(&mut self) -> &mut Settings;
    #[cfg(feature = "knobs")]
    fn settings_stamp(&self) -> (u64, u64);
    fn change_settings_dyn(&mut self, edit: &mut dyn FnMut(&mut Settings));
    #[cfg(any(feature = "knobs", not(target_arch = "wasm32")))]
    fn persists(&self) -> bool;

    // --- Knobs & experimental preference mirrors ---

    #[cfg(feature = "knobs")]
    fn knobs(&self) -> &Knobs;
    fn knobs_untracked(&self) -> &Knobs;
    #[cfg(feature = "knobs")]
    fn knobs_mut(&mut self) -> &mut Knobs;
    #[cfg(feature = "knobs")]
    fn knobs_stamp(&self) -> (u64, u64);
    #[cfg(feature = "knobs")]
    fn saved_knobs_untracked(&self) -> &SavedKnobs;
    #[cfg(feature = "knobs")]
    fn saved_knobs_mut(&mut self) -> &mut SavedKnobs;
    #[cfg(feature = "knobs")]
    fn preference_visible(&self, row: &'static PreferenceRow) -> bool;
    #[cfg(feature = "knobs")]
    fn write_preference_switch(&mut self, write: SwitchWrite, on: bool, tx: &mut Tx);
    #[cfg(feature = "knobs")]
    fn ime_composing(&self) -> bool;
    #[cfg(all(
        feature = "knobs",
        any(
            all(not(target_arch = "wasm32"), feature = "stories"),
            all(target_arch = "wasm32", feature = "web-preview"),
        )
    ))]
    fn story_knob(&self, name: &str) -> Option<(&'static Group, &'static Knob)>;
    fn dev_storage_json(&self, key: &str) -> Option<Value>;
    fn dev_storage_set_json_owned(&self, key: &str, value: Value);
    fn dev_storage_delete(&self, key: &str);

    // --- Motion, theme picker, & terminal font ---

    fn motion(&self) -> &Motion;
    fn motion_untracked(&self) -> &Motion;
    fn motion_mut(&mut self) -> &mut Motion;
    fn reduced_motion(&self) -> bool;
    fn set_reduced_motion(&mut self, on: bool);
    fn set_terminal_font_knob(&mut self, index: usize);
    fn set_terminal_custom_font(&self, name: &str);
    fn open_theme_picker(&mut self, menu: Menu, anchor: &'static str, tx: &mut Tx);

    // --- Custom themes ---

    #[cfg(not(target_arch = "wasm32"))]
    fn active_local_project_dir(&self) -> Option<&str>;
    #[cfg(not(target_arch = "wasm32"))]
    fn waker_untracked(&self) -> Option<Waker>;
    #[cfg(not(target_arch = "wasm32"))]
    fn effective_theme_id(&self) -> &str;
    #[cfg(not(target_arch = "wasm32"))]
    fn observed_theme_dir_untracked(&self) -> Option<&ObservedDir>;
    #[cfg(not(target_arch = "wasm32"))]
    fn set_observed_theme_dir_untracked(&mut self, dir: ObservedDir);

    // --- Language & locale notifications ---

    fn applied_language(&self) -> &Applied;
    fn applied_language_mut(&mut self) -> &mut Applied;
    fn ui_direction(&self) -> Direction;
    fn refresh_menubar(&self);
    fn wake_all_windows(&self);
    fn is_settings_window(&self) -> bool;
    fn settings_window_title(&self) -> String;
    fn notify_locale_changed(&mut self);

    // --- Text rendering ---

    fn text_rendering(&self) -> Rendering;
    fn text_rendering_mut(&mut self) -> &mut Rendering;
    fn hardware_gpu(&self) -> HardwareGpu;
    fn trace_text_renderer(&self, name: &'static str);
    fn announce_text_renderer(&mut self, title: String);
    #[cfg(not(target_arch = "wasm32"))]
    fn announce_cpu_renderer_recovery(&mut self);

    // --- Background blocking-work hint & steer dispatch ---

    fn background(&self) -> &Background;
    fn background_untracked(&self) -> &Background;
    fn background_mut(&mut self) -> &mut Background;
    fn active_session_route(&self) -> Option<&str>;
    fn now_ms(&self) -> i64;
    fn is_fixture(&self) -> bool;
    fn is_root_session(&self, session: &str) -> bool;
    fn session_executing(&self, session: &str) -> bool;
    fn transcript_untracked(&self, session: &str) -> Option<&Transcript>;
    fn session_revert(&self, session: &str) -> Option<&str>;
    fn dispatch_background_fixture(&mut self, session: &str, parts: &[String]);
    fn dispatch_background_live(&mut self, session: String, quiet: bool) -> bool;
    fn dispatching_restore_focus(&self) -> Option<String>;
    fn handoff_background_focus(&mut self, session: &str, origin: BackgroundFocusOrigin, tx: &mut Tx);
}

/// Bridges a one-shot settings mutation across the object-safe
/// [`AppearanceHost::change_settings_dyn`] method without heap allocation.
pub(super) fn change_settings(host: &mut dyn AppearanceHost, edit: impl FnOnce(&mut Settings)) {
    let mut edit = Some(edit);
    host.change_settings_dyn(&mut |settings| {
        if let Some(edit) = edit.take() {
            edit(settings);
        }
    });
}

const _: Option<&dyn AppearanceHost> = None;
