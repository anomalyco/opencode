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
    crate::terminal::flush_persisted();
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

#[cfg(feature = "perf-monitor")]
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

#[cfg(not(feature = "perf-monitor"))]
pub fn attach_perf(app: rune::App<App>, init: impl FnOnce() -> App + 'static) -> rune::App<App> {
    app.init(init)
}

/// Blurs `slot` only when `is_focused` reports an active text field, avoiding spurious slot
/// invalidations when touch keyboard dismissal fires while another input held focus.
fn blur_slot<T: 'static>(
    s: &mut App,
    slot: &'static opencode_kernel::Slot<T>,
    is_focused: impl FnOnce(&T) -> bool,
    clear: impl FnOnce(&mut T),
) -> bool {
    if s.kernel.slots.try_untracked(slot).is_some_and(is_focused)
        && let Some(state) = s.kernel.slots.try_get_mut(slot)
    {
        clear(state);
        return true;
    }
    false
}

fn any_settings_focused(sp: &crate::settings::pages::State) -> bool {
    sp.search.focused
        || sp.find.query.focused
        || sp.fonts.ui.focused
        || sp.fonts.code.focused
        || sp.fonts.terminal.focused
        || matches!(
            &sp.theme_picker,
            crate::settings::pages::theme_picker::State::Open { query, .. } if query.focused
        )
        || sp.shortcuts.filter.focused
        || sp.projects.filter.focused
        || sp.project.name.focused
        || sp.project.startup.focused
        || sp.secrets.editor.as_ref().is_some_and(|ed| ed.name.focused || ed.value.focused)
}

fn blur_settings_inputs(sp: &mut crate::settings::pages::State) {
    sp.search.focused = false;
    sp.find.query.focused = false;
    sp.fonts.blur();
    sp.theme_picker.blur();
    sp.shortcuts.filter.focused = false;
    sp.projects.filter.focused = false;
    sp.project.name.focused = false;
    sp.project.startup.focused = false;
    sp.secrets.blur();
}

