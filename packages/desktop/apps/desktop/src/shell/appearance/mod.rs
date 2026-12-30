//! Settings › Appearance, as Desktop has it (`settings/appearance/appearance.tsx`): colour
//! scheme, theme (`opencode_ui::themes`), the UI, code and terminal fonts, interface zoom and Reduce
//! motion (System / On / Off). The font rows take any family name, as Desktop's do: one of the
//! faces the app bundles picks it, and any other installed family stands before the default,
//! which Rune loads from the system by name.

mod adapter;
pub mod background;
pub mod custom_themes;
pub mod fonts;
pub(crate) mod host;
pub mod knobs;
pub mod language;
pub mod renderer;
pub mod text_rendering;

#[cfg(target_arch = "wasm32")]
pub use renderer::effective_launch_cpu_first;
#[cfg(not(target_arch = "wasm32"))]
pub use renderer::{confirm_renderer_frame, disarm_gpu_probe_on_quit, effective_launch_renderer};
pub use renderer::{
    launch_cpu_first, launch_prewarm_effects, launch_renderer, reconcile_settings_renderer,
    renderer_override, sync_renderer_boot_marker_on_save,
};

use std::cell::Cell;
use std::sync::{Arc, Mutex, PoisonError};

use rune::Tx;

use opencode_feature_settings::{Renderer, Scheme, Settings};
use opencode_ui::popup::Menu;
use opencode_ui::themes;

pub use adapter::{apply_args, poll};
use host::AppearanceHost;
pub use opencode_feature_settings::{CODE_FONTS, ReduceMotion, UI_FONTS, families, font_index};

pub(super) fn cli_arg(name: &str) -> Option<String> {
    let args = rune::extra_args();
    args.iter().position(|x| x == name).and_then(|i| args.get(i + 1).cloned())
}

pub(super) fn cli_flag(name: &str) -> bool {
    rune::extra_args().iter().any(|x| x == name)
}

