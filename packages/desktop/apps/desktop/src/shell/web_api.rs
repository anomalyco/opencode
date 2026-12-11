//! Narrow host boundary for `apps/web` (`wasm32`): exposes only the bootstrap, poll, lifecycle,
//! storage, and browser-history hooks the browser entrypoint needs without leaking desktop internals.

use rune::{AppHandle, AppSpec, Tx, Waker};

use crate::{App, Route};

pub const LATE_FONTS: &[&str] = crate::LATE_FONTS;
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
pub fn set_window_scale(s: &mut App, scale: f32) {
    s.window.scale = scale;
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
