//! Narrow host boundary for `apps/web` (`wasm32`): exposes only the bootstrap, poll, lifecycle,
//! storage, and browser-history hooks the browser entrypoint needs without leaking desktop internals.

use rune::{AppHandle, AppSpec, Tx, Waker};

use crate::{App, Route};

pub const EAGER_FONT_URLS: &[&str] = crate::EAGER_FONT_URLS;
pub const LATE_FONTS: &[&str] = crate::LATE_FONTS;
pub fn is_commit_mono_font(url: &str) -> bool {
    crate::appearance::fonts::is_commit_mono_url(url)
}
#[cfg(feature = "web-preview")]
pub const PREVIEW_STORY: &str = crate::stories::COMPOSER_STORY_PATH;

pub fn arg(name: &str) -> Option<String> {
    crate::arg(name)
}
pub fn init_features() {
    crate::init_features();
}
pub fn new_app() -> App {
    App::new()
}
#[cfg(feature = "web-preview")]
pub fn new_preview_app() -> App {
    App::new_preview()
}
pub fn launch_families() -> (&'static str, &'static str) {
    crate::appearance::launch_families()
}
pub fn launch_cpu_only() -> bool {
    crate::appearance::effective_launch_renderer().cpu_first() == rune::CpuFirst::Only
}
pub fn spec(init: fn() -> App) -> AppSpec<App> {
    crate::spec(init)
}
pub fn rune_app(spec: AppSpec<App>) -> rune::App<App> {
    crate::rune_app(spec)
}
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    crate::poll(s, now, tx)
}
pub fn rest(s: &mut App, tx: &mut Tx) -> bool {
    App::rest(s, tx)
}
pub fn active_trim(s: &mut App, tx: &mut Tx) -> bool {
    App::active_trim(s, tx)
}
pub fn storage_start() {
    crate::storage::start();
}
pub fn storage_presented() {
    crate::storage::presented();
}
pub fn storage_flush(reason: opencode_storage::FlushReason, wait: bool) {
    crate::storage::flush(reason, wait);
}
pub fn launch_defer() {
    crate::launch::defer();
}
pub fn launch_start_first_reads() {
    crate::launch::start_first_reads();
}
pub fn launch_inbox_waker(handle: AppHandle<App>) -> Waker {
    crate::launch::inbox_waker(handle)
}
pub fn launch_ready(s: &mut App, tx: &mut Tx) -> bool {
    crate::launch::ready(s, tx)
}
pub fn view_scale(s: &App) -> f32 {
    crate::windows::view_scale(s)
}
pub fn set_window_scale(s: &mut App, scale: f32) -> bool {
    if rune::Tracked::untracked(&s.window).scale.to_bits() == scale.to_bits() {
        return false;
    }
    s.window.scale = scale;
    true
}
/// Reads the browser's CSS viewport height divided by `zoom`, returning `0.0` when unavailable.
fn web_viewport_height(zoom: f32) -> f32 {
    let Some(css_height) = web_sys::window()
        .and_then(|w| w.inner_height().ok())
        .and_then(|v| v.as_f64())
        .map(|v| v as f32)
        .filter(|&v| v.is_finite() && v > 0.0)
    else {
        return 0.0;
    };
    let height = css_height / zoom.clamp(0.25, 4.0);
    if height.is_finite() && height > 0.0 { height } else { 0.0 }
}

/// Seeds narrow layout state from the initial CSS viewport dimensions before Frame 0 so phones
/// (portrait or landscape) render the narrow layout immediately instead of shaping an 820 pt
/// desktop layout and discarding it.
pub fn seed_narrow(s: &mut App, css_width: f32) {
    let zoom = s.effective_zoom().clamp(0.25, 4.0);
    let raw_width = css_width / zoom;
    if raw_width.is_finite() && raw_width > 0.0 {
        let height = web_viewport_height(zoom);
        let touch = session_view::style::touch_controls();
        let width = if crate::narrow::machine::is_narrow_viewport(raw_width, height, touch) {
            raw_width
        } else {
            raw_width.min(crate::narrow::machine::BREAKPOINT)
        };
        let narrow = s.layout.narrow.measure_viewport(width, height, touch);
        session_view::style::set_narrow(narrow);
    }
}

pub fn set_inbox_wake(s: &mut App, wake: Waker) {
    s.launch.inbox_wake = Some(wake);
}
pub fn terminal_flush() {
    crate::terminal::persist::flush();
}
pub fn nav_index(s: &App) -> usize {
    s.nav.index()
}
pub fn navigate(s: &mut App, forward: bool, tx: &mut Tx) -> bool {
    s.navigate(forward, tx)
}
pub fn settings_open(s: &App) -> bool {
    s.settings_open()
}

pub fn attach_perf(app: rune::App<App>, init: impl FnOnce() -> App + 'static) -> rune::App<App> {
    let perf = crate::shell::perf::WindowHandle::new();
    let (perf_init, perf_obs) = (perf.clone(), perf.clone());
    app.init(move || {
        let mut s = init();
        crate::shell::perf::install(&mut s, perf_init);
        s
    })
    .on_frame_observation_when(perf.gate(), move |ev| perf_obs.observe(ev))
}

pub fn dismiss_touch_keyboard(s: &mut App) -> bool {
    let changed = s.composer.focused
        || s.kernel
            .slots
            .get(&crate::suggestions::SUGGEST)
            .search
            .focused;
    s.composer.focused = false;
    s.kernel
        .slots
        .get_mut(&crate::suggestions::SUGGEST)
        .search
        .focused = false;
    changed
}

pub fn active_session_id(s: &App) -> Option<&str> {
    match &*s.route {
        Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    }
}
