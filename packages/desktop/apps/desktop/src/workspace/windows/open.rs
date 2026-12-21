//! Opening windows: every window saved at the last quit at launch (Desktop's `restore`), and a
//! new one in the running app (`window.new`, a torn-out tab).

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;

#[cfg(not(target_arch = "wasm32"))]
use session_view::composer::mode::Mode;

use rune::WindowHandle;
#[cfg(not(target_arch = "wasm32"))]
use rune::{AppSpec, Display, WindowSpec};

#[cfg(not(target_arch = "wasm32"))]
use super::Window;
#[cfg(not(target_arch = "wasm32"))]
use super::peer;
#[cfg(not(target_arch = "wasm32"))]
use super::register;
#[cfg(not(target_arch = "wasm32"))]
use super::store::{self, Frame};
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::Route;
#[cfg(not(target_arch = "wasm32"))]
use crate::tabs::Tab;

/// What a window opened from another starts with: the tabs it moves, each with its server, and
/// their drafts. It shows them at once from their servers' shared copies (`servers::runtime`).
#[cfg(not(target_arch = "wasm32"))]
pub struct Seed {
    pub tabs: Vec<Tab>,
    pub route: Route,
    pub drafts: HashMap<String, String>,
    /// The moving drafts' attachments, quotes and pills.
    parked: HashMap<String, crate::restore::Parked>,
    /// The moving drafts in shell mode, which they keep.
    shell: Vec<String>,
    default_dir: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl Seed {
    /// `tabs` (with their drafts) moving out of `s` into the new window, `route` showing, in
    /// `s`'s session data.
    pub fn from(s: &App, tabs: Vec<Tab>, route: Route) -> Seed {
        Seed {
            drafts: tabs.iter().filter_map(|t| Some((t.id.clone(), s.draft_text(&t.id)?))).collect(),
            parked: tabs.iter().filter_map(|t| Some((t.id.clone(), s.draft_parked(&t.id)?))).collect(),
            shell: tabs.iter().filter(|t| s.draft_mode(&t.id) == Mode::Shell).map(|t| t.id.clone()).collect(),
            tabs,
            route,
            default_dir: (*s.default_dir).clone(),
        }
    }
}

/// Pure-`Send` pre-Frame-0 boot-packet decode bundle staged ahead of `App::new_window`.
///
/// Decodes `Settings`, `WindowDoc`, `SavedList`, saved catalog, and saved gutters using only pure
/// `Send` state (with zero global/shared mutations until `App::load_live` confirms eligibility) so
/// `window_with_boot()` and `lib.rs` run prewarm through Rune's `App::init_send` without adding
/// any fields to `struct App`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct PrewarmedWindowBoot {
    window_id: String,
    window_doc: Option<opencode_servers::tabs::WindowDoc>,
    settings: crate::settings::Settings,
    saved_list: Option<crate::launch::saved_list::PrewarmedSavedList>,
    saved_catalog: Option<crate::launch::saved_catalog::PrewarmedCatalog>,
    saved_gutters: Option<crate::launch::saved_gutters::PrewarmedGutters>,
}

/// Whether a window's pure-`Send` [`PrewarmedWindowBoot`] bundle has already been evaluated.
#[cfg(not(target_arch = "wasm32"))]
enum BootHandoff {
    /// Not yet evaluated (`open_rest`, `new_window`, `open_settings_window`, or torn windows).
    Unloaded,
    /// Already evaluated during window-0 launch prewarm (`None` on fixture/demo/non-live runs).
    Loaded(Option<PrewarmedWindowBoot>),
}

#[cfg(not(target_arch = "wasm32"))]
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<PrewarmedWindowBoot>();
    assert_send::<BootHandoff>();
    assert_send::<(Window, Option<PrewarmedWindowBoot>)>();
};

