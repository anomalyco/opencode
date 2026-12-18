//! The app's windows, all in this process as Desktop's are in its main process
//! (`packages/desktop/src/main/windows`): each has its own tabs, page and layout, and they share
//! the server connection's event stream (`opencode_kit::client::EventHub`) and one copy of the
//! session data it brings (`peer`), and the plugins' app halves (`plugin_host`).
//!
//! New Window (Ctrl+Shift+N, the ≡ menu) opens one with Rune's `open_window`; Close Window
//! (Ctrl+Shift+W) closes the one in front (`close`). Each keeps its tabs, closed tabs, panes, page and
//! drafts under its own id (`store`), and every window open at quit opens again where it was.
//! A tab dragged off the strip opens in a window of its own under the pointer (`tear`).

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
use std::sync::mpsc::Receiver;

use opencode_kit::client::{Incoming, Request, Write};
use rune::{AppHandle, WindowHandle};

use crate::App;

pub mod close;
#[cfg(target_arch = "wasm32")]
mod legacy_web;
#[cfg(not(target_arch = "wasm32"))]
mod life;
mod open;
pub mod peer;
pub(crate) mod persist_poll;
mod persistence;
#[cfg(not(target_arch = "wasm32"))]
pub mod placement;
pub mod reopen;
mod settings_sync;
mod shown;
pub mod store;
pub mod taskbar;
pub mod tear;
#[cfg(windows)]
mod tray;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) mod tear_stories;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use close::app_handle_of;
pub use open::{new_window, open_settings_window};
pub use persistence::quit_saved;
pub use settings_sync::{sync_color_scheme, sync_keep_service_running, sync_sections, sync_server_removed, sync_settings, sync_zoom};
pub use shown::{
    any_other_window_unreported, other_windows_shown, sync_shown,
    visit_other_windows_cached_user_messages,
};
pub(crate) use shown::{
    any_other_live_window, any_other_window_page_work_in_flight, any_window_settings_open,
    other_windows_all_shown, other_windows_all_shown_scoped, other_windows_use_server, session_shown_servers,
};

/// Persistent frame key and window id for the singleton popped-out Settings window
/// (`packages/desktop/src/main/windows/index.ts`, `opencode#67759`).
#[cfg(not(target_arch = "wasm32"))]
pub const SETTINGS_WINDOW_ID: &str = "settings";

/// What kind of top-level window this `App` runs in (`WindowKind`, `opencode#67759`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Main,
    Settings,
}
#[cfg(not(target_arch = "wasm32"))]
pub use open::{launch, open_rest, opened};
#[cfg(not(target_arch = "wasm32"))]
pub use reopen::reopen;

#[cfg(not(target_arch = "wasm32"))]
use placement::PlacementSave;

/// One window's identity and what it tracks of itself.
#[derive(Default)]
pub struct Window {
    /// Its persistent id (`opencode.window.<id>.dat`); empty for headless runs and tests, which
    /// keep nothing.
    pub id: String,
    /// Main app window or dedicated popped-out Settings window (`opencode#67759`).
    pub kind: Kind,
    /// Initial `(page, server)` handed to a freshly opened Settings window.
    #[cfg(not(target_arch = "wasm32"))]
    pub settings_target: Option<(crate::settings::pages::Page, opencode_kit::servers::ServerKey)>,
    /// The one window of a profile that never saved a window list: Desktop's tabs come into it
    /// (`crate::seed`).
    pub fresh: bool,
    /// Where it is, and the frame restoring it returns to. Stored in a `Cell` so coalesced
    /// `on_placement` updates do not bump `Tracked<Window>` during window drags.
    #[cfg(not(target_arch = "wasm32"))]
    pub placement: std::cell::Cell<placement::Placement>,
    /// Last saved frame and debounced pending save driven by `App::on_placement`.
    #[cfg(not(target_arch = "wasm32"))]
    placement_save: std::cell::Cell<PlacementSave>,
    /// What its taskbar button shows.
    #[cfg(not(target_arch = "wasm32"))]
    pub taskbar: taskbar::Taskbar,
    /// The tab strip's rect in window points, where a tab dropped from another window lands.
    #[cfg(not(target_arch = "wasm32"))]
    pub strip: Option<[f32; 4]>,
    /// A tab being dragged out of this window's strip into a window of its own.
    #[cfg(not(target_arch = "wasm32"))]
    pub tear: tear::Tear,
    /// Tabs the window opened with (a torn-out tab), and their drafts.
    #[cfg(not(target_arch = "wasm32"))]
    pub seed: Option<open::Seed>,
    /// How it starts its life: open, or a torn-out tab's window following the pointer.
    #[cfg(not(target_arch = "wasm32"))]
    pub life: life::Life,
    /// The last window, hidden in the macOS Dock or Windows system tray.
    pub hidden: bool,
    /// Its display scale before or outside `view` (from the opening display, `placement`, or web).
    pub scale: f32,
    /// It holds the keyboard (`on_focus`): only then does it report what's seen as viewed.
    pub focused: bool,
    /// True once `.on_close` has finished quit teardown (`is_quit == true`) for this window,
    /// preventing Rune's immediate post-close `.on_quit` pass from repeating quit teardown while
    /// keeping direct `.on_quit` -> `.on_close` paths and cancelled OS shutdowns unlocked.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) quit_closed: bool,
}

