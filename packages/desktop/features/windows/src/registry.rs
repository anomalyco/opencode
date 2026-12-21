//! Process-wide registry of live windows, pre-registration torn-preview lifecycle (`PreReg`),
//! opening-window tracking (`OPENING`), focus ordering, and persistent window-list projection.
//!
//! Stores only `App`-free metadata (`WindowHandle`, life state, strip rect, focus timestamp, and
//! shown-session snapshots). `AppHandle<App>` and per-window page-cache handles live in sibling
//! side tables inside the desktop adapter and stay synchronized via `host::on_window_removed` and
//! `host::dispatch_app`.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::cell::{Cell, RefCell};
use std::sync::mpsc::Receiver;

use opencode_kit::client::{Incoming, Request, Write};
use rune::WindowHandle;

#[cfg(not(target_arch = "wasm32"))]
use super::host::{SavedWindowEntry, WindowCommand};
use super::host::{self, WindowsHost};
#[cfg(not(target_arch = "wasm32"))]
use super::life;
use super::store_impl;

/// Persistent frame key and window id for the singleton popped-out Settings window
/// (`packages/desktop/src/main/windows/index.ts`, `opencode#67759`).
#[cfg(not(target_arch = "wasm32"))]
pub const SETTINGS_WINDOW_ID: &str = "settings";

/// What kind of top-level window runs in a host slot (`WindowKind`, `opencode#67759`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Main,
    Settings,
}

/// Deterministic 64-bit FNV-1a hash of `bytes` for stable per-server browser window and cache keys.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;
    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// The profile's first saved window id (a new one when none was saved) and `fresh` flag.
fn first_saved_id() -> (String, bool) {
    let (mut ids, fresh) = store_impl::launch_ids();
    (ids.swap_remove(0), fresh)
}

/// Initial window `(id, fresh)` pair for `Window` construction:
/// - Native: preserves harness-write persistence (`first_saved_id`), otherwise unsaved (`""`).
/// - Browser (`wasm32`): per-tab `sessionStorage`-backed `browser.<fnv1a64>.<sub8>` ID seeded from
///   the server's last active window snapshot so sibling tabs never clobber each other; fixtures
///   and demos stay unsaved.
pub fn initial_window_id() -> (String, bool) {
    #[cfg(target_arch = "wasm32")]
    if let Some(canonical) = host::web_initial_server_base() {
        return (store_impl::web_tab_window_id(&canonical), false);
    }
    if host::harness_writes() {
        first_saved_id()
    } else {
        (String::new(), false)
    }
}

/// Where a window's drop hit rect comes from: fixed, or the sidebar's live drawn rect (view
/// points, times `zoom`) resolved at hit-test time; `fallback` while the live rect is empty.
#[cfg(not(target_arch = "wasm32"))]
pub enum StripHit {
    Fixed(Option<[f32; 4]>),
    Live { rect: rune::Live<[f32; 4]>, zoom: f32, fallback: Option<[f32; 4]> },
}
#[cfg(not(target_arch = "wasm32"))]
impl StripHit {
    fn resolve(&self) -> Option<[f32; 4]> {
        match self {
            Self::Fixed(rect) => *rect,
            Self::Live { rect, zoom, fallback } => {
                let rect = rect.get();
                (rect[2] > 0.0 && rect[3] > 0.0).then(|| rect.map(|v| v * zoom)).or(*fallback)
            }
        }
    }
}