#[cfg(not(target_arch = "wasm32"))]
impl PrewarmedWindowBoot {
    /// Decodes the pure-`Send` pre-Frame-0 boot bundle for `window_id` from storage/boot-packet
    /// rows. Returns `None` on fixture, demo, or non-live headless runs.
    pub(crate) fn load(window_id: &str, is_settings: bool) -> Option<Self> {
        let fixture_path = crate::arg("--fixture");
        let deferred = fixture_path.is_none() && crate::launch::deferred();
        let want_live = fixture_path.is_none()
            && !crate::demo::requested()
            && (deferred || crate::flag("--live") || !crate::headless());
        if !want_live {
            return None;
        }
        let settings = crate::appearance::load_cached_settings();
        let window_doc = (!is_settings && !window_id.is_empty()).then(|| {
            let rows = crate::storage::window_rows(window_id);
            opencode_feature_restore::doc::read_window_from_rows(window_id, rows, crate::storage::doc)
        });
        let local_disabled = settings.disable_local_server || crate::servers::local_server_disabled();
        let want_saved = deferred && !local_disabled && crate::attended() && crate::storage::boot_packet().is_some();
        let (saved_list, saved_catalog, saved_gutters) = if want_saved {
            let server_base = crate::launch::initial_server().base;
            (
                crate::launch::saved_list::prewarm(&server_base),
                crate::launch::saved_catalog::prewarm(&server_base),
                crate::launch::saved_gutters::prewarm(),
            )
        } else {
            (None, None, None)
        };
        Some(Self { window_id: window_id.to_owned(), window_doc, settings, saved_list, saved_catalog, saved_gutters })
    }

    /// Installs the pre-decoded bundle into one-shot staging slots consumed by `App::new_window`.
    fn install(self) {
        // `settings` already populated `SETTINGS_CACHE` during `load`.
        let _ = self.settings;
        if let Some(doc) = self.window_doc { opencode_feature_restore::doc::stage_prewarmed_window_doc(self.window_id, doc); }
        if let Some(list) = self.saved_list { crate::launch::saved_list::stage_prewarmed(list); }
        if let Some(catalog) = self.saved_catalog { crate::launch::saved_catalog::stage_prewarmed(catalog); }
        if let Some(gutters) = self.saved_gutters { crate::launch::saved_gutters::stage_prewarmed(gutters); }
    }

    /// Drops any unconsumed staging entries once `App::new_window` finishes.
    fn clear_staged() {
        opencode_feature_restore::doc::clear_prewarmed_window_doc();
        crate::launch::saved_list::clear_prewarmed();
        crate::launch::saved_catalog::clear_prewarmed();
        crate::launch::saved_gutters::clear_prewarmed();
    }
}
impl App {
    /// Builds a window `App` after staging an optional pure-`Send` [`PrewarmedWindowBoot`] bundle.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn new_in_prewarmed(w: Window, boot: Option<PrewarmedWindowBoot>) -> App {
        struct ClearOnDrop;
        impl Drop for ClearOnDrop { fn drop(&mut self) { PrewarmedWindowBoot::clear_staged(); } }
        let _clear = ClearOnDrop;
        if let Some(boot) = boot { boot.install(); }
        Self::new_in(w)
    }

    /// Prewarms the default initial window identity and its pure-`Send` [`PrewarmedWindowBoot`]
    /// bundle off the main thread for `App::init_send` in `lib.rs`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn prewarm_initial() -> (Window, Option<PrewarmedWindowBoot>) {
        let w = super::initial_window();
        let boot = PrewarmedWindowBoot::load(&w.id, w.is_settings());
        (w, boot)
    }

    /// The window's first state: its saved tabs and page, then what its opener gave it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn new_in(mut w: Window) -> App {
        let seed = w.seed.take();
        let settings_target = w.settings_target.take();
        let mut app = App::new_window(w);
        if let Some(seed) = seed {
            app.plant(seed);
        }
        if let Some((page, server)) = settings_target {
            app.open_settings_window_target(page, server);
        }
        app
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn plant(&mut self, seed: Seed) {
        *self.default_dir = seed.default_dir;
        *self.tabs = seed.tabs;
        let owners: Vec<(String, opencode_kit::servers::ServerKey)> = self.tabs.iter().filter(|t| !t.is_draft()).map(|t| (t.id.clone(), t.server.clone())).collect();
        let r = self.kernel.slots.get_mut(&crate::restore::RESTORE);
        for (id, text) in seed.drafts {
            let owner = owners.iter().find(|(tid, _)| tid == &id).map(|(_, srv)| srv.clone());
            r.set_draft_text(id.clone(), text);
            if let Some(srv) = owner { r.set_draft_owner(id, srv); }
        }
        r.parked.extend(seed.parked);
        for id in seed.shell {
            self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).park(id, Mode::Shell);
        }
        *self.route = seed.route;
        // Before the window's first turn: the page's server's copy comes in for this, and goes back.
        peer::in_turn(self, |s| {
            s.set_media_fetch();
            s.show_draft();
            s.save_tabs();
        });
    }

    /// Draft `id`'s mode, the open one's from the composer (or its stashed queue-edit mode).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn draft_mode(&self, id: &str) -> Mode {
        if let Some((_, _, mode)) = self.active_queue_edit_stash(id) {
            return mode;
        }
        if self.kernel.slots.get(&crate::restore::RESTORE).shown.as_deref() == Some(id) {
            return self.kernel.slots.get(&crate::add_menu::ADD_MENU).mode;
        }
        self.kernel.slots.get(&crate::add_menu::ADD_MENU).parked().find(|(k, _)| *k == id).map_or(Mode::Normal, |(_, m)| m)
    }

    /// The composer words kept for tab `id`, the open one's from the composer (or its stashed queue-edit draft).
    pub(crate) fn draft_text(&self, id: &str) -> Option<String> {
        if let Some((stash, _, _)) = self.active_queue_edit_stash(id) {
            return Some(stash.entry.text).filter(|t| !t.trim().is_empty());
        }
        let r = self.kernel.slots.get(&crate::restore::RESTORE);
        let text = if r.shown.as_deref() == Some(id) { Some(self.composer.text.clone()) } else { r.draft_text_owned(id) };
        text.filter(|t| !t.trim().is_empty())
    }
}