impl Window {
    /// A window with its own rows.
    pub fn new(id: String, fresh: bool) -> Window {
        Window { id, fresh, ..Window::default() }
    }

    /// The dedicated popped-out Settings window (`opencode#67759`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn settings(page: crate::settings::pages::Page, server: opencode_kit::servers::ServerKey) -> Window {
        Window {
            id: SETTINGS_WINDOW_ID.to_owned(),
            kind: Kind::Settings,
            settings_target: Some((page, server)),
            life: life::Life::Settings,
            ..Window::default()
        }
    }

    /// Whether this window is the dedicated popped-out Settings window.
    pub fn is_settings(&self) -> bool {
        self.kind == Kind::Settings
    }

    /// A window that keeps nothing: headless runs and tests.
    pub fn unsaved() -> Window {
        Window::default()
    }
}

/// The profile's first saved window (a new one when none was saved), so a headless harness run
/// that writes (`--harness-writes`) reads and writes the rows the app's first window keeps
/// (`opencode.window.<id>.dat`): its tabs, page and drafts.
pub fn first_saved() -> Window {
    let (mut ids, fresh) = store::launch_ids();
    Window::new(ids.swap_remove(0), fresh)
}

/// Deterministic 64-bit FNV-1a hash of `bytes` for stable per-server browser window and cache keys.
pub(crate) fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;
    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Initial window identity for [`App::new`]:
/// - Native: preserves harness-write persistence ([`first_saved`]), otherwise [`Window::unsaved`].
/// - Browser (`wasm32`): per-tab `sessionStorage`-backed `browser.<fnv1a64>.<sub8>` ID seeded from
///   the server's last active window snapshot so sibling tabs never clobber each other's open tabs,
///   routes, or drafts; fixtures and demos stay unsaved.
pub fn initial_window() -> Window {
    #[cfg(target_arch = "wasm32")]
    if crate::attended() && crate::arg("--fixture").is_none() && !crate::demo::requested() {
        let server = crate::launch::initial_server();
        let canonical = server.base.trim_end_matches('/');
        return Window::new(store::web_tab_window_id(canonical), false);
    }
    if crate::harness_writes() { first_saved() } else { Window::unsaved() }
}