/// An open window's `App`-free metadata: its native handle, tab-strip rect, life, and shown sets.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct Open {
    pub(super) id: String,
    pub(super) handle: WindowHandle,
    pub(super) hit: StripHit,
    pub(super) life: life::Life,
    /// Whether the window can currently be seen (`on_visibility`); snapshotted for tear targets.
    pub(super) visible: bool,
    /// When it last came to the front (`FOCUSES`): of windows under one point, the latest is on top.
    pub(super) focused: u64,
    /// Whether this window currently holds OS focus (`on_focus`).
    #[cfg(target_os = "linux")]
    pub(super) has_focus: bool,
    /// False between `register` and this window's first `sync_shown` (`servers::runtime::leave`):
    /// while unreported, another window's rest sweep treats this window as showing everything so
    /// shared transcripts and user-message metadata are never evicted in the startup gap.
    pub(super) reported: bool,
    /// Whether Settings (inline or dedicated window) is open in this window.
    pub(super) settings_open: bool,
    /// Stamp revision when `shown` was last refreshed (`0` while freshly registered).
    pub(super) shown_stamp: u64,
    /// Currently routed `(server, session_id)`, when this window routes a session.
    pub(super) active_session: Option<(opencode_kit::servers::ServerKey, String)>,
    /// Every `(server, session_id)` this window holds in its tabs or active route, so another
    /// window resting never evicts a session still open here.
    pub(super) shown: Vec<(opencode_kit::servers::ServerKey, String)>,
    /// Every server referenced by this window's tabs (including drafts), active route, Home/Settings
    /// foreground server, or checked-out server so sibling windows never truncate a shared server.
    pub(super) servers: Vec<opencode_kit::servers::ServerKey>,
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
pub(super) enum PreRegEvent {
    Promote { handle_closed: bool },
    Registered { life: life::Life },
    ClosePending,
    Keep,
    Closed,
    ClearPending,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreRegEffect {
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
    pub(super) static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    /// Explicit pre-registration / closed-preview states keyed by torn window id.
    static PRE_REG: RefCell<Vec<(String, PreReg)>> = const { RefCell::new(Vec::new()) };
    /// Counts windows coming to the front.
    static FOCUSES: Cell<u64> = const { Cell::new(0) };
}

/// Current monotonic focus counter (bumped whenever any window focuses or registers).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn focus_gen() -> u64 {
    FOCUSES.with(Cell::get)
}

/// Records saved window `id` as opening before `register` runs (touches only `OPENING`).
#[cfg(not(target_arch = "wasm32"))]
pub fn note_opening(id: &str) {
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
pub fn attach_opening_handle(id: &str, handle: WindowHandle) {
    if id.is_empty() {
        return;
    }
    let already_open = OPEN.with(|o| o.borrow().iter().any(|w| w.id == id));
    if handle.is_closed() || already_open {
        if clear_opening(id) && !already_open && !rune::quitting() && has_other_saved(id) {
            store_impl::save_ids(&saved_ids());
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

/// Clones all currently scheduled `OPENING` entries except `keep_id` without holding the lock.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn opening_snapshot_except(keep_id: Option<&str>) -> Vec<(String, Option<WindowHandle>)> {
    OPENING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(id, _)| Some(id.as_str()) != keep_id)
        .cloned()
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn opening_ids() -> Vec<String> {
    // Filter without removing so `other_windows()` inside `on_close` after `mark_closed()` cannot
    // erase the entry before `window_closed` observes it via `clear_opening`.
    OPENING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(_, h)| !h.as_ref().is_some_and(WindowHandle::is_closed))
        .map(|(id, _)| id.clone())
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn pre_reg_ids(pred: impl Fn(PreReg) -> bool) -> Vec<String> {
    PRE_REG.with(|p| p.borrow().iter().filter(|(_, st)| pred(*st)).map(|(id, _)| id.clone()).collect())
}

#[cfg(not(target_arch = "wasm32"))]
fn push_unique(out: &mut Vec<String>, ids: impl IntoIterator<Item = String>) {
    for id in ids {
        if !out.contains(&id) {
            out.push(id);
        }
    }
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
    let rest = host::rest_ids();
    let opening = opening_ids();
    let mut out: Vec<String> = OPEN.with(|o| o.borrow().iter().map(|w| w.id.clone()).collect());
    push_unique(&mut out, pre_reg_ids(|st| st != PreReg::Closed));
    push_unique(&mut out, opening);
    push_unique(&mut out, rest);
    out
}

/// Whether any window other than `exclude_id` is open, opening, kept for relaunch, or deferred at launch.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn has_other_windows(_exclude_id: &str) -> bool {
    false
}

/// Whether any window other than `exclude_id` is open, opening, kept for relaunch, or deferred at launch.
#[cfg(not(target_arch = "wasm32"))]
pub fn has_other_windows(exclude_id: &str) -> bool {
    active_or_pending_ids().iter().any(|id| id.as_str() != exclude_id)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn step_pre_reg_id(id: &str, event: PreRegEvent) -> PreRegEffect {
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
pub fn register(id: &str, handle: WindowHandle, mut life: life::Life) {
    clear_opening(id);
    let pre = step_pre_reg_id(id, PreRegEvent::Registered { life });
    let promoted = pre == PreRegEffect::PromoteOnRegister;
    if promoted {
        life = life::Life::Open;
    }
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        o.retain(|w| w.id != id);
        o.push(Open {
            id: id.to_owned(),
            handle,
            hit: StripHit::Fixed(None),
            life,
            visible: true,
            focused: 0,
            #[cfg(target_os = "linux")]
            has_focus: false,
            reported: false,
            settings_open: life.is_settings(),
            shown_stamp: 0,
            active_session: None,
            shown: Vec::new(),
            servers: Vec::new(),
        });
    });
    focused(id);
    if promoted {
        store_impl::save_ids(&saved_ids());
        host::dispatch_app(id, WindowCommand::PromoteTorn);
    }
    if pre == PreRegEffect::CloseOnRegister {
        host::dispatch_app(id, WindowCommand::Close);
    }
}

/// Removes `id` directly from `OPEN` (used when a non-persisting window closes) and notifies host side tables.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn remove_open(id: &str) {
    let removed = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let before = o.len();
        o.retain(|w| w.id != id);
        o.len() != before
    });
    if removed {
        host::on_window_removed(id);
    }
}

