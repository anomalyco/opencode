//! Settings › Appearance, as Desktop has it (`settings/appearance/appearance.tsx`): colour
//! scheme, theme (`opencode_ui::themes`), the UI, code and terminal fonts, interface zoom and Reduce
//! motion (System / On / Off). The font rows take any family name, as Desktop's do: one of the
//! faces the app bundles picks it, and any other installed family stands before the default,
//! which Rune loads from the system by name.

pub mod background;
pub mod custom_themes;
pub mod fonts;
pub mod knobs;
pub mod language;
pub mod renderer;
pub mod text_rendering;

#[cfg(any(target_os = "macos", target_arch = "wasm32"))]
pub use renderer::effective_launch_renderer;
#[cfg(not(target_arch = "wasm32"))]
pub use renderer::{confirm_renderer_frame, disarm_gpu_probe_on_quit};
pub use renderer::{
    launch_cpu_first, launch_prewarm_effects, launch_renderer, reconcile_settings_renderer,
    renderer_override, sync_renderer_boot_marker_on_save,
};

use std::cell::Cell;
use std::sync::{Arc, Mutex, PoisonError};

use rune::Tx;

use crate::App;
use crate::popup::{self, Menu};

pub use opencode_feature_settings::{CODE_FONTS, ReduceMotion, UI_FONTS, families, font_index};

static REDUCED_MOTION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Process-wide mirror of the active window's effective reduced-motion preference,
/// used by plugin `app` halves where no `&App` is on the stack.
pub(crate) fn reduced_motion_global() -> bool {
    REDUCED_MOTION.load(std::sync::atomic::Ordering::Relaxed) || crate::flag("--reduced-motion")
}

/// Updates the process-wide reduced-motion mirror on Frame 1 before `appearance::poll` runs.
pub(crate) fn note_reduced_motion(on: bool) {
    REDUCED_MOTION.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Where `App::reduced_motion` comes from: `--reduced-motion`, the setting and the OS's
/// Reduce motion, which only the view can read (`note_system`).
#[derive(Debug, Default)]
pub struct Motion {
    flag: bool,
    system: Cell<bool>,
    applied: bool,
}

impl Motion {
    pub fn new(flag: bool) -> Motion {
        Motion { flag, ..Motion::default() }
    }

    /// The view's reading of the system preference, for the next poll.
    pub fn note_system(&self, on: bool) {
        self.system.set(on);
    }

    /// Most recent system Reduce Motion reading observed by the view.
    pub fn system_reading(&self) -> bool {
        self.system.get()
    }

    /// Effective reduced-motion preference from the CLI flag, user setting, and system reading.
    pub fn effective(&self, setting: ReduceMotion, system: bool) -> bool {
        self.flag
            || match setting {
                ReduceMotion::System => system,
                ReduceMotion::On => true,
                ReduceMotion::Off => false,
            }
    }
}

/// The weights the bundled mono faces answer, as Desktop's `@font-face` rules declare them
/// (`packages/app/src/index.css`, `opencode#64797`): OpenMono Regular answers every weight below
/// 600 and OpenMono Bold answers 600 and up. Without them inline code, which Desktop sets at the
/// medium weight 530 (`session-ui/src/components/markdown.css:431-441`), matched the Bold cut.
/// Commit Mono, which Desktop doesn't bundle, splits its Regular and Bold cuts the same way.
pub const FACE_WEIGHTS: &[rune::text::FaceWeights] = &[
    rune::text::FaceWeights { family: "OpenMono", weight: 400.0, range: (100.0, 599.0) },
    rune::text::FaceWeights { family: "OpenMono", weight: 700.0, range: (600.0, 900.0) },
    rune::text::FaceWeights { family: "CommitMono", weight: 400.0, range: (100.0, 599.0) },
    rune::text::FaceWeights { family: "CommitMono", weight: 700.0, range: (600.0, 900.0) },
];

/// Maximum distinct custom font-family lists interned for `AppSpec::families` over a process's
/// life; beyond this cap, new custom names fall back to the default family list.
const MAX_INTERNED_FAMILIES: usize = 32;

/// Returns a `'static` slice for `family` without leaking on every new window: built-in presets
/// borrow directly from `builtins`, and custom family lists are deduplicated in a bounded cache.
fn intern_family(family: String, builtins: &[opencode_feature_settings::types::Font]) -> &'static str {
    static CACHE: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    if let Some(found) = builtins.iter().find(|f| f.family == family.as_str()) {
        return found.family;
    }
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = cache.iter().copied().find(|&s| s == family.as_str()) {
        return existing;
    }
    if cache.len() >= MAX_INTERNED_FAMILIES {
        return builtins[0].family;
    }
    let interned: &'static str = Box::leak(family.into_boxed_str());
    cache.push(interned);
    interned
}