/// An open window: its handles, where its strip is, and its life.
#[cfg(not(target_arch = "wasm32"))]
struct Open {
    id: String,
    handle: WindowHandle,
    app: AppHandle<App>,
    strip: Option<[f32; 4]>,
    life: life::Life,
    /// When it last came to the front (`FOCUSES`): of windows under one point, the latest is on top.
    focused: u64,
    /// Whether this window currently holds OS focus (`on_focus`).
    #[cfg(target_os = "linux")]
    has_focus: bool,
    /// False between `register` and this window's first `sync_shown` (`servers::runtime::leave`):
    /// while unreported, another window's `App::rest` treats this window as showing everything so
    /// shared transcripts and user-message metadata are never evicted in the startup gap.
    reported: bool,
    /// Whether Settings (inline or dedicated window) is open in this window.
    settings_open: bool,
    /// Stamp of `(tabs, route)` when `shown` was last refreshed.
    shown_stamp: u64,
    /// Every `(server, session_id)` this window holds in its tabs or active route, so another
    /// window resting (`App::rest`) never evicts a session still open here.
    shown: Vec<(opencode_kit::servers::ServerKey, String)>,
    /// Every server referenced by this window's tabs (including drafts), active route, Home/Settings
    /// foreground server, or checked-out server so sibling windows never truncate a shared server.
    servers: Vec<opencode_kit::servers::ServerKey>,
    /// Weak handles to every `Pages` prefetch cache in this window (active and parked servers)
    /// so another window's `App::rest` never prunes user-message metadata for pages cached here.
    pages: Vec<crate::session_pages::CacheRef>,
}

/// Maximum number of closed torn-preview tombstones retained in `PRE_REG` to reject late
/// promotions after a preview closed before registration.
#[cfg(not(target_arch = "wasm32"))]
const MAX_CLOSED_TORN_TOMBSTONES: usize = 16;

/// Explicit pre-registration lifecycle for torn-tab preview windows created via `tear_open`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreReg {
    /// `tear_release` promoted this live preview before `on_created` called `register`.
    PendingKept,
    /// Saved pre-registration window closed while quitting or as the last window (matches `Life::Kept`).
    Kept,
    /// `close_all_windows` ran before this opening window had a `WindowHandle`; close on `register`.
    ClosePending,
    /// This torn preview already closed; late promotions must be rejected.
    Closed,
}

#[cfg(not(target_arch = "wasm32"))]
enum PreRegEvent {
    Promote { handle_closed: bool },
    Registered { life: life::Life },
    ClosePending,
    Keep,
    Closed,
    ClearPending,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreRegEffect {
    AcceptPending,
    Reject,
    PromoteOnRegister,
    CloseOnRegister,
    ClearedPendingKept,
    None,
}

#[cfg(not(target_arch = "wasm32"))]
fn step_pre_reg(state: Option<PreReg>, event: PreRegEvent) -> (Option<PreReg>, PreRegEffect) {
    match (state, event) {
        (None | Some(PreReg::PendingKept), PreRegEvent::Promote { handle_closed: false }) => (Some(PreReg::PendingKept), PreRegEffect::AcceptPending),
        (cur @ Some(PreReg::Kept | PreReg::ClosePending), PreRegEvent::Promote { .. }) => (cur, PreRegEffect::Reject),
        (_, PreRegEvent::Promote { .. }) => (None, PreRegEffect::Reject),
        (Some(PreReg::PendingKept), PreRegEvent::Registered { life: life::Life::Torn }) => (None, PreRegEffect::PromoteOnRegister),
        (Some(PreReg::ClosePending), PreRegEvent::Registered { .. }) => (None, PreRegEffect::CloseOnRegister),
        (_, PreRegEvent::Registered { .. }) => (None, PreRegEffect::None),
        (None | Some(PreReg::ClosePending), PreRegEvent::ClosePending) => (Some(PreReg::ClosePending), PreRegEffect::None),
        (cur, PreRegEvent::ClosePending) => (cur, PreRegEffect::None),
        (Some(PreReg::Closed), PreRegEvent::Keep) => (Some(PreReg::Closed), PreRegEffect::None),
        (_, PreRegEvent::Keep) => (Some(PreReg::Kept), PreRegEffect::None),
        (Some(PreReg::PendingKept), PreRegEvent::Closed | PreRegEvent::ClearPending) => (None, PreRegEffect::ClearedPendingKept),
        (_, PreRegEvent::Closed) => (Some(PreReg::Closed), PreRegEffect::None),
        (Some(PreReg::ClosePending), PreRegEvent::ClearPending) => (None, PreRegEffect::None),
        (cur, PreRegEvent::ClearPending) => (cur, PreRegEffect::None),
    }
}

/// Saved main windows whose open has been scheduled (launch window-0, `open_rest`, or `open::open`)
/// before `on_created` calls [`register`]. Lock order with `open::REST` is strictly `REST -> OPENING`;
/// neither lock is ever held across `PRE_REG`, `OPEN`, or `store::save_ids`.
#[cfg(not(target_arch = "wasm32"))]
static OPENING: std::sync::Mutex<Vec<(String, Option<WindowHandle>)>> = std::sync::Mutex::new(Vec::new());

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// Every open window, in the order they opened (the UI thread's, which all windows share),
    /// and a window kept at its close while the app ends.
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    /// Explicit pre-registration / closed-preview states keyed by torn window id.
    static PRE_REG: RefCell<Vec<(String, PreReg)>> = const { RefCell::new(Vec::new()) };
    /// Counts windows coming to the front.
    static FOCUSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Records saved window `id` as opening before `register` runs (touches only `OPENING`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn note_opening(id: &str) {
    if id.is_empty() {
        return;
    }
    let mut opening = OPENING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, slot)) = opening.iter_mut().find(|(k, _)| k == id) {
        if slot.as_ref().is_some_and(WindowHandle::is_closed) {
            *slot = None;
        }
    } else {
        opening.push((id.to_owned(), None));
    }
}