/// How many windows the launch opened (`launch`), for the launch trace at quit.
#[cfg(not(target_arch = "wasm32"))]
static OPENED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(not(target_arch = "wasm32"))]
pub fn opened() -> usize {
    OPENED.load(std::sync::atomic::Ordering::Relaxed)
}

/// The displays the launch found, which a window reopened later fits its frame to (Rune tells
/// the displays only to the launch).
#[cfg(not(target_arch = "wasm32"))]
static DISPLAYS: std::sync::Mutex<Vec<Display>> = std::sync::Mutex::new(Vec::new());

/// Where a window saved at `f` opens now: [`super::placement::fit`] on the launch's displays,
/// or `f` as it is without them.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn refit(f: Frame) -> Option<Frame> {
    let displays = DISPLAYS.lock().unwrap_or_else(|e| e.into_inner());
    if displays.is_empty() {
        return Some(f);
    }
    super::placement::fit(f, &displays)
}

/// Scale of the display `frame` opens on, else the primary display's, before the OS window exists
/// (or on Wayland, where `WindowHandle::placement` hides positions).
#[cfg(not(target_arch = "wasm32"))]
fn display_scale(frame: Option<&Frame>) -> Option<f32> {
    let displays = DISPLAYS.lock().unwrap_or_else(|e| e.into_inner());
    let bounds = |d: &Display| [d.position.0, d.position.1, d.size.0 as i32, d.size.1 as i32];
    let by_frame = frame.and_then(|f| {
        let by_pos = f.x.zip(f.y).and_then(|(x, y)| {
            let (cx, cy) = (x + f.width as i32 / 2, y + f.height as i32 / 2);
            displays.iter().find(|d| {
                let b = bounds(d);
                cx >= b[0] && cy >= b[1] && cx < b[0] + b[2] && cy < b[1] + b[3]
            })
        });
        by_pos.or_else(|| f.display.and_then(|saved| displays.iter().find(|d| bounds(d) == saved)))
    });
    by_frame.or_else(|| displays.iter().find(|d| d.primary)).or_else(|| displays.first()).map(|d| d.scale as f32)
}

/// The windows saved at the last quit after the first, with where each opens: [`open_rest`]
/// opens them once the first one takes input.
#[cfg(not(target_arch = "wasm32"))]
static REST: std::sync::Mutex<Vec<(String, Option<Frame>)>> = std::sync::Mutex::new(Vec::new());

/// Deferred launch window ids still waiting in [`REST`], in launch order.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn rest_ids() -> Vec<String> {
    REST.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(id, _)| id.clone()).collect()
}

/// Removes and returns all deferred launch window ids waiting in [`REST`], in launch order.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn take_rest() -> Vec<String> {
    std::mem::take(&mut *REST.lock().unwrap_or_else(|e| e.into_inner())).into_iter().map(|(id, _)| id).collect()
}

/// Opens the launch's next saved window after the first, once the loop has waited for input
/// (`input.ready`): one per turn. Rune builds every window it is given at launch, and draws each
/// one's first frame, before the first of them takes a key (two saved windows: input 65-76 ms
/// after `main`, against 42-50 with one; strobe `rec_74d5a1`, `rec_4b5e43`, `rec_b46005`), so the launch gives
/// it the first window alone. Answers when to look again while one is left to open: a moment
/// later while the loop hasn't waited yet (a wake at once would keep it from waiting), else at
/// the next turn.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_rest(_s: &App) -> Option<std::time::Duration> {
    if rune::quitting() {
        return None;
    }
    let (id, frame) = {
        let mut rest = REST.lock().unwrap_or_else(|e| e.into_inner());
        if rest.is_empty() {
            return None;
        }
        if !rune::marks::marks().iter().any(|(name, _)| *name == "input.ready") {
            return Some(std::time::Duration::from_millis(2));
        }
        let next = rest.remove(0);
        super::note_opening(&next.0);
        next
    };
    rune::marks::mark("window.rest.open");
    let handle = rune::open_window(window(Window::new(id.clone(), false), frame));
    super::attach_opening_handle(&id, handle);
    (!REST.lock().unwrap_or_else(|e| e.into_inner()).is_empty()).then_some(std::time::Duration::ZERO)
}