struct SettingsSnapshot {
    rune: Option<Arc<str>>,
    v3: Option<Arc<str>>,
    language: Option<Arc<str>>,
    theme_gen: u64,
}

impl SettingsSnapshot {
    fn capture() -> Self {
        const GLOBAL: &str = "opencode.global.dat";
        Self {
            rune: crate::storage::text(GLOBAL, "rune.settings"),
            v3: crate::storage::text(GLOBAL, "settings.v3"),
            language: crate::storage::text(GLOBAL, "language"),
            theme_gen: crate::themes::generation(),
        }
    }

    fn same(&self, other: &Self) -> bool {
        fn opt_eq(a: &Option<Arc<str>>, b: &Option<Arc<str>>) -> bool {
            match (a, b) {
                (None, None) => true,
                (Some(x), Some(y)) => Arc::ptr_eq(x, y) || x.as_ref() == y.as_ref(),
                _ => false,
            }
        }
        self.theme_gen == other.theme_gen
            && opt_eq(&self.rune, &other.rune)
            && opt_eq(&self.v3, &other.v3)
            && opt_eq(&self.language, &other.language)
    }
}

struct CachedSettings {
    snapshot: SettingsSnapshot,
    settings: crate::settings::Settings,
}

static SETTINGS_CACHE: Mutex<Option<CachedSettings>> = Mutex::new(None);

/// Loads persisted `Settings`, reusing the cached parse across launch callers
/// (`launch_renderer`, `launch_families`, `launch_color_scheme`, `saved_mac_titlebar`,
/// `warm_launch_theme`, and `App::load_live`) whenever the three backing raw JSON entries in
/// `opencode.global.dat` (`rune.settings`, `settings.v3`, `language`) and theme generation
/// are unchanged.
///
/// Any subsequent settings write mutates at least one backing row in `crate::storage`, so live
/// edits and later windows automatically bypass and refresh the cache.
pub(crate) fn load_cached_settings() -> crate::settings::Settings {
    crate::init_features();
    let mut guard = SETTINGS_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let before = SettingsSnapshot::capture();
    if let Some(entry) = guard.as_ref()
        && entry.snapshot.same(&before)
    {
        return entry.settings.clone();
    }
    let settings = crate::settings::load();
    let after = SettingsSnapshot::capture();
    // Only cache when the storage snapshot remained unchanged across `settings::load()`; if a
    // concurrent writer or one-time migration mutated backing rows mid-parse, drop the cache so
    // an earlier parse is never stored under a newer snapshot.
    if before.same(&after) {
        *guard = Some(CachedSettings { snapshot: after, settings: settings.clone() });
    } else {
        *guard = None;
    }
    settings
}

/// Drops the cached launch `Settings` snapshot explicitly after an out-of-band save.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn invalidate_settings_cache() {
    *SETTINGS_CACHE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Warms the process-wide `Pal` and `Kit` caches on the background `theme-warm` thread for this
/// launch's actual saved theme, readability flag, and polarity first (also populating
/// `SETTINGS_CACHE` off the main thread). Explicit light/dark schemes warm only the active
/// polarity; `Scheme::System` warms the predicted polarity first and the opposite second.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn warm_launch_theme() {
    custom_themes::warm_initial();
    let use_saved = crate::arg("--fixture").is_none()
        && !crate::demo::requested()
        && (!crate::headless()
            || crate::flag("--live")
            || (crate::harness_writes() && crate::realtime()));
    let saved = use_saved.then(load_cached_settings);
    let theme_id = crate::arg("--color-theme")
        .or_else(|| saved.as_ref().map(|s| s.theme.clone()))
        .unwrap_or_else(|| crate::themes::DEFAULT.to_owned());
    let scheme = crate::arg("--scheme")
        .map(|name| crate::settings::Scheme::parse(&name))
        .or_else(|| saved.as_ref().map(|s| s.scheme))
        .unwrap_or_default();
    let readable = saved.as_ref().is_some_and(crate::settings::Settings::readability);
    opencode_ui::readability::set_frame(readable, false);
    crate::themes::set_active(&theme_id);
    match scheme {
        crate::settings::Scheme::Dark => {
            session_view::palette::kit(&session_view::palette::pal(true));
        }
        crate::settings::Scheme::Light => {
            session_view::palette::kit(&session_view::palette::pal(false));
        }
        crate::settings::Scheme::System => {
            #[cfg(target_os = "linux")]
            let primary_dark = crate::windows::store::load_appearance().and_then(|a| a.dark).unwrap_or(true);
            #[cfg(not(target_os = "linux"))]
            let primary_dark = true;
            for dark in [primary_dark, !primary_dark] {
                session_view::palette::kit(&session_view::palette::pal(dark));
            }
        }
    }
}