/// Attaches the live `WindowHandle` for an in-flight saved window, clearing it if already closed or open.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn attach_opening_handle(id: &str, handle: WindowHandle) {
    if id.is_empty() {
        return;
    }
    let already_open = OPEN.with(|o| o.borrow().iter().any(|w| w.id == id));
    if handle.is_closed() || already_open {
        if clear_opening(id) && !already_open && !rune::quitting() && has_other_saved(id) {
            store::save_ids(&saved_ids());
        }
        return;
    }
    let mut opening = OPENING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, slot)) = opening.iter_mut().find(|(k, _)| k == id) {
        *slot = Some(handle);
    }
}

/// Removes `id` from `OPENING` once it registers or closes, returning whether an entry was removed.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn clear_opening(id: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    let mut opening = OPENING.lock().unwrap_or_else(|e| e.into_inner());
    let before = opening.len();
    opening.retain(|(k, _)| k != id);
    opening.len() != before
}

#[cfg(not(target_arch = "wasm32"))]
fn opening_ids() -> Vec<String> {
    // Filter without removing so `other_windows()` inside `on_close` after `mark_closed()` cannot
    // erase the entry before `window_closed` observes it via `clear_opening`.
    OPENING.lock().unwrap_or_else(|e| e.into_inner()).iter()
        .filter(|(_, h)| !h.as_ref().is_some_and(WindowHandle::is_closed)).map(|(id, _)| id.clone()).collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn pre_reg_ids(pred: impl Fn(PreReg) -> bool) -> Vec<String> {
    PRE_REG.with(|p| p.borrow().iter().filter(|(_, st)| pred(*st)).map(|(id, _)| id.clone()).collect())
}

#[cfg(not(target_arch = "wasm32"))]
fn push_unique(out: &mut Vec<String>, ids: impl IntoIterator<Item = String>) {
    for id in ids { if !out.contains(&id) { out.push(id); } }
}

/// Spawned live saved windows not yet registered in `OPEN`: in-flight `OPENING` (excluding closed
/// handles) and promoted torn `PreReg::PendingKept`. Excludes deferred launch windows still queued
/// in `open::REST`, which only open when a registered window polls `open_rest`.
#[cfg(not(target_arch = "wasm32"))]
fn pending_saved_ids() -> Vec<String> {
    let mut out = opening_ids();
    push_unique(&mut out, pre_reg_ids(|st| st == PreReg::PendingKept));
    out
}

/// Whether any spawned live saved window other than `exclude_id` is open, opening, or promoted
/// (excludes un-opened deferred windows still queued in `open::REST`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn has_other_saved(exclude_id: &str) -> bool {
    OPEN.with(|o| o.borrow().iter().any(|w| w.id != exclude_id && w.life.saved()))
        || pending_saved_ids().iter().any(|id| id != exclude_id)
}

