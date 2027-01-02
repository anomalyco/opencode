//! Desktop-only host adapter implementing [`AppearanceHost`] for [`App`], supplying launch-time
//! hooks, cross-feature knob registrations, and concrete `App` entrypoints for `shell/appearance/*`.

#![forbid(unsafe_code)]

#[cfg(feature = "knobs")]
use opencode_feature_settings::preferences::{PreferenceRow, SwitchWrite};
use opencode_feature_settings::{HardwareGpu, ReduceMotion, Renderer, Settings, TextRenderer};
use opencode_kit::client::Write;
use opencode_kit::model::Transcript;
use opencode_ui::palette::Pal;
use opencode_ui::popup::Menu;
#[cfg(not(target_arch = "wasm32"))]
use rune::Waker;
use rune::{Direction, El, KeyEvent, Tracked, Tx};
#[cfg(feature = "knobs")]
use rune_knobs::Group;
#[cfg(all(
    feature = "knobs",
    any(
        all(not(target_arch = "wasm32"), feature = "stories"),
        all(target_arch = "wasm32", feature = "web-preview"),
    )
))]
use rune_knobs::Knob;
use rune_knobs::Knobs;
use serde_json::Value;

use super::Motion;
use super::background::Background;
#[cfg(not(target_arch = "wasm32"))]
use super::custom_themes::{CUSTOM_THEMES, ObservedDir};
use super::fonts::CommitMonoSource;
#[cfg(not(target_arch = "wasm32"))]
use super::host::PreviousExitKind;
use super::host::{AppearanceHost, BackgroundFocusOrigin, LaunchEnv};
#[cfg(feature = "knobs")]
use super::knobs::{SAVED_KNOBS, SavedKnobs};
use super::language::Applied;
use super::text_rendering::Rendering;
use crate::{App, Route, Source};

/// Cross-feature knob groups appended after `knobs::BASE_GROUPS` in canonical panel order.
#[cfg(feature = "knobs")]
pub(super) const EXTRA_KNOB_GROUPS: &[Group] = &[crate::view::tab_preview::TAB_PREVIEW_KNOBS, crate::shell::focus_mode::LAYOUT_SWITCHER_KNOBS];

/// Cross-feature knob names excluded from `rune.dev` persistence.
#[cfg(feature = "knobs")]
pub(super) const NON_PERSISTED_KNOBS: &[&str] =
    &[crate::view::tab_preview::TAB_PREVIEW_SURFACE.name];

#[allow(unused_imports)]
pub use opencode_feature_subagents::{CAPSULE_FILL, CAPSULE_RING};