/// Window `id`'s native handle, while it's open (always `None` on single-window `wasm32`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn open_handle(_id: &str) -> Option<WindowHandle> {
    None
}

/// Window `id`'s native handle, while it's open (excludes closed `Life::Kept` records).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn open_handle(id: &str) -> Option<WindowHandle> {
    OPEN.with(|o| o.borrow().iter().find(|w| w.id == id && w.life != life::Life::Kept).map(|w| w.handle.clone()))
}

/// Whether `id` is registered as a live open window (excludes closed `Life::Kept` records).
#[cfg(not(target_arch = "wasm32"))]
pub fn is_live_open(id: &str) -> bool {
    OPEN.with(|o| o.borrow().iter().any(|w| w.id == id && w.life != life::Life::Kept))
}

/// Whether `id` currently has an entry in `OPEN` (including `Life::Kept`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn contains_open(id: &str) -> bool {
    OPEN.with(|o| o.borrow().iter().any(|w| w.id == id))
}

/// All window ids currently in `OPEN` (including `Life::Kept`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn open_ids() -> Vec<String> {
    OPEN.with(|o| o.borrow().iter().map(|w| w.id.clone()).collect())
}

/// Whether any other live window (`Open`, `Torn`, `Settings`, or `Closing`) exists beside `exclude_id`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn other_live_exists(exclude_id: &str) -> bool {
    OPEN.with(|o| {
        o.borrow().iter().any(|w| {
            w.id != exclude_id
                && matches!(
                    w.life,
                    life::Life::Open | life::Life::Torn | life::Life::Settings | life::Life::Closing
                )
        })
    })
}

/// Ids of every open saved or Settings window other than `exclude_id` and `keep_id`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn other_saved_or_settings_ids(exclude_id: &str, keep_id: Option<&str>) -> Vec<String> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && Some(w.id.as_str()) != keep_id && (w.life.saved() || w.life.is_settings()))
            .map(|w| w.id.clone())
            .collect()
    })
}

/// Most recently focused saved window id other than `exclude_id`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn front_other_saved_id(exclude_id: &str) -> Option<String> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && w.life.saved())
            .max_by_key(|w| w.focused)
            .map(|w| w.id.clone())
    })
}

/// Native handle of the live popped-out Settings window, if one is open.
#[cfg(not(target_arch = "wasm32"))]
pub fn settings_window_handle() -> Option<WindowHandle> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .find(|w| w.id == SETTINGS_WINDOW_ID && w.life.is_settings())
            .map(|w| w.handle.clone())
    })
}

/// Metadata entries for every live saved window whose id is not in `skip`.
#[cfg(not(target_arch = "wasm32"))]
pub fn saved_window_entries(skip: &[&str]) -> Vec<SavedWindowEntry> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.life.saved() && !skip.contains(&w.id.as_str()))
            .map(|w| SavedWindowEntry {
                id: w.id.clone(),
                handle: w.handle.clone(),
                strip: w.hit.resolve(),
                focused: w.focused,
                visible: w.visible,
            })
            .collect()
    })
}