/// Union of registered `OPEN`, non-`Closed` `PRE_REG`, live `OPENING`, and deferred `open::REST` ids.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn active_or_pending_ids() -> Vec<String> {
    let rest = open::rest_ids();
    let opening = opening_ids();
    let mut out: Vec<String> = OPEN.with(|o| o.borrow().iter().map(|w| w.id.clone()).collect());
    push_unique(&mut out, pre_reg_ids(|st| st != PreReg::Closed));
    push_unique(&mut out, opening);
    push_unique(&mut out, rest);
    out
}

/// Whether any window other than `exclude_id` is open, opening, kept for relaunch, or deferred at launch.
#[cfg(target_arch = "wasm32")]
pub(crate) fn has_other_windows(_exclude_id: &str) -> bool { false }

/// Whether any window other than `exclude_id` is open, opening, kept for relaunch, or deferred at launch.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn has_other_windows(exclude_id: &str) -> bool {
    active_or_pending_ids().iter().any(|id| id.as_str() != exclude_id)
}

#[cfg(not(target_arch = "wasm32"))]
fn step_pre_reg_id(id: &str, event: PreRegEvent) -> PreRegEffect {
    PRE_REG.with(|p| {
        let mut p = p.borrow_mut();
        let pos = p.iter().position(|(k, _)| k == id);
        let cur = pos.map(|i| p[i].1);
        let (next, effect) = step_pre_reg(cur, event);
        match (pos, next) {
            (Some(i), Some(s)) => p[i].1 = s,
            (Some(i), None) => {
                p.remove(i);
            }
            (None, Some(s)) => {
                p.push((id.to_owned(), s));
                if s == PreReg::Closed {
                    let mut closed = p.iter().filter(|(_, st)| *st == PreReg::Closed).count();
                    while closed > MAX_CLOSED_TORN_TOMBSTONES {
                        if let Some(old) = p.iter().position(|(_, st)| *st == PreReg::Closed) {
                            p.remove(old);
                            closed -= 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            (None, None) => {}
        }
        effect
    })
}

/// Window `id` is on screen: other windows can reach it from now on.
#[cfg(not(target_arch = "wasm32"))]
pub fn register(id: &str, handle: WindowHandle, app: AppHandle<App>, mut life: life::Life) {
    clear_opening(id);
    let pre = step_pre_reg_id(id, PreRegEvent::Registered { life });
    let promoted = pre == PreRegEffect::PromoteOnRegister;
    if promoted {
        life = life::Life::Open;
    }
    let promoted_app = promoted.then(|| app.clone());
    let close_app = (pre == PreRegEffect::CloseOnRegister).then(|| app.clone());
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        o.retain(|w| w.id != id);
        o.push(Open {
            id: id.to_owned(),
            handle,
            app,
            strip: None,
            life,
            focused: 0,
            #[cfg(target_os = "linux")]
            has_focus: false,
            reported: false,
            settings_open: life.is_settings(),
            shown_stamp: 0,
            shown: Vec::new(),
            servers: Vec::new(),
            pages: Vec::new(),
        });
    });
    focused(id);
    if let Some(app) = promoted_app {
        store::save_ids(&saved_ids());
        app.update_if(|s, _| { s.window.life = life::Life::Open; false });
    }
    if let Some(app) = close_app {
        app.close();
    }
}

/// Window `id` came to the front.
#[cfg(not(target_arch = "wasm32"))]
pub fn focused(id: &str) {
    let n = FOCUSES.with(|f| {
        f.set(f.get() + 1);
        f.get()
    });
    OPEN.with(|o| o.borrow_mut().iter_mut().filter(|w| w.id == id).for_each(|w| w.focused = n));
}

/// Records whether window `id` currently holds OS focus (`on_focus`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn set_focused(_id: &str, _has_focus: bool) {}

/// Records whether window `id` currently holds OS focus (`on_focus`).
#[cfg(not(target_arch = "wasm32"))]
pub fn set_focused(id: &str, has_focus: bool) {
    if has_focus {
        focused(id);
    }
    #[cfg(target_os = "linux")]
    OPEN.with(|o| o.borrow_mut().iter_mut().filter(|w| w.id == id).for_each(|w| w.has_focus = has_focus));
}

/// Whether any live window of this process currently holds OS focus (from `on_focus`).
#[cfg(target_os = "linux")]
pub fn any_focused() -> bool {
    OPEN.with(|o| o.borrow().iter().any(|w| w.life != life::Life::Kept && w.has_focus))
}

/// Whether any window of the app currently holds OS focus.
///
/// On macOS, Windows, and `wasm32`, `rune_notify::app_focused()` asks the host directly (tab
/// visibility and `document.hasFocus()` on web). On Linux, `rune_notify::app_focused()` always
/// returns `false` because Wayland has no process-wide foreground query, so we read the focus
/// state tracked from each window's `on_focus` events.
pub(crate) fn app_focused(s: &App) -> bool {
    #[cfg(target_os = "linux")]
    {
        (!s.window.hidden && s.window.focused) || any_focused()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = s;
        rune_notify::app_focused()
    }
}

/// Whether window `id` is still an unpromoted torn-tab preview window (`Life::Torn`),
/// checking `OPEN` first and falling back to `local_life` (`self.window.life`) when closing or
/// quitting before `on_created` has registered it.
#[cfg(not(target_arch = "wasm32"))]
fn is_torn(id: &str, local_life: life::Life) -> bool {
    let open_life = OPEN.with(|o| o.borrow().iter().find(|w| w.id == id).map(|w| w.life));
    match open_life {
        Some(l) => l == life::Life::Torn,
        None => {
            local_life == life::Life::Torn
                && !PRE_REG.with(|p| p.borrow().iter().any(|(k, st)| k == id && matches!(*st, PreReg::PendingKept | PreReg::Kept)))
        }
    }
}

/// Promotes torn-tab preview window `id` into a standalone `Life::Open` window when `handle` is
/// still live. Updates both `OPEN` and the window's own `self.window.life` via its `AppHandle`
/// (or records `PreReg::PendingKept` until `on_created` calls `register`). Returns `false`
/// without modifying `PRE_REG` to `PendingKept` if the preview is already closed or failed before
/// registration, so the source window keeps its tab intact.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn keep_torn(id: &str, handle: &WindowHandle) -> bool {
    if handle.is_closed() {
        step_pre_reg_id(id, PreRegEvent::Promote { handle_closed: true });
        return false;
    }
    let open_step = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let w = o.iter_mut().find(|w| w.id == id)?;
        if w.life != life::Life::Torn {
            return Some(None);
        }
        let (next, effect) = w.life.step(life::LifeEvent::Kept);
        w.life = next;
        Some(Some((effect, w.app.clone())))
    });
    match open_step {
        Some(Some((effect, app))) => {
            step_pre_reg_id(id, PreRegEvent::ClearPending);
            if effect == life::LifeEffect::SaveIds {
                store::save_ids(&saved_ids());
            }
            app.update_if(|s, _| {
                s.window.life = life::Life::Open;
                false
            });
            true
        }
        Some(None) => {
            step_pre_reg_id(id, PreRegEvent::ClearPending);
            false
        }
        None => {
            let accepted = step_pre_reg_id(id, PreRegEvent::Promote { handle_closed: false }) == PreRegEffect::AcceptPending;
            if accepted {
                note_opening(id);
                attach_opening_handle(id, handle.clone());
                store::save_ids(&saved_ids());
            }
            accepted
        }
    }
}