static REDUCED_MOTION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Process-wide mirror of the active window's effective reduced-motion preference,
/// used by plugin `app` halves where no `&App` is on the stack.
pub(crate) fn reduced_motion_global() -> bool {
    REDUCED_MOTION.load(std::sync::atomic::Ordering::Relaxed) || cli_flag("--reduced-motion")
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
        let storage_text = adapter::launch_env().storage_text;
        Self {
            rune: storage_text(GLOBAL, "rune.settings"),
            v3: storage_text(GLOBAL, "settings.v3"),
            language: storage_text(GLOBAL, "language"),
            theme_gen: themes::generation(),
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
    settings: Settings,
}

static SETTINGS_CACHE: Mutex<Option<CachedSettings>> = Mutex::new(None);

/// Loads persisted `Settings`, reusing the cached parse across launch callers
/// (`launch_renderer`, `launch_families`, `launch_color_scheme`, `saved_mac_titlebar`,
/// `warm_launch_theme`, and `App::load_live`) whenever the three backing raw JSON entries in
/// `opencode.global.dat` (`rune.settings`, `settings.v3`, `language`) and theme generation
/// are unchanged.
///
/// Any subsequent settings write mutates at least one backing row in storage, so live edits and
/// later windows automatically bypass and refresh the cache.
pub(crate) fn load_cached_settings() -> Settings {
    (adapter::launch_env().init_features)();
    let mut guard = SETTINGS_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let before = SettingsSnapshot::capture();
    if let Some(entry) = guard.as_ref()
        && entry.snapshot.same(&before)
    {
        return entry.settings.clone();
    }
    let settings = opencode_feature_settings::load();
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

/// Returns cached `Settings` when already populated and uncontended, without calling
/// `storage::text` (`Event::TakeBoot`) or blocking on an in-flight `load_cached_settings()`.
#[cfg(not(target_arch = "wasm32"))]
fn try_cached_settings() -> Option<Settings> {
    SETTINGS_CACHE.try_lock().ok()?.as_ref().map(|entry| entry.settings.clone())
}

/// Drops the cached launch `Settings` snapshot explicitly after an out-of-band save.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn invalidate_settings_cache() {
    *SETTINGS_CACHE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Whether `id` could resolve to a disk-loaded custom theme on startup. `sync_custom_themes`
/// drops entries whose id matches a bundled theme, and an empty id resolves to [`themes::DEFAULT`].
fn may_need_custom_themes(id: &str) -> bool {
    !id.is_empty() && !themes::is_bundled(id)
}

#[cfg(not(target_arch = "wasm32"))]
fn is_default_theme(id: &str) -> bool {
    id.is_empty() || id == themes::DEFAULT
}

#[cfg(not(target_arch = "wasm32"))]
fn use_saved_launch_settings() -> bool {
    let env = adapter::launch_env();
    cli_arg("--fixture").is_none()
        && !(env.demo_requested)()
        && (!rune::is_headless() || cli_flag("--live") || (env.harness_writes_realtime)())
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_launch_theme(
    cli_theme: Option<String>,
    saved: Option<&Settings>,
) -> (String, Scheme, bool) {
    let theme_id = cli_theme
        .or_else(|| saved.map(|s| s.theme.clone()))
        .unwrap_or_else(|| themes::DEFAULT.to_owned());
    let scheme = cli_arg("--scheme")
        .map(|name| Scheme::parse(&name))
        .or_else(|| saved.map(|s| s.scheme))
        .unwrap_or_default();
    let readable = saved.is_some_and(Settings::readability);
    (theme_id, scheme, readable)
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_warm(name: &str, f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().name(name.into()).spawn(f).ok();
}

/// Prewarms the shared custom font store (`Inter` + `OpenMono`, 2.43 MiB), registers deferred lazy
/// PUA icon fonts (`OpenMono-Icons.ttf`; full registration stays deferred until the first PUA
/// glyph, though Rune's `lazy_pua` lookup may still read its SFNT header and `name` table during
/// system-family resolution), installs `rune-text`'s platform segmenter hooks, and pre-registers
/// optional `CommitMono` (1.05 MiB) when selected by `saved` or `--ui-font`/`--code-font`.
///
/// Uses `rune::text::face_weights::warm_fonts` rather than `TextSystem::for_window` so
/// `SharedDefaultFonts::for_custom` (keyed by `(ptr, len)` plus `FACE_WEIGHTS`) hits in `O(1)`
/// `Arc::clone` on window 0 (and coalesces via `OnceLock` if window 0 catches up mid-parse)
/// without mutating global `measure_scope`, querying OS font catalogs, or allocating a throwaway
/// `TextSystem`; `warm_fonts` itself leaves `font_epoch` unchanged, while
/// `register_lazy_pua_fonts` advances it on first registration.
#[cfg(not(target_arch = "wasm32"))]
fn prewarm_launch_text_system(saved: Option<&Settings>) {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let env = adapter::launch_env();
    rune::text::set_face_weights(FACE_WEIGHTS);
    rune::text::register_lazy_pua_fonts((env.lazy_pua_fonts)());
    #[cfg(any(
        target_os = "windows",
        target_vendor = "apple",
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
    ))]
    rune::text::segmenter::install();
    let eager = (env.eager_fonts)();
    if !eager.is_empty() {
        rune::text::face_weights::warm_fonts(eager);
    }
    if cli_arg("--ui-font").is_some() || cli_arg("--code-font").is_some() {
        let mut settings = saved.cloned().unwrap_or_default();
        apply_font_args(&mut settings);
        fonts::ensure_for_settings(&settings, None);
    } else if let Some(settings) = saved {
        fonts::ensure_for_settings(settings, None);
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct ReadabilityGuard {
    active: bool,
    dilated: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ReadabilityGuard {
    fn drop(&mut self) {
        opencode_ui::readability::set_frame(self.active, self.dilated);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn warm_resolved_theme(theme_id: &str, scheme: Scheme, readable: bool) {
    if may_need_custom_themes(theme_id) {
        custom_themes::warm_initial();
    }
    opencode_ui::readability::set_frame(readable, false);
    themes::set_active(theme_id);
    match scheme {
        Scheme::Dark => {
            session_view::palette::kit(&session_view::palette::pal(true));
        }
        Scheme::Light => {
            session_view::palette::kit(&session_view::palette::pal(false));
        }
        Scheme::System => {
            #[cfg(target_os = "linux")]
            let primary_dark = (adapter::launch_env().saved_appearance_dark)().unwrap_or(true);
            #[cfg(not(target_os = "linux"))]
            let primary_dark = true;
            session_view::palette::kit(&session_view::palette::pal(primary_dark));
            if !is_default_theme(theme_id) {
                session_view::palette::kit(&session_view::palette::pal(!primary_dark));
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn warm_launch_theme_and_fonts() {
    let saved = warm_launch_theme();
    prewarm_launch_text_system(saved.as_ref());
}

#[cfg(not(target_arch = "wasm32"))]
fn warm_resolved_theme_and_fonts(
    theme_id: &str,
    scheme: Scheme,
    readable: bool,
    saved: Option<&Settings>,
) {
    warm_resolved_theme(theme_id, scheme, readable);
    prewarm_launch_text_system(saved);
}

/// Warms the launch theme inline when it resolves to the prebaked default [`themes::DEFAULT`]
/// (`oc-2`) without blocking on uncached storage (either saved settings are already cached in
/// `SETTINGS_CACHE` or this run skips saved settings), then spawns `font-warm` to prewarm bundled
/// launch fonts in parallel with `EventLoop::build()` and window creation. Otherwise spawns
/// `theme-warm` so `Event::TakeBoot`, custom-theme directory scans, full `themes.min.json`
/// parsing, and bundled font prewarming stay off the UI thread without an extra thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn spawn_or_warm_launch_theme() {
    let cli_theme = cli_arg("--color-theme");
    if cli_theme.as_deref().is_some_and(|id| !is_default_theme(id)) {
        spawn_warm("theme-warm", warm_launch_theme_and_fonts);
        return;
    }
    let saved = if use_saved_launch_settings() {
        let Some(settings) = try_cached_settings() else {
            spawn_warm("theme-warm", warm_launch_theme_and_fonts);
            return;
        };
        Some(settings)
    } else {
        None
    };
    let (theme_id, scheme, readable) = resolve_launch_theme(cli_theme, saved.as_ref());
    if !is_default_theme(&theme_id) {
        spawn_warm("theme-warm", move || {
            warm_resolved_theme_and_fonts(&theme_id, scheme, readable, saved.as_ref());
        });
        return;
    }
    // Linux reads `rune.appearance` via `storage::text` for `Scheme::System`; only inline when
    // `saved` is `Some` (proving `storage` already left `Phase::Opening`).
    #[cfg(target_os = "linux")]
    if scheme == Scheme::System && saved.is_none() {
        spawn_warm("theme-warm", move || {
            warm_resolved_theme_and_fonts(&theme_id, scheme, readable, None);
        });
        return;
    }
    {
        let _readability_guard = ReadabilityGuard {
            active: opencode_ui::readability::active(),
            dilated: opencode_ui::readability::dilated(),
        };
        warm_resolved_theme(&theme_id, scheme, readable);
    }
    spawn_warm("font-warm", move || prewarm_launch_text_system(saved.as_ref()));
}

/// Warms the process-wide `Pal` and `Kit` caches for this launch's actual saved theme, readability
/// flag, and polarity first (also populating `SETTINGS_CACHE`). Explicit light/dark schemes warm
/// only the active polarity; `Scheme::System` warms the predicted polarity first, skipping the
/// opposite for the default `oc-2` theme and warming it second for other themes.
#[cfg(not(target_arch = "wasm32"))]
fn warm_launch_theme() -> Option<Settings> {
    let saved = use_saved_launch_settings().then(load_cached_settings);
    let (theme_id, scheme, readable) = resolve_launch_theme(cli_arg("--color-theme"), saved.as_ref());
    warm_resolved_theme(&theme_id, scheme, readable);
    saved
}

/// The families a window opens with: the saved settings (a fixture run's are the defaults),
/// with `--ui-font` and `--code-font` applied as `apply_args` applies them.
pub fn launch_families() -> (&'static str, &'static str) {
    (adapter::launch_env().init_features)();
    let mut settings = if cli_arg("--fixture").is_some() { Default::default() } else { load_cached_settings() };
    apply_font_args(&mut settings);
    intern_families(&settings)
}

/// Interned `(sans, mono)` family lists for `settings`, ensuring optional bundled faces are loaded.
pub(crate) fn intern_families(settings: &Settings) -> (&'static str, &'static str) {
    fonts::ensure_for_settings(settings, None);
    let (sans, mono) = families(settings);
    (intern_family(sans, &UI_FONTS), intern_family(mono, &CODE_FONTS))
}

/// The native window color scheme a window opens with: saved settings (or the default `System`
/// for fixture, demo, and non-live headless runs), with `--scheme` applied as [`apply_args`]
/// applies it.
pub fn launch_color_scheme() -> rune::ColorScheme {
    let env = adapter::launch_env();
    (env.init_features)();
    let scheme = if let Some(name) = cli_arg("--scheme") {
        Scheme::parse(&name)
    } else if cli_arg("--fixture").is_some()
        || (env.demo_requested)()
        || (rune::is_headless() && !cli_flag("--live") && !(env.launch_deferred)())
    {
        Scheme::default()
    } else {
        load_cached_settings().scheme
    };
    scheme.color_scheme()
}

/// `--ui-font <name>` and `--code-font <name>` pick a row's font by name ("SF Pro").
fn apply_font_args(settings: &mut Settings) {
    if let Some(name) = cli_arg("--ui-font") {
        settings.ui_font = font_index(&UI_FONTS, Some(&name));
    }
    if let Some(name) = cli_arg("--code-font") {
        settings.code_font = font_index(&CODE_FONTS, Some(&name));
    }
}

/// `--color-theme <id>` paints a run in one of Desktop's themes (`themes::all`), `--scheme
/// light|dark|system` in one of its modes; `--ui-font` and `--code-font` pick its fonts;
/// `--text-renderer <name>` sets Text rendering (`text_rendering::TextRenderer::name`);
/// `--table-look v2|legacy|flat` sets the Markdown table look. `--renderer auto|gpu|cpu` is
/// applied at window launch in `renderer::launch_renderer` without overriding `settings.renderer`
/// so Settings continues to display the saved preference alongside the session override note.
pub(super) fn apply_args_host(host: &mut dyn AppearanceHost) {
    let args = rune::extra_args();
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1));
    if let Some(id) = value("--color-theme") {
        host.settings_mut().theme = id.clone();
    }
    if let Some(name) = value("--scheme") {
        host.settings_mut().scheme = Scheme::parse(name);
    }
    if let Some(name) = value("--text-renderer") {
        host.settings_mut().text_renderer = text_rendering::TextRenderer::parse(Some(name));
    }
    if let Some(name) = value("--table-look") {
        knobs::apply_table_look_host(host, name);
    }
    apply_font_args(host.settings_mut());
}

/// Picks up a change in macOS's Reduce motion, finalizes any pending GPU-recovery settings reset
/// once storage is ready, and registers on-demand bundled fonts when the `Terminal font` knob
/// selects Commit Mono (redraw is triggered via `Tx::add_static_font`).
pub(super) fn poll_host(host: &mut dyn AppearanceHost, tx: &mut Tx) -> bool {
    renderer::poll_renderer_recovery();
    #[cfg(not(target_arch = "wasm32"))]
    let recovery_announced = !host.is_settings_window()
        && !host.is_fixture()
        && renderer::take_cpu_recovery_notice();
    #[cfg(not(target_arch = "wasm32"))]
    if recovery_announced {
        host.announce_cpu_renderer_recovery();
    }
    #[cfg(target_arch = "wasm32")]
    let recovery_announced = false;
    fonts::ensure_for_knobs(host.knobs_untracked(), Some(tx));
    let changed = custom_themes::poll(host, tx) || recovery_announced;
    let system = host.motion().system.get();
    if system == host.motion().applied {
        return changed;
    }
    host.motion_mut().applied = system;
    apply_reduce_motion_host(host) || changed
}

pub(super) fn apply_appearance_host(host: &mut dyn AppearanceHost) {
    language::apply_host(host);
    // Bundled themes cannot be overridden by custom themes; defer discovery to post-Frame-1
    // `custom_themes::poll` (and picker rescans when opened).
    if may_need_custom_themes(&host.settings().theme) {
        custom_themes::ensure_initial_loaded(host);
    }
    themes::set_active(&host.settings().theme);
    opencode_ui::keymap::overrides::apply(&host.settings().keybinds);
    apply_reduce_motion_host(host);
    fonts::ensure_for_settings(host.settings(), None);
    let terminal_font = host.settings().terminal_font;
    host.set_terminal_font_knob(terminal_font);
    host.set_terminal_custom_font(&host.settings().terminal_font_name);
    language::apply_spellcheck_languages(&host.settings().spellcheck_languages);
}

fn apply_terminal_font_with(host: &mut dyn AppearanceHost, i: usize, name: &str, tx: Option<&mut Tx>) {
    let name = name.to_owned();
    host.set_terminal_custom_font(&name);
    host::change_settings(host, |s| {
        s.terminal_font = i;
        s.terminal_font_name = name;
    });
    fonts::ensure_for_settings(host.settings(), tx);
    host.set_terminal_font_knob(i);
}

pub(super) fn apply_terminal_font_host(host: &mut dyn AppearanceHost, i: usize, name: &str) {
    apply_terminal_font_with(host, i, name, None);
}

pub(super) fn set_terminal_font_host(host: &mut dyn AppearanceHost, i: usize, name: &str, tx: &mut Tx) {
    tx.instant();
    apply_terminal_font_with(host, i, name, Some(tx));
}

pub(super) fn set_ui_font_host(host: &mut dyn AppearanceHost, i: usize, tx: &mut Tx) {
    set_ui_font_named_host(host, i, "", tx);
}

pub(super) fn set_ui_font_named_host(host: &mut dyn AppearanceHost, i: usize, name: &str, tx: &mut Tx) {
    tx.instant();
    let name = name.to_owned();
    host::change_settings(host, |s| {
        s.ui_font = i.min(UI_FONTS.len() - 1);
        s.ui_font_name = name;
    });
    fonts::ensure_for_settings(host.settings(), Some(tx));
    let (sans, mono) = families(host.settings());
    tx.set_font_families(sans, mono);
}

pub(super) fn set_code_font_host(host: &mut dyn AppearanceHost, i: usize, tx: &mut Tx) {
    set_code_font_named_host(host, i, "", tx);
}

pub(super) fn set_code_font_named_host(host: &mut dyn AppearanceHost, i: usize, name: &str, tx: &mut Tx) {
    tx.instant();
    let name = name.to_owned();
    host::change_settings(host, |s| {
        s.code_font = i.min(CODE_FONTS.len() - 1);
        s.code_font_name = name;
    });
    fonts::ensure_for_settings(host.settings(), Some(tx));
    let (sans, mono) = families(host.settings());
    tx.set_font_families(sans, mono);
}

pub(super) fn effective_reduced_motion_host(host: &dyn AppearanceHost, system: bool) -> bool {
    host.motion_untracked().effective(host.settings().reduce_motion, system)
}

pub(super) fn effective_reduced_motion_now_host(host: &dyn AppearanceHost) -> bool {
    let motion = host.motion_untracked();
    let setting = host.settings_untracked().reduce_motion;
    motion.effective(setting, motion.system_reading())
}

pub(super) fn apply_reduce_motion_host(host: &mut dyn AppearanceHost) -> bool {
    let on = host.motion().effective(host.settings().reduce_motion, host.motion().applied);
    REDUCED_MOTION.store(on, std::sync::atomic::Ordering::Relaxed);
    let changed = on != host.reduced_motion();
    host.set_reduced_motion(on);
    changed
}

pub(super) fn set_reduce_motion_host(host: &mut dyn AppearanceHost, m: ReduceMotion) {
    host::change_settings(host, |s| s.reduce_motion = m);
    apply_reduce_motion_host(host);
}

pub(super) fn set_renderer_host(host: &mut dyn AppearanceHost, renderer: Renderer) {
    #[cfg(not(target_arch = "wasm32"))]
    if host.persists() {
        renderer::note_user_selected_renderer(renderer);
    }
    host::change_settings(host, |s| s.renderer = renderer);
}

pub(super) fn open_theme_menu_host(host: &mut dyn AppearanceHost, tx: &mut Tx) {
    custom_themes::rescan_sync(host, tx);
    let all = themes::all();
    let menu = Menu::picker(opencode_i18n::t!("settings.general.row.theme.title"), all.iter().map(|t| (t.id.clone(), t.name.clone())), &all[themes::index(&host.settings().theme)].id);
    host.open_theme_picker(menu, "theme-select", tx);
}

pub(super) fn set_theme_host(host: &mut dyn AppearanceHost, id: &str, tx: &mut Tx) {
    tx.instant();
    let id = themes::all()[themes::index(id)].id.clone();
    themes::set_active(&id);
    host::change_settings(host, |s| s.theme = id);
}