/// Clears focus across non-rename text inputs (composer, search, suggestions, pickers, dialogs,
/// settings, find, switchers, files/terminal find, question/quote editors, automations, sidebar
/// filter, and plugin editors) when the OS soft keyboard dismisses on touch. Inline rename
/// editors are intentionally left to Rune's own focused-editor blur so unrelated `focusout`
/// events cannot prematurely commit or cancel an active rename.
pub fn dismiss_touch_keyboard(s: &mut App) -> bool {
    let mut changed = false;
    if rune::Tracked::untracked(&s.composer).focused {
        s.composer.focused = false;
        changed = true;
    }
    if rune::Tracked::untracked(&s.search).focused {
        s.search.focused = false;
        changed = true;
    }
    if s.composer_ext.pickers.search.focused {
        s.composer_ext.pickers.search.focused = false;
        changed = true;
    }
    if s.composer_ext.pickers.manage.as_ref().is_some_and(|m| m.search.focused)
        && let Some(m) = s.composer_ext.pickers.manage.as_mut()
    {
        m.search.focused = false;
        changed = true;
    }
    changed |= blur_slot(
        s,
        &crate::suggestions::SUGGEST,
        |sg| sg.search.focused,
        |sg| sg.search.focused = false,
    );
    changed |= blur_slot(
        s,
        &crate::settings::SETTINGS_PAGES,
        any_settings_focused,
        blur_settings_inputs,
    );
    changed |= blur_slot(
        s,
        &crate::find::FIND,
        |f| f.input.focused,
        |f| f.input.focused = false,
    );
    changed |= crate::workspace::search::split::blur(s, crate::workspace::search::split::Target::Switcher);
    changed |= crate::workspace::search::split::blur(s, crate::workspace::search::split::Target::Project);
    // Modal rename dialog uses explicit Save/Cancel actions (no blur-commit); leave inline
    // `m.edit` to Rune's own editor blur handling.
    changed |= blur_slot(
        s,
        &crate::session_menu::MENUS,
        |m| m.dialog_edit.focused,
        |m| m.dialog_edit.focused = false,
    );
    changed |= blur_slot(
        s,
        &crate::connect::CONNECT,
        |c| {
            c.dialog()
                .is_some_and(|o| o.search.focused || o.entry.focused || o.field.focused)
        },
        |c| {
            if let Some(o) = c.dialog_mut() {
                o.search.focused = false;
                o.entry.focused = false;
                o.field.focused = false;
            }
        },
    );
    changed |= blur_slot(
        s,
        &crate::mcp::MCP,
        |m| m.open.as_ref().is_some_and(|d| d.search.focused),
        |m| {
            if let Some(d) = m.open.as_mut() {
                d.search.focused = false;
            }
        },
    );
    changed |= blur_slot(
        s,
        &crate::servers::connect_screen::CONNECT_SCREEN,
        |c| c.link.focused || c.url.focused || c.password.is_focused(),
        |c| {
            c.link.focused = false;
            c.url.focused = false;
            c.password.set_focused(false);
        },
    );
    changed |= blur_slot(
        s,
        &crate::servers::dialog::DIALOG,
        |d| d.link.focused || d.url.focused || d.name.focused || d.password.is_focused(),
        |d| {
            d.link.focused = false;
            d.url.focused = false;
            d.name.focused = false;
            d.password.set_focused(false);
        },
    );
    changed |= blur_slot(
        s,
        &crate::projects::REMOTE_PICKER,
        |p| p.open().is_some_and(|o| o.input.focused),
        |p| {
            if let Some(o) = p.open_mut() {
                o.input.focused = false;
            }
        },
    );
    changed |= blur_slot(
        s,
        &crate::projects::HOME_STATE,
        |h| match &h.browser {
            crate::projects::home::Browser::Projects { search, .. }
            | crate::projects::home::Browser::History { search, .. } => search.focused,
            crate::projects::home::Browser::Closed => false,
        },
        |h| match &mut h.browser {
            crate::projects::home::Browser::Projects { search, .. }
            | crate::projects::home::Browser::History { search, .. } => search.focused = false,
            crate::projects::home::Browser::Closed => {}
        },
    );
    changed |= blur_slot(
        s,
        &crate::new_worktree::NEW_WORKTREE,
        |nw| nw.picker.search.focused,
        |nw| nw.picker.search.focused = false,
    );
    changed |= blur_slot(
        s,
        &crate::message_nav::JUMP,
        |j| j.search.focused,
        |j| j.search.focused = false,
    );
    changed |= blur_slot(
        s,
        &crate::fork::FORK,
        |f| f.search.focused,
        |f| f.search.focused = false,
    );
    changed |= crate::files::split::ready_module(s).is_some_and(|m| (m.blur_files_find)(s));
    changed |= crate::terminal::split::blur_find(s);
    changed |= blur_slot(
        s,
        &crate::question::QUESTION,
        |q| q.typed.values().any(|e| e.focused),
        |q| {
            for edit in q.typed.values_mut() {
                edit.focused = false;
            }
        },
    );
    changed |= blur_slot(
        s,
        &crate::quote::QUOTE,
        |q| q.comment.draft().is_some_and(|d| d.focused),
        |q| {
            if let Some(d) = q.comment.draft_mut() {
                d.focused = false;
            }
        },
    );
    changed |= crate::automations::split::blur_query(s);
    if crate::plugin_host::field_focused(s) {
        crate::plugin_host::blur_fields(s);
        changed = true;
    }
    changed
}

/// Like [`dismiss_touch_keyboard`], and also clears Rune's active text focus via [`Tx::blur`]
/// only when a text input is focused (preserving focus on buttons and non-text controls).
pub fn dismiss_touch_keyboard_tx(s: &mut App, tx: &mut Tx) -> bool {
    let changed = dismiss_touch_keyboard(s);
    let had_text_focus = tx.text_focused();
    if had_text_focus {
        tx.blur();
    }
    changed || had_text_focus
}

/// Where the window is, as the page's address names it: the web app's routes (`/`, `/settings`,
/// `/automations`, `/new-session`, `/server/<base64 server>/session/<id>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page<'a> {
    Home,
    Settings,
    Automations,
    NewSession,
    Session { server: &'a str, id: &'a str },
}

impl Page<'_> {
    /// The address under the page's mount, without a leading `/`: empty for Home.
    pub fn path(&self) -> String {
        match self {
            Page::Home => String::new(),
            Page::Settings => "settings".to_owned(),
            Page::Automations => "automations".to_owned(),
            Page::NewSession => "new-session".to_owned(),
            Page::Session { server, id } => {
                ["server/", &opencode_kit::servers::key::base64_url_encode(server.as_bytes()), "/session/", id].concat()
            }
        }
    }
}

/// The page the window shows; Settings over any route.
pub fn page(s: &App) -> Page<'_> {
    if s.settings_open() {
        return Page::Settings;
    }
    match &*s.route {
        Route::Home => Page::Home,
        Route::Automations => Page::Automations,
        Route::Draft(_) => Page::NewSession,
        Route::Session { server, id } => Page::Session { server: server.as_str(), id },
    }
}

pub fn open_automations(s: &mut App, tx: &mut Tx) {
    crate::surfaces::automations::open(s, tx);
}