/// Finalizes a closing unpromoted torn-tab preview window `id`, recording `PreReg::Closed` so a
/// late `keep_torn` rejects it and unconditionally forgetting its storage rows.
#[cfg(not(target_arch = "wasm32"))]
fn close_torn(id: &str, was_opening: bool) {
    let was_pending = was_opening || clear_opening(id)
        || PRE_REG.with(|p| p.borrow().iter().any(|(k, st)| k == id && *st == PreReg::PendingKept));
    let effect = life(id, life::LifeEvent::Closing { keep: false });
    life(id, life::LifeEvent::Closed);
    step_pre_reg_id(id, PreRegEvent::Closed);
    if effect != life::LifeEffect::Forget {
        if was_pending && !rune::quitting() && has_other_saved(id) { store::save_ids(&saved_ids()); }
        store::forget(id);
    }
}

/// Steps window `id`'s life (`life::Life`); the list saved for the next launch follows.
/// Returns what the window does itself (keeping its frame).
#[cfg(not(target_arch = "wasm32"))]
pub fn life(id: &str, event: life::LifeEvent) -> life::LifeEffect {
    let found = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let w = o.iter_mut().find(|w| w.id == id)?;
        let (next, effect) = w.life.step(event);
        w.life = next;
        let kept_app = (event == life::LifeEvent::Kept && next == life::Life::Open).then(|| w.app.clone());
        o.retain(|w| w.life != life::Life::Closed);
        Some((effect, kept_app))
    });
    let Some((effect, kept_app)) = found else {
        if matches!(event, life::LifeEvent::Closing { .. } | life::LifeEvent::Closed) {
            step_pre_reg_id(id, PreRegEvent::ClearPending);
        }
        return life::LifeEffect::None;
    };
    if let Some(app) = kept_app {
        app.update_if(|s, _| {
            s.window.life = life::Life::Open;
            false
        });
    }
    match effect {
        life::LifeEffect::SaveIds => store::save_ids(&saved_ids()),
        life::LifeEffect::Forget => {
            store::save_ids(&saved_ids());
            store::forget(id);
        }
        life::LifeEffect::None | life::LifeEffect::Keep => {}
    }
    effect
}