pub(super) fn launch_env() -> LaunchEnv {
    LaunchEnv {
        init_features: crate::init_features,
        demo_requested: crate::demo::requested,
        launch_deferred: crate::launch::deferred,
        storage_text: crate::storage::text,
        #[cfg(not(target_arch = "wasm32"))]
        attended: crate::attended,
        #[cfg(not(target_arch = "wasm32"))]
        harness_writes_realtime: || crate::harness_writes() && crate::realtime(),
        #[cfg(not(target_arch = "wasm32"))]
        data_dir: crate::dirs::data,
        #[cfg(not(target_arch = "wasm32"))]
        logs_dir: crate::dirs::logs,
        #[cfg(not(target_arch = "wasm32"))]
        read_previous_exit,
        #[cfg(not(target_arch = "wasm32"))]
        storage_on_disk: crate::storage::on_disk,
        #[cfg(not(target_arch = "wasm32"))]
        storage_boot_writes_drained: crate::storage::boot_writes_drained,
        #[cfg(not(target_arch = "wasm32"))]
        storage_flush_close_confirmed: || {
            crate::storage::flush_confirmed(opencode_storage::FlushReason::Close)
        },
        #[cfg(not(target_arch = "wasm32"))]
        eager_fonts: crate::fonts,
        #[cfg(not(target_arch = "wasm32"))]
        lazy_pua_fonts: crate::lazy_pua_fonts,
        #[cfg(target_os = "linux")]
        saved_appearance_dark: || crate::windows::store::load_appearance().and_then(|a| a.dark),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_previous_exit() -> Option<(PreviousExitKind, std::time::SystemTime)> {
    use std::io::Read as _;

    use crate::launch::last_exit::{FLAG_OS_EXCEPTION, Previous, RECORD_BYTES, Reason, decode_record};

    let path = crate::dirs::data()?.join("last-exit.bin");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() < RECORD_BYTES as u64 {
        return None;
    }
    let modified = meta.modified().ok()?;
    let mut buf = [0u8; RECORD_BYTES];
    std::fs::File::open(&path).ok()?.read_exact(&mut buf).ok()?;
    let (prev, _) = decode_record(&buf, false)?;
    let kind = match prev {
        Previous::Clean => PreviousExitKind::Clean,
        Previous::Interrupted { .. } => PreviousExitKind::Interrupted,
        Previous::Ended { reason: Reason::OutOfMemory, .. } => PreviousExitKind::OutOfMemory,
        Previous::Ended { reason: Reason::Fatal, flags, .. } if flags == FLAG_OS_EXCEPTION => {
            PreviousExitKind::OsException
        }
        Previous::Ended { .. } => PreviousExitKind::OtherFatal,
    };
    Some((kind, modified))
}

fn commit_mono_source() -> CommitMonoSource {
    CommitMonoSource {
        #[cfg(not(target_arch = "wasm32"))]
        faces: crate::commit_mono_fonts,
        #[cfg(target_arch = "wasm32")]
        late_urls: crate::LATE_FONTS,
    }
}

pub(crate) fn ensure_fonts_for_settings(settings: &Settings, tx: Option<&mut Tx>) {
    super::fonts::ensure_for_settings_with(settings, commit_mono_source(), tx);
}

pub(crate) fn ensure_fonts_for_knobs(knobs: &Knobs, tx: Option<&mut Tx>) {
    super::fonts::ensure_for_knobs_with(
        knobs,
        &crate::terminal::TERM_FONT,
        commit_mono_source(),
        tx,
    );
}

impl AppearanceHost for App {
    fn settings(&self) -> &Settings {
        &self.settings
    }

    fn settings_untracked(&self) -> &Settings {
        Tracked::untracked(&self.settings)
    }

    fn settings_mut(&mut self) -> &mut Settings {
        &mut self.settings
    }

    #[cfg(feature = "knobs")]
    fn settings_stamp(&self) -> (u64, u64) {
        (
            Tracked::id(&self.settings),
            Tracked::version(&self.settings),
        )
    }

    fn change_settings_dyn(&mut self, edit: &mut dyn FnMut(&mut Settings)) {
        App::change_settings(self, edit);
    }

    #[cfg(any(feature = "knobs", not(target_arch = "wasm32")))]
    fn persists(&self) -> bool {
        App::persists(self)
    }

    #[cfg(feature = "knobs")]
    fn knobs(&self) -> &Knobs {
        &self.diag.knobs
    }

    fn knobs_untracked(&self) -> &Knobs {
        Tracked::untracked(&self.diag.knobs).as_ref()
    }

    #[cfg(feature = "knobs")]
    fn knobs_mut(&mut self) -> &mut Knobs {
        &mut self.diag.knobs
    }

    #[cfg(feature = "knobs")]
    fn knobs_stamp(&self) -> (u64, u64) {
        (
            Tracked::id(&self.diag.knobs),
            Tracked::version(&self.diag.knobs),
        )
    }

    #[cfg(feature = "knobs")]
    fn saved_knobs_untracked(&self) -> &SavedKnobs {
        self.kernel.slots.untracked(&SAVED_KNOBS)
    }

    #[cfg(feature = "knobs")]
    fn saved_knobs_mut(&mut self) -> &mut SavedKnobs {
        self.kernel.slots.get_mut(&SAVED_KNOBS)
    }

    #[cfg(feature = "knobs")]
    fn preference_visible(&self, row: &'static PreferenceRow) -> bool {
        row.is_visible(self)
    }

    #[cfg(feature = "knobs")]
    fn write_preference_switch(&mut self, write: SwitchWrite, on: bool, tx: &mut Tx) {
        match write {
            SwitchWrite::Setting(f) => App::change_settings(self, |x| f(x, on)),
            SwitchWrite::Host(f) => f(self, on),
            SwitchWrite::HostTx(f) => f(self, on, tx),
        }
    }

    #[cfg(feature = "knobs")]
    fn ime_composing(&self) -> bool {
        (self.composer.focused && self.composer.is_composing())
            || (self.search.focused && self.search.is_composing())
    }

    #[cfg(all(
        feature = "knobs",
        any(
            all(not(target_arch = "wasm32"), feature = "stories"),
            all(target_arch = "wasm32", feature = "web-preview"),
        )
    ))]
    fn story_knob(&self, name: &str) -> Option<(&'static Group, &'static Knob)> {
        let matches_name =
            |k: &Knob| k.name.eq_ignore_ascii_case(name) || k.label.eq_ignore_ascii_case(name);
        crate::stories::scenes_needed().then(|| {
            crate::stories::stories()
                .iter()
                .flat_map(|st| st.knobs)
                .flat_map(|g| g.knobs.iter().map(move |k| (g, k)))
                .find(|(_, k)| matches_name(k))
        })?
    }

    fn dev_storage_json(&self, key: &str) -> Option<Value> {
        crate::storage::json(crate::storage::DEV, key)
    }

    fn dev_storage_set_json_owned(&self, key: &str, value: Value) {
        crate::storage::set_json_owned(crate::storage::DEV, key, value);
    }

    fn dev_storage_delete(&self, key: &str) {
        crate::storage::delete(crate::storage::DEV, key);
    }

    fn motion(&self) -> &Motion {
        &self.appearance_state.motion
    }

    fn motion_untracked(&self) -> &Motion {
        Tracked::untracked(&self.appearance_state.motion)
    }

    fn motion_mut(&mut self) -> &mut Motion {
        &mut self.appearance_state.motion
    }

    fn reduced_motion(&self) -> bool {
        *self.appearance_state.reduced_motion
    }

    fn set_reduced_motion(&mut self, on: bool) {
        *self.appearance_state.reduced_motion = on;
    }

    fn set_terminal_font_knob(&mut self, index: usize) {
        self.diag
            .knobs
            .set(&crate::terminal::TERM_FONT, index as f32);
    }

    fn set_terminal_custom_font(&self, name: &str) {
        crate::terminal::set_custom_font(name);
    }

    fn open_theme_picker(&mut self, menu: Menu, anchor: &'static str, tx: &mut Tx) {
        crate::popup::open(self, menu, anchor, tx, |s: &mut App, picked, tx| {
            if let Some(id) = picked {
                App::set_theme(s, id, tx);
            }
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn active_local_project_dir(&self) -> Option<&str> {
        if App::live(self) {
            let active = crate::servers::runtime::active(self);
            if !crate::servers::runtime::is_local_sidecar(active) {
                return None;
            }
        }
        let route = Tracked::untracked(&self.route);
        let default_dir = Tracked::untracked(&self.default_dir);
        let fallback = (!default_dir.is_empty()).then_some(default_dir.as_str());
        let dir = match route {
            Route::Session { server, id } => App::route_session_dir(self, server, id).or(fallback),
            Route::Draft(id) => Tracked::untracked(&self.tabs)
                .iter()
                .find(|t| t.is_draft() && t.id == *id)
                .map(|t| t.directory.as_str())
                .filter(|d| !d.is_empty())
                .or(fallback),
            Route::Home | Route::Automations => fallback,
        };
        dir.filter(|d| !d.is_empty())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn waker_untracked(&self) -> Option<Waker> {
        Tracked::untracked(&self.waker).clone()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn effective_theme_id(&self) -> &str {
        App::effective_theme_id(self)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn observed_theme_dir_untracked(&self) -> Option<&ObservedDir> {
        self.kernel.slots.try_untracked(&CUSTOM_THEMES)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn set_observed_theme_dir_untracked(&mut self, dir: ObservedDir) {
        *self
            .kernel
            .slots
            .get_or_default_mut_untracked(&CUSTOM_THEMES) = dir;
    }

    fn applied_language(&self) -> &Applied {
        &self.appearance_state.language
    }

    fn applied_language_mut(&mut self) -> &mut Applied {
        &mut self.appearance_state.language
    }

    fn ui_direction(&self) -> Direction {
        crate::view::ui_direction()
    }

    fn refresh_menubar(&self) {
        crate::menubar::refresh();
    }

    fn wake_all_windows(&self) {
        crate::windows::wake_all_windows();
    }

    fn is_settings_window(&self) -> bool {
        self.window.is_settings()
    }

    fn settings_window_title(&self) -> String {
        crate::view::settings_window_title()
    }

    fn notify_locale_changed(&mut self) {
        crate::plugin_host::services::locale_changed(self);
        crate::plugin_host::dormant::locale_changed(self);
    }

    fn text_rendering(&self) -> Rendering {
        *self.appearance_state.text_rendering
    }

    fn text_rendering_mut(&mut self) -> &mut Rendering {
        &mut self.appearance_state.text_rendering
    }

    fn hardware_gpu(&self) -> HardwareGpu {
        App::hardware_gpu(self)
    }

    fn trace_text_renderer(&self, name: &'static str) {
        crate::launch::trace::renderer(name);
    }

    fn announce_text_renderer(&mut self, title: String) {
        crate::status_toast::say(self, title, "");
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn announce_cpu_renderer_recovery(&mut self) {
        crate::status_toast::crash_notice(
            self,
            opencode_i18n::t!("rune.renderer.recoveredCpu.title").to_owned(),
            opencode_i18n::t!("rune.renderer.recoveredCpu.description").to_owned(),
            None,
            vec![crate::status_toast::NativeButton::OpenAppearanceSettings],
        );
    }

    fn background(&self) -> &Background {
        &self.appearance_state.background
    }

    fn background_untracked(&self) -> &Background {
        Tracked::untracked(&self.appearance_state.background)
    }

    fn background_mut(&mut self) -> &mut Background {
        &mut self.appearance_state.background
    }

    fn active_session_route(&self) -> Option<&str> {
        match &*self.route {
            Route::Session { id, .. } => Some(id.as_str()),
            _ => None,
        }
    }

    fn now_ms(&self) -> i64 {
        *self.now_ms
    }

    fn is_fixture(&self) -> bool {
        matches!(*self.source, Source::Fixture)
    }

    fn is_root_session(&self, session: &str) -> bool {
        App::root_of(self, session) == session
    }

    fn session_executing(&self, session: &str) -> bool {
        App::session_executing(self, session)
    }

    fn transcript_untracked(&self, session: &str) -> Option<&Transcript> {
        Tracked::untracked(&self.transcripts).get(session)
    }

    fn session_revert(&self, session: &str) -> Option<&str> {
        session_view::TimelineHost::session_revert(self, session)
    }

    fn dispatch_background_fixture(&mut self, session: &str, parts: &[String]) {
        App::fixture_background(self, session, parts);
    }

    fn dispatch_background_live(&mut self, session: String, quiet: bool) -> bool {
        App::write(self, Write::Background { session, quiet })
    }

    fn dispatching_restore_focus(&self) -> Option<String> {
        let sw = self.kernel.slots.try_untracked(&crate::switcher::SWITCHER)?;
        match &sw.phase {
            crate::switcher::SwitcherPhase::Dispatching {
                restore_composer: false,
                restore_focus,
            } => restore_focus.clone(),
            _ => None,
        }
    }

    fn handoff_background_focus(&mut self, session: &str, origin: BackgroundFocusOrigin, tx: &mut Tx) {
        if self.active_session_id() != Some(session)
            || !self.on_active_peer()
            || self.settings_open()
        {
            return;
        }
        let (prior, ring) = match origin {
            BackgroundFocusOrigin::Hint { prior } => (prior, tx.by_keys() || tx.focus_visible()),
            BackgroundFocusOrigin::Timeline { prior, ring } => (prior, ring),
        };
        if let Some(key) = prior {
            if self.fixture_run.stage.is_some() { return; }
            let is_prompt = key == "prompt" && self.has_composer() && !crate::location_missing::replaces_composer(self);
            if Tracked::untracked(&self.composer).focused != is_prompt { self.composer.focused = is_prompt; }
            tx.return_focus(key, ring);
            return;
        }
        let assistive = <App as session_view::TimelineHost>::assistive(self);
        let can_compose = !crate::location_missing::replaces_composer(self);
        if self.focus_session_entry(can_compose, ring, tx)
            == crate::question::SessionEntryFocus::Skipped
        {
            if Tracked::untracked(&self.composer).focused {
                self.composer.focused = false;
            }
            if assistive {
                tx.focus("timeline", ring);
            } else {
                tx.focus(format!("scroll-{session}"), ring);
            }
        }
    }
}

impl App {
    /// Applies saved appearance settings that live outside `Settings`: the theme, the language,
    /// Reduce motion and the terminal font knob.
    pub fn apply_appearance(&mut self) {
        let _ = crate::keymap::update_ignored_overrides(self);
        super::apply_appearance_host(self);
    }

    /// Applies the terminal's font: choice `i`, or `name`, an installed family, before the default.
    /// Called without a `Tx` (e.g. on Settings leave); any on-demand font registration updates
    /// Rune's process-wide registry so windows adopt it on their next frame.
    pub fn apply_terminal_font(&mut self, i: usize, name: &str) {
        super::apply_terminal_font_host(self, i, name);
    }

    /// The terminal's font: choice `i`, or `name`, an installed family, before the default.
    pub fn set_terminal_font(&mut self, i: usize, name: &str, tx: &mut Tx) {
        super::set_terminal_font_host(self, i, name, tx);
    }

    /// Switches the UI font in this frame: every window lays its text out again in it.
    pub fn set_ui_font(&mut self, i: usize, tx: &mut Tx) {
        super::set_ui_font_host(self, i, tx);
    }

    /// The UI font: choice `i`, or `name`, an installed family, before the default.
    pub fn set_ui_font_named(&mut self, i: usize, name: &str, tx: &mut Tx) {
        super::set_ui_font_named_host(self, i, name, tx);
    }

    /// Switches the code font in this frame.
    pub fn set_code_font(&mut self, i: usize, tx: &mut Tx) {
        super::set_code_font_host(self, i, tx);
    }

    /// The code font: choice `i`, or `name`, an installed family, before the default.
    pub fn set_code_font_named(&mut self, i: usize, name: &str, tx: &mut Tx) {
        super::set_code_font_named_host(self, i, name, tx);
    }

    /// Effective reduced-motion preference on this frame, reading `system`
    /// (`Cx::system_reduced_motion`) directly so OS Reduce Motion is honoured from Frame 1.
    pub fn effective_reduced_motion(&self, system: bool) -> bool {
        super::effective_reduced_motion_host(self, system)
    }

    /// Effective reduced-motion preference using the most recent view reading of OS Reduce Motion.
    pub fn effective_reduced_motion_now(&self) -> bool {
        super::effective_reduced_motion_now_host(self)
    }

    /// Sets `reduced_motion` from the flag, the setting and the system; true when it changed.
    pub fn apply_reduce_motion(&mut self) -> bool {
        super::apply_reduce_motion_host(self)
    }

    pub fn set_reduce_motion(&mut self, m: ReduceMotion) {
        super::set_reduce_motion_host(self, m);
    }

    /// Saves Settings › Appearance › Renderer (takes effect on next launch).
    pub fn set_renderer(&mut self, renderer: Renderer) {
        super::set_renderer_host(self, renderer);
    }

    /// Every theme in a menu from the Theme row's button, the current one checked.
    pub fn open_theme_menu(&mut self, tx: &mut Tx) {
        super::open_theme_menu_host(self, tx);
    }

    /// Swaps the theme in this frame, as Desktop does: no crossfade.
    pub fn set_theme(&mut self, id: &str, tx: &mut Tx) {
        super::set_theme_host(self, id, tx);
    }

    /// Steer `id` went to `session` while it worked: once the server admits it, it moves the
    /// blocking work. The fixture admits at once.
    pub fn steered(&mut self, session: &str, id: &str) {
        super::background::steered_host(self, session, id);
    }

    pub fn steer_reverted(&mut self, session: &str, id: &str) {
        super::background::steer_reverted_host(self, session, id);
    }

    /// ⌃B and the hint: moves the open session's blocking work, reporting a failure.
    pub fn move_to_background(&mut self, tx: &mut Tx) -> bool {
        super::background::move_to_background_host(self, tx)
    }

    /// Whether this window has settled on a hardware GPU for GPU-only text renderers (`Slug`).
    pub(crate) fn hardware_gpu(&self) -> HardwareGpu {
        HardwareGpu::classify(
            self.active_renderer(),
            self.render_tier(),
            super::renderer::launch_cpu_only(),
        )
    }

    /// Saves Text rendering and says which it is in a toast; [`super::text_rendering::poll`]
    /// redraws with it.
    pub fn set_text_renderer(&mut self, r: TextRenderer) {
        super::text_rendering::set_text_renderer_host(self, r);
    }
}

pub fn apply_args(app: &mut App) {
    super::apply_args_host(app);
}

pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    super::poll_host(s, tx)
}

pub fn background_cancel_row_handoff(s: &mut App, tx: &mut Tx) -> bool {
    super::background::cancel_row_handoff_host(s, tx)
}

pub fn background_has_due_timer(s: &App, now_ms: i64) -> bool {
    super::background::has_due_timer_host(s, now_ms)
}

pub fn background_poll(s: &mut App, tx: &mut Tx) -> bool {
    super::background::poll_host(s, tx)
}

pub fn background_blocking(s: &App, session: &str) -> Vec<String> {
    super::background::blocking_host(s, session)
}

pub fn background_admitted(s: &mut App, ty: &str, data: &Value, sid: &str) {
    super::background::admitted_host(s, ty, data, sid);
}

pub fn background_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    super::background::key_host(s, ev, tx)
}

pub fn background_hint_version<'a>(s: &'a App, session: &str) -> Option<(&'a str, u64)> {
    super::background::hint_version_host(s, session)
}

pub fn background_hint(s: &App, p: &Pal, session: &str, turn: &str) -> Option<El> {
    super::background::hint_host(s, p, session, turn)
}

pub fn language_set(s: &mut App, id: &str) {
    super::language::set_host(s, id);
}

pub fn language_sync_setting(s: &mut App, tx: &mut Tx) {
    super::language::sync_setting_host(s, tx);
}

pub fn language_poll(s: &mut App, tx: &mut Tx) -> bool {
    super::language::poll_host(s, tx)
}

pub fn text_rendering_poll(s: &mut App, tx: &mut Tx) -> bool {
    super::text_rendering::poll_host(s, tx)
}

/// Records the window's active renderer and settled tier from `view::app`, waking the poll loop
/// once when a transition can change whether a saved `Slug` choice is applied or fallen back.
pub(crate) fn text_rendering_note_renderer(
    s: &App,
    kind: rune::RendererKind,
    tier: Option<rune::RenderTier>,
) {
    let prev = s.hardware_gpu();
    s.set_active_renderer(kind);
    s.set_render_tier(tier);
    if s.hardware_gpu() != prev
        && Tracked::untracked(&s.settings).text_renderer == TextRenderer::Slug
        && let Some(waker) = Tracked::untracked(&s.waker).as_ref()
    {
        waker();
    }
}

#[cfg(feature = "knobs")]
pub fn knobs_time_scale(s: &App) -> f32 {
    super::knobs::time_scale_host(s)
}

#[cfg(feature = "knobs")]
pub fn knobs_pull_settings(s: &mut App) -> bool {
    super::knobs::pull_settings_host(s)
}

#[cfg(feature = "knobs")]
pub fn knobs_reseed_mirrors(s: &mut App) -> bool {
    super::knobs::reseed_mirrors_host(s)
}

#[cfg(feature = "knobs")]
pub fn knobs_sync(s: &mut App, tx: &mut Tx) -> bool {
    super::knobs::sync_host(s, tx)
}

pub fn knobs_restore(s: &mut App) {
    super::knobs::restore_host(s);
}

#[cfg(feature = "knobs")]
pub fn knobs_mark_synced(s: &App) {
    super::knobs::mark_synced_host(s);
}

#[cfg(feature = "knobs")]
pub fn knobs_persist(s: &App) {
    super::knobs::persist_host(s);
}

#[cfg(feature = "knobs")]
pub fn knobs_apply_preset(s: &mut App, name: &str) {
    super::knobs::apply_preset_host(s, name);
}

#[cfg(feature = "knobs")]
pub fn knobs_apply_arg(s: &mut App, pair: &str) {
    super::knobs::apply_arg_host(s, pair);
}

#[cfg(feature = "knobs")]
pub fn knobs_toggle(s: &mut App, tx: &mut Tx) -> bool {
    super::knobs::toggle_host(s, tx)
}

#[cfg(feature = "knobs")]
pub fn knobs_open_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    super::knobs::open_key_host(s, ev, tx)
}

#[cfg(feature = "knobs")]
pub fn knobs_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    super::knobs::key_host(s, ev, tx)
}

#[cfg(feature = "knobs")]
pub fn knobs_layer(s: &App, dark: bool) -> El {
    if !s.diag.knobs.open {
        return rune::el().key("knobs-layer");
    }
    let style = if dark {
        rune_knobs::Style::dark()
    } else {
        rune_knobs::Style::light()
    };
    let groups = super::knobs::visible_groups(s);
    rune_knobs::layer(&s.diag.knobs, groups, style, |s: &mut App| {
        &mut s.diag.knobs
    })
}

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_time_scale(_s: &App) -> f32 { 1.0 }

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_pull_settings(_s: &mut App) -> bool { false }

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_reseed_mirrors(_s: &mut App) -> bool { false }

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_sync(_s: &mut App, _tx: &mut Tx) -> bool { false }

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_mark_synced(_s: &App) {}

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_persist(_s: &App) {}

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_apply_preset(_s: &mut App, _name: &str) {}

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_apply_arg(_s: &mut App, _pair: &str) {}

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_toggle(_s: &mut App, _tx: &mut Tx) -> bool { false }

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_open_key(_s: &mut App, _ev: &KeyEvent, _tx: &mut Tx) -> bool { false }

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_key(_s: &mut App, _ev: &KeyEvent, _tx: &mut Tx) -> bool { false }

#[cfg(not(feature = "knobs"))]
#[inline]
pub fn knobs_layer(_s: &App, _dark: bool) -> El { rune::el().key("knobs-layer") }