/// The families a window opens with: the saved settings (a fixture run's are the defaults),
/// with `--ui-font` and `--code-font` applied as `apply_args` applies them.
pub fn launch_families() -> (&'static str, &'static str) {
    crate::init_features();
    let mut settings = if crate::arg("--fixture").is_some() { Default::default() } else { load_cached_settings() };
    apply_font_args(&mut settings);
    fonts::ensure_for_settings(&settings, None);
    let (sans, mono) = families(&settings);
    (intern_family(sans, &UI_FONTS), intern_family(mono, &CODE_FONTS))
}

/// The native window color scheme a window opens with: saved settings (or the default `System`
/// for fixture, demo, and non-live headless runs), with `--scheme` applied as [`apply_args`]
/// applies it.
pub fn launch_color_scheme() -> rune::ColorScheme {
    crate::init_features();
    let scheme = if let Some(name) = crate::arg("--scheme") {
        crate::settings::Scheme::parse(&name)
    } else if crate::arg("--fixture").is_some()
        || crate::demo::requested()
        || (crate::headless() && !crate::flag("--live") && !crate::launch::deferred())
    {
        crate::settings::Scheme::default()
    } else {
        load_cached_settings().scheme
    };
    scheme.color_scheme()
}

/// `--ui-font <name>` and `--code-font <name>` pick a row's font by name ("SF Pro").
fn apply_font_args(settings: &mut crate::settings::Settings) {
    if let Some(name) = crate::arg("--ui-font") {
        settings.ui_font = font_index(&UI_FONTS, Some(&name));
    }
    if let Some(name) = crate::arg("--code-font") {
        settings.code_font = font_index(&CODE_FONTS, Some(&name));
    }
}

/// `--color-theme <id>` paints a run in one of Desktop's themes (`themes::all`), `--scheme
/// light|dark|system` in one of its modes; `--ui-font` and `--code-font` pick its fonts;
/// `--text-renderer <name>` sets Text rendering (`text_rendering::TextRenderer::name`);
/// `--table-look v2|legacy|flat` sets the Markdown table look. `--renderer auto|gpu|cpu` is
/// applied at window launch in `renderer::launch_renderer` without overriding `settings.renderer`
/// so Settings continues to display the saved preference alongside the session override note.
pub fn apply_args(app: &mut App) {
    let args = rune::extra_args();
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1));
    if let Some(id) = value("--color-theme") {
        app.settings.theme = id.clone();
    }
    if let Some(name) = value("--scheme") {
        app.settings.scheme = crate::settings::Scheme::parse(name);
    }
    if let Some(name) = value("--text-renderer") {
        app.settings.text_renderer = crate::text_rendering::TextRenderer::parse(Some(name));
    }
    if let Some(name) = value("--table-look") {
        crate::knobs::apply_table_look(app, name);
    }
    apply_font_args(&mut app.settings);
}

/// Picks up a change in macOS's Reduce motion, finalizes any pending GPU-recovery settings reset
/// once storage is ready, and registers on-demand bundled fonts when the `Terminal font` knob
/// selects Commit Mono (redraw is triggered via `Tx::add_static_font`).
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    renderer::poll_renderer_recovery();
    fonts::ensure_for_knobs(rune::Tracked::untracked(&s.diag.knobs).as_ref(), Some(tx));
    let themes_changed = custom_themes::poll(s, tx);
    let system = s.appearance_state.motion.system.get();
    if system == s.appearance_state.motion.applied {
        return themes_changed;
    }
    s.appearance_state.motion.applied = system;
    s.apply_reduce_motion() || themes_changed
}

impl App {
    /// Applies saved appearance settings that live outside `Settings`: the theme, the language,
    /// Reduce motion and the terminal font knob.
    pub fn apply_appearance(&mut self) {
        crate::language::apply(self);
        custom_themes::ensure_initial_loaded(self);
        crate::themes::set_active(&self.settings.theme);
        crate::keymap::overrides::apply(&self.settings.keybinds);
        self.apply_reduce_motion();
        fonts::ensure_for_settings(&self.settings, None);
        self.diag.knobs.set(&crate::terminal::TERM_FONT, self.settings.terminal_font as f32);
        crate::terminal::set_custom_font(&self.settings.terminal_font_name);
        rune::spell::set_languages(&self.settings.spellcheck_languages);
    }

    fn apply_terminal_font_with(&mut self, i: usize, name: &str, tx: Option<&mut Tx>) {
        let name = name.to_owned();
        crate::terminal::set_custom_font(&name);
        self.change_settings(|s| {
            s.terminal_font = i;
            s.terminal_font_name = name;
        });
        fonts::ensure_for_settings(&self.settings, tx);
        self.diag.knobs.set(&crate::terminal::TERM_FONT, i as f32);
    }