/// The windows that open again next launch, in the order they opened: the open ones, one kept at
/// its close (`Life::Kept`: the last window's close button or Alt+F4, which the app's quit
/// follows), spawned in-flight windows, and deferred launch windows still queued in `open::REST`.
#[cfg(not(target_arch = "wasm32"))]
fn saved_ids() -> Vec<String> {
    // Snapshot `REST` before `OPENING` (via `pending_saved_ids`) so a `REST -> OPENING` handoff is
    // never missed, without holding both locks or crossing into `PRE_REG`/`OPEN`.
    let rest = open::rest_ids();
    let pending = pending_saved_ids();
    let mut ids: Vec<String> = OPEN.with(|o| o.borrow().iter().filter(|w| w.life.listed()).map(|w| w.id.clone()).collect());
    push_unique(&mut ids, pending);
    push_unique(&mut ids, pre_reg_ids(|st| st == PreReg::Kept));
    push_unique(&mut ids, rest);
    ids
}

/// Number of currently open main host windows (`App:HostWindowCount`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn host_window_count() -> usize {
    0
}

/// Number of currently open or spawned opening main host windows (`App:HostWindowCount`),
/// excluding un-opened deferred windows still queued in `open::REST`.
#[cfg(not(target_arch = "wasm32"))]
pub fn host_window_count() -> usize {
    let pending = pending_saved_ids();
    OPEN.with(|o| {
        let o = o.borrow();
        o.iter().filter(|w| w.life.saved()).count()
            + pending.iter().filter(|id| !o.iter().any(|w| w.id.as_str() == id.as_str())).count()
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn open_apps(mut pred: impl FnMut(&Open) -> bool) -> Vec<AppHandle<App>> {
    OPEN.with(|o| o.borrow().iter().filter(|w| pred(w)).map(|w| w.app.clone()).collect())
}

/// Wakes every currently open host window so process-wide plugin updates (dock badge,
/// `App.HostWindowClosed`, `Workspace.Removed`) apply promptly.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn wake_all_windows() {}

/// Wakes every currently open host window so process-wide plugin updates (dock badge,
/// `App.HostWindowClosed`, `Workspace.Removed`) apply promptly.
#[cfg(not(target_arch = "wasm32"))]
pub fn wake_all_windows() {
    for app in open_apps(|_| true) {
        app.wake();
    }
}

/// Runs `f` on every currently open live window other than `exclude_id`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn for_each_other_live_window(_exclude_id: &str, _f: impl FnMut(AppHandle<App>)) {}

/// Runs `f` on every currently open live window other than `exclude_id`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn for_each_other_live_window(exclude_id: &str, mut f: impl FnMut(AppHandle<App>)) {
    for app in open_apps(|w| w.id != exclude_id && w.life != life::Life::Kept) {
        f(app);
    }
}

/// Closes the popped-out Settings window when the last main window closes
/// (`packages/desktop/src/main/windows/index.ts`, `opencode#67759`).
#[cfg(not(target_arch = "wasm32"))]
fn close_settings_window() {
    for app in open_apps(|w| w.life.is_settings()) {
        app.close();
    }
}

/// Window `id`'s native handle, while it's open (always `None` on single-window `wasm32`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn handle(_id: &str) -> Option<WindowHandle> {
    None
}

/// Window `id`'s native handle, while it's open (a kept window has closed: its frame was saved
/// as it did).
#[cfg(not(target_arch = "wasm32"))]
pub fn handle(id: &str) -> Option<WindowHandle> {
    OPEN.with(|o| o.borrow().iter().find(|w| w.id == id && w.life != life::Life::Kept).map(|w| w.handle.clone()))
}

/// The most recently focused open main window (`Life::Open`): its id, native handle, and app
/// handle.
#[cfg(not(target_arch = "wasm32"))]
pub fn focused_main() -> Option<(String, WindowHandle, AppHandle<App>)> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.life.saved())
            .max_by_key(|w| w.focused)
            .map(|w| (w.id.clone(), w.handle.clone(), w.app.clone()))
    })
}