/// Pre-decoded window-0 launch bundle produced on `"desktop-boot-prewarm"` while the OS event
/// loop initializes in parallel.
#[cfg(not(target_arch = "wasm32"))]
struct LaunchPrewarm {
    ids: Vec<String>,
    fresh: bool,
    boot: Option<PrewarmedWindowBoot>,
}

#[cfg(not(target_arch = "wasm32"))]
impl LaunchPrewarm {
    fn run() -> Self {
        let (ids, fresh) = store::launch_ids();
        let boot = PrewarmedWindowBoot::load(&ids[0], false);
        Self { ids, fresh, boot }
    }
}

/// Explicit lifecycle state machine for window-0's background launch prewarm worker.
#[cfg(not(target_arch = "wasm32"))]
enum LaunchPrewarmState {
    /// Worker has not been spawned yet (or thread spawn failed, so `Take` runs synchronously).
    Cold,
    /// `"desktop-boot-prewarm"` is decoding window-0 state in parallel with `EventLoop::build()`.
    Running(std::thread::JoinHandle<LaunchPrewarm>),
    /// Prewarm result has been consumed or reaped on drop.
    Taken,
}

#[cfg(not(target_arch = "wasm32"))]
enum LaunchPrewarmEvent {
    Start,
    Spawned(std::thread::JoinHandle<LaunchPrewarm>),
    Take,
    Drop,
}

#[cfg(not(target_arch = "wasm32"))]
enum LaunchPrewarmEffect {
    Spawn,
    RunSync,
    Join(std::thread::JoinHandle<LaunchPrewarm>),
    Reap(std::thread::JoinHandle<LaunchPrewarm>),
    Noop,
}

/// Pure transition function for [`LaunchPrewarmState`]: callers execute the returned effect so
/// `Taken` never re-runs launch initialization and drop always reaps any in-flight worker.
#[cfg(not(target_arch = "wasm32"))]
fn step_launch_prewarm(
    state: &mut LaunchPrewarmState,
    event: LaunchPrewarmEvent,
) -> LaunchPrewarmEffect {
    match (std::mem::replace(state, LaunchPrewarmState::Taken), event) {
        (LaunchPrewarmState::Cold, LaunchPrewarmEvent::Start) => {
            *state = LaunchPrewarmState::Cold;
            LaunchPrewarmEffect::Spawn
        }
        (LaunchPrewarmState::Cold, LaunchPrewarmEvent::Spawned(handle)) => {
            *state = LaunchPrewarmState::Running(handle);
            LaunchPrewarmEffect::Noop
        }
        (LaunchPrewarmState::Cold, LaunchPrewarmEvent::Take) => LaunchPrewarmEffect::RunSync,
        (LaunchPrewarmState::Running(handle), LaunchPrewarmEvent::Take) => {
            LaunchPrewarmEffect::Join(handle)
        }
        (LaunchPrewarmState::Running(handle), LaunchPrewarmEvent::Drop) => {
            LaunchPrewarmEffect::Reap(handle)
        }
        (LaunchPrewarmState::Running(handle), LaunchPrewarmEvent::Start) => {
            *state = LaunchPrewarmState::Running(handle);
            LaunchPrewarmEffect::Noop
        }
        (LaunchPrewarmState::Running(prev), LaunchPrewarmEvent::Spawned(extra)) => {
            *state = LaunchPrewarmState::Running(prev);
            LaunchPrewarmEffect::Reap(extra)
        }
        (LaunchPrewarmState::Cold, LaunchPrewarmEvent::Drop)
        | (
            LaunchPrewarmState::Taken,
            LaunchPrewarmEvent::Start | LaunchPrewarmEvent::Take | LaunchPrewarmEvent::Drop,
        ) => LaunchPrewarmEffect::Noop,
        (LaunchPrewarmState::Taken, LaunchPrewarmEvent::Spawned(extra)) => {
            LaunchPrewarmEffect::Reap(extra)
        }
    }
}