    /// Applies the terminal's font: choice `i`, or `name`, an installed family, before the default.
    /// Called without a `Tx` (e.g. on Settings leave); any on-demand font registration updates
    /// Rune's process-wide registry so windows adopt it on their next frame.
    pub fn apply_terminal_font(&mut self, i: usize, name: &str) {
        self.apply_terminal_font_with(i, name, None);
    }

    /// The terminal's font: choice `i`, or `name`, an installed family, before the default.
    pub fn set_terminal_font(&mut self, i: usize, name: &str, tx: &mut Tx) {
        tx.instant();
        self.apply_terminal_font_with(i, name, Some(tx));
    }

    /// Switches the UI font in this frame: every window lays its text out again in it.
    pub fn set_ui_font(&mut self, i: usize, tx: &mut Tx) {
        self.set_ui_font_named(i, "", tx);
    }

    /// The UI font: choice `i`, or `name`, an installed family, before the default.
    pub fn set_ui_font_named(&mut self, i: usize, name: &str, tx: &mut Tx) {
        tx.instant();
        let name = name.to_owned();
        self.change_settings(|s| {
            s.ui_font = i.min(UI_FONTS.len() - 1);
            s.ui_font_name = name;
        });
        fonts::ensure_for_settings(&self.settings, Some(tx));
        let (sans, mono) = families(&self.settings);
        tx.set_font_families(sans, mono);
    }

    /// Switches the code font in this frame.
    pub fn set_code_font(&mut self, i: usize, tx: &mut Tx) {
        self.set_code_font_named(i, "", tx);
    }

    /// The code font: choice `i`, or `name`, an installed family, before the default.
    pub fn set_code_font_named(&mut self, i: usize, name: &str, tx: &mut Tx) {
        tx.instant();
        let name = name.to_owned();
        self.change_settings(|s| {
            s.code_font = i.min(CODE_FONTS.len() - 1);
            s.code_font_name = name;
        });
        fonts::ensure_for_settings(&self.settings, Some(tx));
        let (sans, mono) = families(&self.settings);
        tx.set_font_families(sans, mono);
    }

    /// Effective reduced-motion preference on this frame, reading `system`
    /// (`Cx::system_reduced_motion`) directly so OS Reduce Motion is honoured from Frame 1.
    pub fn effective_reduced_motion(&self, system: bool) -> bool {
        rune::Tracked::untracked(&self.appearance_state.motion)
            .effective(self.settings.reduce_motion, system)
    }

    /// Effective reduced-motion preference using the most recent view reading of OS Reduce Motion.
    pub fn effective_reduced_motion_now(&self) -> bool {
        let motion = rune::Tracked::untracked(&self.appearance_state.motion);
        let setting = rune::Tracked::untracked(&self.settings).reduce_motion;
        motion.effective(setting, motion.system_reading())
    }

    /// Sets `reduced_motion` from the flag, the setting and the system; true when it changed.
    pub fn apply_reduce_motion(&mut self) -> bool {
        let on = self.appearance_state.motion.effective(
            self.settings.reduce_motion,
            self.appearance_state.motion.applied,
        );
        REDUCED_MOTION.store(on, std::sync::atomic::Ordering::Relaxed);
        let changed = on != *self.appearance_state.reduced_motion;
        *self.appearance_state.reduced_motion = on;
        changed
    }

    pub fn set_reduce_motion(&mut self, m: ReduceMotion) {
        self.change_settings(|s| s.reduce_motion = m);
        self.apply_reduce_motion();
    }

    /// Saves Settings › Appearance › Renderer (takes effect on next launch).
    pub fn set_renderer(&mut self, renderer: crate::settings::Renderer) {
        self.change_settings(|s| s.renderer = renderer);
    }

    /// Every theme in a menu from the Theme row's button, the current one checked.
    pub fn open_theme_menu(&mut self, tx: &mut Tx) {
        custom_themes::rescan_sync(self, tx);
        let themes = crate::themes::all();
        let menu = Menu::picker(opencode_i18n::t!("settings.general.row.theme.title"), themes.iter().map(|t| (t.id.clone(), t.name.clone())), &themes[crate::themes::index(&self.settings.theme)].id);
        popup::open(self, menu, "theme-select", tx, |s: &mut App, picked, tx| {
            if let Some(id) = picked {
                s.set_theme(id, tx);
            }
        });
    }

    /// Swaps the theme in this frame, as Desktop does: no crossfade.
    pub fn set_theme(&mut self, id: &str, tx: &mut Tx) {
        tx.instant();
        let id = crate::themes::all()[crate::themes::index(id)].id.clone();
        crate::themes::set_active(&id);
        self.change_settings(|s| s.theme = id);
    }
}