/// Ids of every live window (excluding `Life::Kept`) other than `exclude_id`.
#[cfg(not(target_arch = "wasm32"))]
pub fn other_live_window_ids(exclude_id: &str) -> Vec<String> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && w.life != life::Life::Kept)
            .map(|w| w.id.clone())
            .collect()
    })
}

/// Updates whether window `id` is currently visible on screen.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_window_visible(id: &str, visible: bool) {
    OPEN.with(|o| o.borrow_mut().iter_mut().filter(|w| w.id == id).for_each(|w| w.visible = visible));
}

/// Updates where window `id`'s cross-window drop hit rect comes from.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_strip_hit(id: &str, hit: StripHit) {
    OPEN.with(|o| if let Some(w) = o.borrow_mut().iter_mut().find(|w| w.id == id) { w.hit = hit; });
}

/// Window `id` came to the front, so it is on screen.
#[cfg(not(target_arch = "wasm32"))]
fn focused(id: &str) {
    let n = FOCUSES.with(|f| {
        f.set(f.get() + 1);
        f.get()
    });
    OPEN.with(|o| o.borrow_mut().iter_mut().filter(|w| w.id == id).for_each(|w| (w.focused, w.visible) = (n, true)));
}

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
fn any_focused() -> bool {
    OPEN.with(|o| o.borrow().iter().any(|w| w.life != life::Life::Kept && w.has_focus))
}

/// Whether any window of the app currently holds OS focus.
///
/// On macOS, Windows, and `wasm32`, `rune_notify::app_focused()` asks the host directly (tab
/// visibility and `document.hasFocus()` on web). On Linux, `rune_notify::app_focused()` always
/// returns `false` because Wayland has no process-wide foreground query, so we read the focus
/// state tracked from each window's `on_focus` events.
pub fn app_focused(host: &dyn WindowsHost) -> bool {
    #[cfg(target_os = "linux")]
    {
        let win = host.window_snapshot();
        (!win.hidden && win.focused) || any_focused()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = host;
        rune_notify::app_focused()
    }
}

/// Whether window `id` is still an unpromoted torn-tab preview window (`Life::Torn`),
/// checking `OPEN` first and falling back to `local_life` when closing or quitting before
/// `on_created` has registered it.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn is_torn(id: &str, local_life: life::Life) -> bool {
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
/// still live. Updates both `OPEN` and the window's own local life via `WindowCommand::PromoteTorn`
/// (or records `PreReg::PendingKept` until `on_created` calls `register`). Returns `false`
/// without modifying `PRE_REG` to `PendingKept` if the preview is already closed or failed before
/// registration, so the source window keeps its tab intact.
#[cfg(not(target_arch = "wasm32"))]
pub fn keep_torn(id: &str, handle: &WindowHandle) -> bool {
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
        Some(Some(effect))
    });
    match open_step {
        Some(Some(effect)) => {
            step_pre_reg_id(id, PreRegEvent::ClearPending);
            if effect == life::LifeEffect::SaveIds {
                store_impl::save_ids(&saved_ids());
            }
            host::dispatch_app(id, WindowCommand::PromoteTorn);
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
                store_impl::save_ids(&saved_ids());
            }
            accepted
        }
    }
}

/// Finalizes a closing unpromoted torn-tab preview window `id`, recording `PreReg::Closed` so a
/// late `keep_torn` rejects it and unconditionally forgetting its storage rows.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn close_torn(id: &str, was_opening: bool) {
    let was_pending = was_opening
        || clear_opening(id)
        || PRE_REG.with(|p| p.borrow().iter().any(|(k, st)| k == id && *st == PreReg::PendingKept));
    let effect = life(id, life::LifeEvent::Closing { keep: false });
    life(id, life::LifeEvent::Closed);
    step_pre_reg_id(id, PreRegEvent::Closed);
    if effect != life::LifeEffect::Forget {
        if was_pending && !rune::quitting() && has_other_saved(id) {
            store_impl::save_ids(&saved_ids());
        }
        store_impl::forget(id);
    }
}