/// RAII slot wrapping [`LaunchPrewarmState`] so an in-flight `"desktop-boot-prewarm"` worker is
/// joined and reaped cleanly if launch aborts or unwinds before [`Self::take`].
#[cfg(not(target_arch = "wasm32"))]
struct LaunchPrewarmSlot(LaunchPrewarmState);

#[cfg(not(target_arch = "wasm32"))]
impl LaunchPrewarmSlot {
    fn start(&mut self) {
        if let LaunchPrewarmEffect::Spawn =
            step_launch_prewarm(&mut self.0, LaunchPrewarmEvent::Start)
            && let Ok(handle) = std::thread::Builder::new()
                .name("desktop-boot-prewarm".into())
                .spawn(LaunchPrewarm::run)
            && let LaunchPrewarmEffect::Reap(extra) =
                step_launch_prewarm(&mut self.0, LaunchPrewarmEvent::Spawned(handle))
        {
            let _reaped = extra.join().is_ok();
        }
    }

    fn take(mut self) -> Option<LaunchPrewarm> {
        match step_launch_prewarm(&mut self.0, LaunchPrewarmEvent::Take) {
            LaunchPrewarmEffect::RunSync => Some(LaunchPrewarm::run()),
            LaunchPrewarmEffect::Join(handle) => match handle.join() {
                Ok(prewarm) => Some(prewarm),
                Err(payload) => std::panic::resume_unwind(payload),
            },
            LaunchPrewarmEffect::Spawn
            | LaunchPrewarmEffect::Reap(_)
            | LaunchPrewarmEffect::Noop => None,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for LaunchPrewarmSlot {
    fn drop(&mut self) {
        if let LaunchPrewarmEffect::Reap(handle) =
            step_launch_prewarm(&mut self.0, LaunchPrewarmEvent::Drop)
        {
            let _reaped = handle.join().is_ok();
        }
    }
}

/// Opens the first window saved at the last quit, or one for a new profile, where it was, and
/// leaves the other saved windows to [`open_rest`]. The list and window-0's boot bundle decode on
/// `"desktop-boot-prewarm"` in parallel with native `EventLoop::build()`; a list that didn't
/// change isn't written again (`store::launch_ids`). Returns when the app quits, unless it ends
/// at once (`rune::fast_exit`).
#[cfg(not(target_arch = "wasm32"))]
pub fn launch() {
    let mut prewarm = LaunchPrewarmSlot(LaunchPrewarmState::Cold);
    prewarm.start();
    // Pass the launch `CpuFirst` mode up front so Rune skips its internal macOS Metal prewarm
    // when saved `Renderer::Cpu` (`CpuFirst::Only`) is active; each window also configures
    // `.cpu_first(launch_cpu_first())` through `crate::rune_app`.
    rune::run_windows_with_cpu_first(
        rune::RunOptions::default(),
        crate::appearance::launch_cpu_first(),
        move |displays: &[Display]| {
            *DISPLAYS.lock().unwrap_or_else(|e| e.into_inner()) = displays.to_vec();
            let Some(LaunchPrewarm { ids, fresh, boot }) = prewarm.take() else {
                return Vec::new();
            };
            OPENED.store(ids.len(), std::sync::atomic::Ordering::Relaxed);
            // Nothing saved (a new profile): where Desktop's first window opens.
            let frame = |id: &str| store::load_frame_for(id, displays).or_else(|| super::placement::first(displays));
            *REST.lock().unwrap_or_else(|e| e.into_inner()) = ids.iter().skip(1).map(|id| (id.clone(), frame(id))).collect();
            super::note_opening(&ids[0]);
            vec![window_with_boot(Window::new(ids[0].clone(), fresh), frame(&ids[0]), BootHandoff::Loaded(boot)).boxed()]
        },
    );
}

/// New Window: another window of this app, on the same server, showing Home (Desktop's
/// `window.new`, a fresh window id with nothing saved). Browsers run single-window.
pub fn new_window(s: &App) -> Option<WindowHandle> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        open(s, Window::new(store::new_id(), false), None, false)
    }
}

/// Opens (or focuses and navigates) the singleton popped-out Settings window
/// (`packages/desktop/src/main/windows/index.ts` `openSettings`, `opencode#67759`).
#[cfg(target_arch = "wasm32")]
pub fn open_settings_window(_s: &App, _page: crate::settings::pages::Page, _server: opencode_kit::servers::ServerKey) -> bool {
    false
}

/// Opens (or focuses and navigates) the singleton popped-out Settings window
/// (`packages/desktop/src/main/windows/index.ts` `openSettings`, `opencode#67759`).
#[cfg(not(target_arch = "wasm32"))]
pub fn open_settings_window(s: &App, page: crate::settings::pages::Page, server: opencode_kit::servers::ServerKey) -> bool {
    if !s.persists() || s.window.id.is_empty() {
        return false;
    }
    let existing = super::settings_window();
    if let Some((handle, app)) = existing {
        app.update(move |win, tx| {
            win.navigate_settings_window(page, server, tx);
        });
        handle.focus();
        return true;
    }
    let frame = {
        let displays = DISPLAYS.lock().unwrap_or_else(|e| e.into_inner());
        store::load_frame_for(super::SETTINGS_WINDOW_ID, &displays)
            .or_else(|| super::placement::settings_default(&displays))
    };
    open(s, Window::settings(page, server), frame, false).is_some()
}

/// Opens `w` beside the open ones: at `frame` (else where the system puts a new window), and
/// `inactive`, without taking focus from the window the user works in.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn open(s: &App, w: Window, frame: Option<Frame>, inactive: bool) -> Option<WindowHandle> {
    if !s.persists() || s.window.id.is_empty() {
        return None;
    }
    // A torn-out tab's window joins the saved list only if it stays (`life`).
    let saved_id = w.life.saved().then(|| w.id.clone());
    if let Some(id) = saved_id.as_deref() {
        super::note_opening(id);
        store::save_ids(&super::saved_ids());
    }
    let spec = window(w, frame);
    let handle = rune::open_window(if inactive { spec.inactive() } else { spec });
    if let Some(id) = saved_id.as_deref() {
        super::attach_opening_handle(id, handle.clone());
    }
    Some(handle)
}