/// Any live window's `AppHandle<App>` (preferring the focused main window), used for
/// process-wide quit consent requests such as update restarts.
#[cfg(not(target_arch = "wasm32"))]
pub fn any_app_handle() -> Option<AppHandle<App>> {
    focused_main().map(|(_, _, app)| app).or_else(|| {
        OPEN.with(|o| {
            o.borrow()
                .iter()
                .find(|w| w.life != life::Life::Kept)
                .map(|w| w.app.clone())
        })
    })
}

/// Window `s`'s view scale (`device_scale`) before or outside `view`: its live OS window's
/// `scale_factor` (including a second monitor or after a monitor move), else the display it opened
/// on (Wayland, or before `on_created`), else `--scale` (headless).
pub fn view_scale(s: &App) -> f32 {
    let win = handle(&s.window.id)
        .and_then(|h| h.scale().map(|s| s as f32))
        .or_else(|| (s.window.scale > 0.0).then_some(s.window.scale))
        .or_else(|| crate::arg("--scale").and_then(|v| v.parse::<f32>().ok()))
        .filter(|&v| v > 0.0);
    match win {
        Some(w) => w * s.effective_zoom().clamp(0.25, 4.0),
        None => session_view::scroller::device_scale(),
    }
}

/// A window's own reads and writes on `server`. The event stream is its server's, which every
/// window on it shares (`peer`).
pub fn connect(server: &opencode_kit::client::Server, wake: rune::Waker) -> (opencode_kit::async_task::AsyncQueue<Request>, opencode_kit::async_task::AsyncQueue<Write>, Receiver<Incoming>) {
    opencode_kit::client::connect_workers(server.clone(), wake)
}

impl App {
    #[cfg(not(target_arch = "wasm32"))]
    fn set_window_strip(&mut self, strip: Option<[f32; 4]>) {
        self.window.strip = strip;
        let id = rune::Tracked::untracked(&self.window).id.clone();
        OPEN.with(|o| o.borrow_mut().iter_mut().filter(|w| w.id == id).for_each(|w| w.strip = strip));
    }

    /// Notes the strip's rect for drops from other windows: laid out in the view's points, kept
    /// in the window's (times the zoom), as other windows find it (no-op on single-window `wasm32`).
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub(crate) fn strip_laid_out(&mut self, _rect: [f32; 4]) {}

    /// Notes the strip's rect for drops from other windows: laid out in the view's points, kept
    /// in the window's (times the zoom), as other windows find it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn strip_laid_out(&mut self, rect: [f32; 4]) {
        let zoom = self.effective_zoom();
        self.set_window_strip(Some(rect.map(|v| v * zoom)));
    }
}