/// Steps window `id`'s life (`life::Life`); the list saved for the next launch follows.
/// Returns what the window does itself (keeping its frame).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn life(id: &str, event: life::LifeEvent) -> life::LifeEffect {
    let found = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let w = o.iter_mut().find(|w| w.id == id)?;
        let (next, effect) = w.life.step(event);
        w.life = next;
        let promoted = event == life::LifeEvent::Kept && next == life::Life::Open;
        let removed = next == life::Life::Closed;
        o.retain(|w| w.life != life::Life::Closed);
        Some((effect, promoted, removed))
    });
    let Some((effect, promoted, removed)) = found else {
        if matches!(event, life::LifeEvent::Closing { .. } | life::LifeEvent::Closed) {
            step_pre_reg_id(id, PreRegEvent::ClearPending);
        }
        return life::LifeEffect::None;
    };
    if removed {
        host::on_window_removed(id);
    }
    if promoted {
        host::dispatch_app(id, WindowCommand::PromoteTorn);
    }
    match effect {
        life::LifeEffect::SaveIds => store_impl::save_ids(&saved_ids()),
        life::LifeEffect::Forget => {
            store_impl::save_ids(&saved_ids());
            store_impl::forget(id);
        }
        life::LifeEffect::None | life::LifeEffect::Keep => {}
    }
    effect
}

/// The windows that open again next launch, in the order they opened: the open ones, one kept at
/// its close (`Life::Kept`: the last window's close button or Alt+F4, which the app's quit
/// follows), spawned in-flight windows, and deferred launch windows still queued in `open::REST`.
#[cfg(not(target_arch = "wasm32"))]
pub fn saved_ids() -> Vec<String> {
    // Snapshot `REST` before `OPENING` (via `pending_saved_ids`) so a `REST -> OPENING` handoff is
    // never missed, without holding both locks or crossing into `PRE_REG`/`OPEN`.
    let rest = host::rest_ids();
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

/// Closes the popped-out Settings window when the last main window closes
/// (`packages/desktop/src/main/windows/index.ts`, `opencode#67759`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn close_settings_window() {
    let ids: Vec<String> = OPEN.with(|o| o.borrow().iter().filter(|w| w.life.is_settings()).map(|w| w.id.clone()).collect());
    for id in ids {
        host::dispatch_app(&id, WindowCommand::Close);
    }
}

/// The most recently focused open main window (`Life::Open`): its id and native handle.
#[cfg(not(target_arch = "wasm32"))]
pub fn focused_main() -> Option<(String, WindowHandle)> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.life.saved())
            .max_by_key(|w| w.focused)
            .map(|w| (w.id.clone(), w.handle.clone()))
    })
}

/// Any live window's id (preferring the focused main window), used for process-wide quit consent
/// requests such as update restarts.
#[cfg(not(target_arch = "wasm32"))]
pub fn any_live_window_id() -> Option<String> {
    focused_main().map(|(id, _)| id).or_else(|| {
        OPEN.with(|o| o.borrow().iter().find(|w| w.life != life::Life::Kept).map(|w| w.id.clone()))
    })
}

/// The window's view scale (`device_scale`) before or outside `view`: its live OS window's
/// `scale_factor` (including a second monitor or after a monitor move), else the display it opened
/// on (Wayland, or before `on_created`), else `--scale` (headless).
pub fn view_scale(host: &dyn WindowsHost) -> f32 {
    let snap = host.window_snapshot();
    let win = open_handle(snap.id)
        .and_then(|h| h.scale().map(|s| s as f32))
        .or_else(|| (snap.scale > 0.0).then_some(snap.scale))
        .or_else(host::scale_arg)
        .filter(|&v| v > 0.0);
    match win {
        Some(w) => w * host.effective_zoom().clamp(0.25, 4.0),
        None => session_view::scroller::device_scale(),
    }
}

/// A window's own reads and writes on `server`. The event stream is its server's, which every
/// window on it shares (`peer`).
pub fn connect(
    server: &opencode_kit::client::Server,
    wake: rune::Waker,
) -> (
    opencode_kit::async_task::AsyncQueue<Request>,
    opencode_kit::async_task::AsyncQueue<Write>,
    Receiver<Incoming>,
) {
    opencode_kit::client::connect_workers(server.clone(), wake)
}