/// Window `w`'s spec: the app, at `frame` when it has one.
#[cfg(not(target_arch = "wasm32"))]
fn window(w: Window, frame: Option<Frame>) -> WindowSpec<App> {
    window_with_boot(w, frame, BootHandoff::Unloaded)
}

/// Window `w`'s spec with a [`BootHandoff`] from [`launch`] (or `Unloaded` for later windows).
#[cfg(not(target_arch = "wasm32"))]
fn window_with_boot(mut w: Window, frame: Option<Frame>, boot: BootHandoff) -> WindowSpec<App> {
    w.placement.set(super::placement::Placement::opening(frame.as_ref()));
    w.scale = display_scale(frame.as_ref()).unwrap_or(0.0);
    let wayland = super::placement::is_wayland_displays(&DISPLAYS.lock().unwrap_or_else(|e| e.into_inner()));
    let (id, life, is_settings) = (w.id.clone(), w.life, w.is_settings());
    #[cfg(target_os = "macos")]
    let torn_auxiliary = w.torn_auxiliary;
    // What this window's view read from layout when it last rested or closed: its first view
    // is given the same rects, and runs once when the layout agrees with them.
    let layout = life.saved().then(|| (store::load_layout(&id), id.clone()));
    let perf_handle = crate::shell::perf::WindowHandle::new();
    let perf_init = perf_handle.clone();
    let perf_obs = perf_handle.clone();
    let preview_popup = crate::view::tab_preview::PopupBridge::new();
    let preview_init = preview_popup.clone();
    #[cfg(not(target_arch = "wasm32"))]
    let (preview_win, preview_rel) = (preview_popup.clone(), preview_popup);
    let mut app_spec = AppSpec { families: crate::appearance::launch_families(), ..crate::spec(App::new) };
    if is_settings {
        app_spec.size = (980.0, 720.0);
    }
    #[cfg(target_os = "linux")]
    if wayland && let Some(f) = frame.as_ref() {
        super::placement::apply_wayland_opening_size(f, &mut w.scale, &mut app_spec.size);
    }
    let boot_id = id.clone();
    let app = crate::rune_app(app_spec).init_send(
        move || match boot {
            BootHandoff::Loaded(prewarmed) => prewarmed,
            BootHandoff::Unloaded => PrewarmedWindowBoot::load(&boot_id, is_settings),
        },
        move |boot| {
            let mut app = App::new_in_prewarmed(w, boot);
            crate::shell::perf::install(&mut app, perf_init);
            crate::view::tab_preview::install(&mut app, preview_init);
            app
        },
    );
    #[cfg(not(target_arch = "wasm32"))]
    let app = app
        .on_window(move |win| preview_win.on_window(win))
        .on_window_released(move |_| preview_rel.on_window_released());
    // The saved layout's titlebar before the window exists: the first frame is drawn once.
    #[cfg(target_os = "macos")]
    let app = app.titlebar(if is_settings { crate::view::settings_mac_titlebar() } else { crate::view::saved_mac_titlebar() });
    let handle = app.handle();
    // `on_ready` fires on every native window creation (including reopen after `release_gpu_when_closed`).
    let mut ready_handle = Some(handle.clone());
    let mut motion_log = crate::motion_log::Log::default();
    let display_hz = std::rc::Rc::new(std::cell::Cell::new(None::<f64>));
    let display_hz_enc = display_hz.clone();
    // The first frame draws with the appearance the last run saw; the portal's answer follows.
    #[cfg(target_os = "linux")]
    rune::last_appearance(store::load_appearance(), store::save_appearance);
    let app = match layout {
        Some((seed, id)) => app.layout_seed(seed, move |seed| store::save_layout(&id, &seed)),
        None => app,
    };
    let app = app
        .on_ready(move |_| {
            let Some(ready) = ready_handle.take() else { return };
            // Stream batches wake the window for a quiet poll, which draws only what they change.
            let wake = crate::launch::inbox_waker(ready.clone());
            // The web has no browser engine: nothing for its messages to wake.
            #[cfg(not(target_arch = "wasm32"))]
            let browser = crate::launch::browser_waker(ready.clone());
            ready.update_if(move |s, tx| {
                // Hydrate deferred launch stores and stash background boot previews while the
                // boot packet is still alive, then join storage stage B off the UI thread.
                s.hydrate_deferred_launch();
                crate::storage::presented();
                s.launch.inbox_wake = Some(wake);
                #[cfg(not(target_arch = "wasm32"))]
                s.workspace_panes.browser.host.set_message_waker(browser);
                if s.window.is_settings() {
                    tx.set_title(crate::view::settings_window_title());
                }
                crate::launch::ready(s, tx)
            })
        })
        .on_frame_observation_when(perf_handle.gate(), move |ev| perf_obs.observe(ev))
        .on_frame_encoded(move |f| {
            if let Some(hz) = f.refresh_hz() { display_hz_enc.set(Some(hz)); }
            crate::telemetry::encoded(f);
            crate::files::trace::frame(f);
        })
        .on_frame_drawn(move |rt| {
            rune::handoff::signal_ready();
            crate::appearance::confirm_renderer_frame(rt.state.active_renderer(), rt.render_tier());
            if let Some(hz) = display_hz.get() {
                rt.state.set_display_hz(hz);
                rt.state.workspace_panes.browser.host.set_display_hz(hz);
            }
            if let Some((sid, msgs)) = rt.state.painted_session()
                && msgs > 0
                && !crate::launch::waiting(&rt.state)
                && !rt.state.launch.cold_transcripts.contains_key(sid)
                && rt.state.pages.first_read_done(sid)
            {
                crate::launch::last_exit::mark_restore_settled(sid);
            }
            if let Some(frame) = crate::telemetry::last_frame() {
                crate::telemetry::drawn(rt.state.painted_session(), frame);
                crate::telemetry::stream_drawn(&rt.state.window.id, frame.0);
            }
            crate::launch::trace::drawn(rt);
            motion_log.frame(rt);
            crate::shell::perf::on_frame_drawn(rt);
            crate::diag_capture::on_frame_drawn(rt);
            crate::view::pose::on_frame_drawn(&rt.state);
            crate::view::tab_preview::on_frame_drawn(&rt.state);
        })
        // Back on screen via the Dock, system tray, or another activation.
        .on_focus(|s, focused, tx| {
            if !focused {
                crate::popup::dismiss_rune_fallback(s, tx);
            }
            crate::view::tab_preview::on_window_focus(s, focused, tx);
            let was_hidden = s.window.hidden;
            s.window.hidden &= !focused;
            s.window.focused = focused;
            super::set_focused(&s.window.id, focused);
            if focused {
                if was_hidden {
                    s.on_window_shown(Some(tx));
                }
                s.taskbar_focused();
                crate::notifications::seen_routed(s);
            }
            crate::incoming::on_focus(s, focused, tx);
        })
        .on_close_request(|s, tx| {
            #[cfg(not(target_arch = "wasm32"))]
            if !s.window.is_settings() && !cfg!(target_os = "macos") && !s.other_windows() && s.defer_last_close(tx) {
                return rune::CloseResponse::Defer;
            }
            rune::CloseResponse::Close
        })
        // Quitting (File > Quit, the Quit command) installs a ready update on the way out too, as
        // closing the last window does; the second call of the two does nothing.
        .on_quit(|s, _| {
            crate::updater::mark_quit_timing_once("on_quit");
            if s.window.quit_closed {
                // Closing the last window on Linux/Windows already ran quit teardown in `.on_close`
                // and kept this window as `Life::Kept`; persist the final window list and complete
                // `quit_saved` without repeating sidecar/plugin/scheduler teardown on a closed window.
                s.save_quit_window_ids();
                crate::windows::quit_saved(&s.window.id);
                return;
            }
            if !s.window.is_settings() {
                crate::plugin_host::on_app_before_quit(Some(s));
                crate::updater::mark_quit_timing_once("plugin_before_quit");
                crate::background_notice::on_quit(s);
                // Before the state is saved: stop any in-flight engine download and either detach
                // cleanly on an update relaunch (Windows/Linux keep the sidecar alive through
                // `RECONNECT_GRACE` so the replacement app reuses it; macOS always shuts down so
                // the updated bundle spawns a fresh sidecar in its own Mach bootstrap namespace)
                // or shut down any live browser sidecar on normal quit / install-on-quit.
                #[cfg(not(target_arch = "wasm32"))]
                {
                    browser_pane::installer::quit();
                    if !cfg!(target_os = "macos")
                        && crate::updater::handoff_quit()
                        && !crate::updater::installs_on_quit()
                    {
                        s.workspace_panes.browser.host.preserve_sidecar_for_relaunch();
                    } else {
                        s.workspace_panes.browser.host.shutdown_sidecar();
                    }
                    if let Ok(mut h) = s.workspace_panes.browser.history.try_borrow_mut() {
                        *h = None;
                    }
                }
            }
            crate::plugin_host::dispose_window(s, opencode_plugin_spec::DisposeReason::Quit);
            crate::plugin_host::aux_windows::close_all(s);
            crate::plugin_host::native::embeds::close_all(s);
            s.plugins.restarts.cancel_all();
            let scheduler = s.kernel.scheduler.clone();
            scheduler.run_close(s);
            crate::updater::mark_quit_timing("on_quit.windows");
            s.save_on_quit();
            crate::updater::mark_quit_timing("save_on_quit");
        })
        .on_close(|s, _| {
            let is_quit = !s.window.is_settings() && (rune::quitting() || (!cfg!(target_os = "macos") && !s.other_windows()));
            if is_quit {
                crate::plugin_host::on_app_before_quit(Some(s));
                crate::background_notice::on_quit(s);
                #[cfg(not(target_arch = "wasm32"))]
                browser_pane::installer::quit();
            }
            #[cfg(not(target_arch = "wasm32"))]
            if !s.window.is_settings() && (is_quit || !s.other_windows()) {
                if !cfg!(target_os = "macos")
                    && is_quit
                    && crate::updater::handoff_quit()
                    && !crate::updater::installs_on_quit()
                {
                    s.workspace_panes.browser.host.preserve_sidecar_for_relaunch();
                } else {
                    s.workspace_panes.browser.host.shutdown_sidecar();
                }
                if let Ok(mut h) = s.workspace_panes.browser.history.try_borrow_mut() {
                    *h = None;
                }
            }
            crate::plugin_host::dispose_window(
                s,
                if is_quit {
                    opencode_plugin_spec::DisposeReason::Quit
                } else {
                    opencode_plugin_spec::DisposeReason::WindowClose
                },
            );
            crate::plugin_host::aux_windows::close_all(s);
            crate::plugin_host::native::embeds::close_all(s);
            s.plugins.restarts.cancel_all();
            let scheduler = s.kernel.scheduler.clone();
            scheduler.run_close(s);
            if is_quit {
                crate::notifications::quitting(s);
            }
            s.save_on_close();
            if is_quit {
                s.window.quit_closed = true;
            }
        })
        .on_rest(crate::App::rest);
    let mut spec = WindowSpec::from_app(format!("window-{id}"), app)
        .ambient_fps(crate::AMBIENT_FPS)
        .unfocused_fps(if is_settings { crate::SETTINGS_UNFOCUSED_FPS } else { crate::UNFOCUSED_FPS });
    // A harness's launch on the visible desktop: a process the user didn't start can't come to
    // the front, so its window would open behind theirs, covered, and stop drawing. Above every
    // window instead, without taking the focus.
    spec.options.always_on_top = crate::flag("--launch-trace-on-top");
    if is_settings {
        spec.options.min_size = Some((420.0, 360.0));
    }
    spec = super::placement::apply_frame(spec, frame, wayland);
    #[cfg(target_os = "macos")]
    let spec = super::apply_torn_auxiliary(spec, torn_auxiliary);
    #[cfg(target_os = "linux")]
    if wayland {
        spec = spec.on_window_geometry(App::on_window_geometry);
    }
    spec.on_created(move |native| register(&id, native, handle, life))
}
