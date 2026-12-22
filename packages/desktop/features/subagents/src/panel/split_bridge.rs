//! Safe function-pointer hook table, `PanelCoreOps` table, and load-state tracking for the lazy
//! `subagents_panel` WebAssembly chunk (`panel/mod.rs`). Compiled strictly under
//! `target_arch = "wasm32"` (`opencode-feature-subagents` has no `build.rs` check-cfg for split
//! web builds); native builds bypass this module completely.
//!
//! `opencode-desktop` calls [`install_core_for`] synchronously inside `subagents`'s module loader
//! (and before Frame 0 on unsplit `wasm32`) so `<App as SubagentsHost>` vtable construction and
//! `subagents`-owned `cache`, `jobs`, `marks`, `shells`, and `shells_view` helpers stay inside
//! `subagents.wasm` instead of hoisting into `shared.wasm`. `subagents_panel.wasm` calls
//! [`install_for`] with `H: 'static` only.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{Color, El, KeyEvent, Tx};
use session_view::palette::Pal;

pub use crate::shells::split_bridge::LoadState;
use crate::activity::{Kind, MediaCount};
use crate::{Running, Shell, SubagentsHost, cache, jobs, marks, open_child, panel_clock, shells, shells_view};

type AsHostFn = fn(&dyn Any) -> Option<&dyn SubagentsHost>;
type AsHostMutFn = fn(&mut dyn Any) -> Option<&mut dyn SubagentsHost>;
type RunningRcFn = fn(&dyn SubagentsHost, &str) -> Rc<[Running]>;
type ScriptsFn = fn(&dyn SubagentsHost, &str) -> Vec<jobs::Script>;
type MediaFn = fn(&dyn SubagentsHost, &str) -> Vec<jobs::Media>;
type MediaCountFn = fn(&[jobs::Media]) -> MediaCount;
type ShellsForFn = fn(&dyn SubagentsHost, &str) -> Vec<Shell>;
type SubagentLeadFn = fn(&Pal, Option<&'static rune::Icon>, Option<Color>) -> El;
type SubagentDotFn = fn(&dyn SubagentsHost, &Pal, &str) -> Option<Color>;
type OpenChildFn = fn(&mut dyn SubagentsHost, &str, &str, &str, &str, &mut Tx);
type PanelClockFn = fn(&dyn SubagentsHost) -> i64;
type ViewPanelFn = fn(&dyn Any, &Pal, &str) -> Option<El>;
type ViewRowFn = fn(&dyn Any, &Pal, &Shell, f32) -> El;
type ViewScriptRowFn = fn(&dyn Any, &Pal, &jobs::Script, f32) -> El;
type ViewMediaRowFn = fn(&dyn Any, &Pal, &jobs::Media, f32) -> El;
type ViewEndFn = fn(&dyn Any, &Pal, &str, Kind, Option<i64>, f32) -> El;
type ViewStopFn = fn(&mut dyn SubagentsHost, &str, Kind, &KeyEvent, &mut Tx) -> bool;
type MaxTimeWFn = for<'a> fn(i64, &'a mut (dyn Iterator<Item = i64> + 'a)) -> f32;
type PanelFn = fn(&dyn Any, &Pal, &str) -> Option<El>;

#[derive(Clone, Copy)]
struct PanelCoreOps {
    as_host: AsHostFn,
    as_host_mut: AsHostMutFn,
    running_subagents_rc: RunningRcFn,
    jobs_scripts: ScriptsFn,
    jobs_media: MediaFn,
    jobs_media_count: MediaCountFn,
    shells_running_for: ShellsForFn,
    subagent_lead: SubagentLeadFn,
    subagent_dot: SubagentDotFn,
    open_child: OpenChildFn,
    panel_clock: PanelClockFn,
    shells_view_ready: fn() -> bool,
    shells_view_panel: ViewPanelFn,
    shells_view_row_of: ViewRowFn,
    shells_view_script_row: ViewScriptRowFn,
    shells_view_media_row: ViewMediaRowFn,
    shells_view_end: ViewEndFn,
    shells_view_media_detail: fn(&jobs::Media) -> Option<String>,
    shells_view_stop_on_delete: ViewStopFn,
    shells_view_badge_w: fn(&str) -> f32,
    shells_view_max_time_w: MaxTimeWFn,
    shells_view_panel_end_w: fn(f32) -> f32,
}

#[derive(Clone, Copy)]
struct PanelHooks {
    panel: PanelFn,
}

thread_local! {
    static CORE_OPS: Cell<Option<PanelCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<PanelHooks>> = const { Cell::new(None) };
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
    static PENDING_FOCUS: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn wake_host() { if let Some(wake) = HOST_WAKE.get() { wake(); } }

/// Registers the host wake callback invoked when the bridge requests a load, retry, or reset.
pub fn register_host(wake: fn()) { HOST_WAKE.set(Some(wake)); }

/// Updates mirrored load state without regressing `Ready` or `Failed { stale: true }`.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur != next && cur != LoadState::Ready && (!matches!(cur, LoadState::Failed { stale: true }) || next == LoadState::Ready) {
        LOAD_STATE.set(next);
    }
}

pub fn load_state() -> LoadState { LOAD_STATE.get() }
pub fn is_ready() -> bool { HOOKS.get().is_some() }
pub fn is_core_installed() -> bool { CORE_OPS.get().is_some() }
pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
pub fn take_driver_reset() -> bool { NEEDS_DRIVER_RESET.replace(false) }
pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
pub fn needs_poll() -> bool { has_request() || NEEDS_DRIVER_RESET.get() || LOAD_STATE.get() == LoadState::Loading }

pub fn request_load_if_idle() {
    if LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) { wake_host(); }
}

pub fn request_retry() {
    if matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) {
        let (pr, pl) = (RETRY_REQ.replace(true), LOAD_REQ.replace(true));
        if !pr || !pl { wake_host(); }
    }
}

pub fn request_load_or_retry() {
    match LOAD_STATE.get() {
        LoadState::Idle => request_load_if_idle(),
        LoadState::Failed { stale: false } => request_retry(),
        LoadState::Loading | LoadState::Ready | LoadState::Failed { stale: true } => {}
    }
}

/// Stores the focused widget key from a warm toggle until `on_activity_open_changed` claims it.
pub fn set_pending_focus(key: Option<&str>) {
    let next = key
        .filter(|k| !matches!(*k, "subagents-split-retry" | "subagents-split-reload" | "subagents-split-close"))
        .map(str::to_owned);
    PENDING_FOCUS.with(|c| *c.borrow_mut() = next);
}

/// Takes and clears the pending warm-toggle focus key recorded by [`set_pending_focus`].
pub fn take_pending_focus() -> Option<String> { PENDING_FOCUS.with(|c| c.borrow_mut().take()) }

/// Discards pending requests, transient state, and buffered focus on window close.
pub fn reset_on_close() { let _cleared = clear_pending(); }

/// Clears queued load/retry flags and resets transient unsettled state back to `Idle`.
/// Returns `true` when the host driver must disarm and reset its slot.
pub fn clear_pending() -> bool {
    PENDING_FOCUS.with(|c| *c.borrow_mut() = None);
    if is_ready() { return false; }
    let (cl, cr, cur) = (LOAD_REQ.replace(false), RETRY_REQ.replace(false), LOAD_STATE.get());
    if matches!(cur, LoadState::Loading | LoadState::Failed { stale: false }) || ((cl || cr) && cur == LoadState::Idle) {
        LOAD_STATE.set(LoadState::Idle);
        NEEDS_DRIVER_RESET.set(true);
        return true;
    }
    false
}

/// Drops pending panel load intent and wakes the host driver to disarm if unsettled state changed.
pub fn cancel_pending() {
    let was_reset = NEEDS_DRIVER_RESET.get();
    if clear_pending() && !was_reset { wake_host(); }
}

/// Registers the `subagents`-owned core helper table (idempotent) for host `H`.
#[inline(never)]
pub fn install_core_for<H: SubagentsHost + 'static>() {
    if CORE_OPS.get().is_none() { CORE_OPS.set(Some(build_core::<H>())); }
}

/// Installs the live `PanelHooks` table (idempotent) for host `H` without referencing `SubagentsHost`.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() { HOOKS.set(Some(cold::build::<H>())); }
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    NEEDS_DRIVER_RESET.set(false);
    PENDING_FOCUS.with(|c| *c.borrow_mut() = None);
    set_state(LoadState::Ready);
}

/// Renders the activity popover once `subagents_panel` and `PanelCoreOps` are installed.
/// Detail views delegate directly to `shells_view::panel` without waiting for `subagents_panel`.
pub fn panel<H: SubagentsHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    if !host.shells().activity.is_open() { return None; }
    if host.shells().activity.is_detail() { return shells_view::panel(host, p, id); }
    match HOOKS.get() {
        Some(hooks) if CORE_OPS.get().is_some() => (hooks.panel)(host, p, id),
        Some(_) => None,
        None => { request_load_if_idle(); None }
    }
}

#[inline]
pub(super) fn as_host(host: &dyn Any) -> Option<&dyn SubagentsHost> { (CORE_OPS.get()?.as_host)(host) }
#[inline]
pub(super) fn with_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn SubagentsHost)) {
    if let Some(h) = CORE_OPS.get().and_then(|c| (c.as_host_mut)(host)) { f(h); }
}
#[inline]
pub(super) fn with_host_mut_or<R>(host: &mut dyn Any, default: R, f: impl FnOnce(&mut dyn SubagentsHost) -> R) -> R {
    match CORE_OPS.get().and_then(|c| (c.as_host_mut)(host)) { Some(h) => f(h), None => default }
}
#[inline]
pub(super) fn running_subagents_rc(host: &dyn SubagentsHost, id: &str) -> Rc<[Running]> {
    CORE_OPS.get().map_or_else(|| Vec::new().into(), |c| (c.running_subagents_rc)(host, id))
}
#[inline]
pub(super) fn jobs_scripts(host: &dyn SubagentsHost, id: &str) -> Vec<jobs::Script> {
    CORE_OPS.get().map_or_else(Vec::new, |c| (c.jobs_scripts)(host, id))
}
#[inline]
pub(super) fn jobs_media(host: &dyn SubagentsHost, id: &str) -> Vec<jobs::Media> {
    CORE_OPS.get().map_or_else(Vec::new, |c| (c.jobs_media)(host, id))
}
#[inline]
pub(super) fn jobs_media_count(media: &[jobs::Media]) -> MediaCount {
    CORE_OPS.get().map_or_else(MediaCount::default, |c| (c.jobs_media_count)(media))
}
#[inline]
pub(super) fn shells_running_for(host: &dyn SubagentsHost, id: &str) -> Vec<Shell> {
    CORE_OPS.get().map_or_else(Vec::new, |c| (c.shells_running_for)(host, id))
}
#[inline]
pub(super) fn subagent_lead(p: &Pal, icon: Option<&'static rune::Icon>, dot: Option<Color>) -> El {
    CORE_OPS.get().map_or_else(rune::el, |c| (c.subagent_lead)(p, icon, dot))
}
#[inline]
pub(super) fn subagent_dot(host: &dyn SubagentsHost, p: &Pal, id: &str) -> Option<Color> {
    CORE_OPS.get().and_then(|c| (c.subagent_dot)(host, p, id))
}
#[inline]
pub(super) fn open_child_core(host: &mut dyn SubagentsHost, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx) {
    if let Some(c) = CORE_OPS.get() { (c.open_child)(host, parent, child, title, agent, tx); }
}
#[inline]
pub(super) fn panel_clock_core(host: &dyn SubagentsHost) -> i64 {
    CORE_OPS.get().map_or(0, |c| (c.panel_clock)(host))
}
#[inline]
pub(super) fn shells_view_ready() -> bool { CORE_OPS.get().is_some_and(|c| (c.shells_view_ready)()) }
#[inline]
pub(super) fn shells_view_panel(h: &dyn Any, p: &Pal, id: &str) -> Option<El> {
    CORE_OPS.get().and_then(|c| (c.shells_view_panel)(h, p, id))
}
#[inline]
pub(super) fn shells_view_row_of(h: &dyn Any, p: &Pal, sh: &Shell, w: f32) -> El {
    CORE_OPS.get().map_or_else(rune::el, |c| (c.shells_view_row_of)(h, p, sh, w))
}
#[inline]
pub(super) fn shells_view_script_row(h: &dyn Any, p: &Pal, sc: &jobs::Script, w: f32) -> El {
    CORE_OPS.get().map_or_else(rune::el, |c| (c.shells_view_script_row)(h, p, sc, w))
}
#[inline]
pub(super) fn shells_view_media_row(h: &dyn Any, p: &Pal, m: &jobs::Media, w: f32) -> El {
    CORE_OPS.get().map_or_else(rune::el, |c| (c.shells_view_media_row)(h, p, m, w))
}
#[inline]
pub(super) fn shells_view_end(h: &dyn Any, p: &Pal, key: &str, kind: Kind, ms: Option<i64>, w: f32) -> El {
    CORE_OPS.get().map_or_else(rune::el, |c| (c.shells_view_end)(h, p, key, kind, ms, w))
}
#[inline]
pub(super) fn shells_view_media_detail(m: &jobs::Media) -> Option<String> {
    CORE_OPS.get().and_then(|c| (c.shells_view_media_detail)(m))
}
#[inline]
pub(super) fn shells_view_stop_on_delete(h: &mut dyn SubagentsHost, key: &str, kind: Kind, ev: &KeyEvent, tx: &mut Tx) -> bool {
    CORE_OPS.get().is_some_and(|c| (c.shells_view_stop_on_delete)(h, key, kind, ev, tx))
}
#[inline]
pub(super) fn shells_view_badge_w(name: &str) -> f32 {
    CORE_OPS.get().map_or(0.0, |c| (c.shells_view_badge_w)(name))
}
#[inline]
pub(super) fn shells_view_max_time_w(clock: i64, mut starts: impl Iterator<Item = i64>) -> f32 {
    CORE_OPS.get().map_or(0.0, |c| (c.shells_view_max_time_w)(clock, &mut starts))
}
#[inline]
pub(super) fn shells_view_panel_end_w(w: f32) -> f32 {
    CORE_OPS.get().map_or(0.0, |c| (c.shells_view_panel_end_w)(w))
}

fn build_core<H: SubagentsHost + 'static>() -> PanelCoreOps {
    PanelCoreOps {
        as_host: |h| h.downcast_ref::<H>().map(|s| s as &dyn SubagentsHost),
        as_host_mut: |h| h.downcast_mut::<H>().map(|s| s as &mut dyn SubagentsHost),
        running_subagents_rc: cache::running_subagents_rc,
        jobs_scripts: jobs::scripts,
        jobs_media: jobs::media,
        jobs_media_count: jobs::media_count,
        shells_running_for: |h, id| shells::running_for(h, id).into_iter().cloned().collect(),
        subagent_lead: marks::subagent_lead,
        subagent_dot: marks::subagent_dot,
        open_child,
        panel_clock,
        shells_view_ready: shells::split_bridge::is_ready,
        shells_view_panel: |h, p, id| shells_view::panel(h.downcast_ref::<H>()?, p, id),
        shells_view_row_of: |h, p, sh, w| h.downcast_ref::<H>().map_or_else(rune::el, |s| shells_view::row_of(s, p, sh, w)),
        shells_view_script_row: |h, p, sc, w| h.downcast_ref::<H>().map_or_else(rune::el, |s| shells_view::script_row(s, p, sc, w)),
        shells_view_media_row: |h, p, m, w| h.downcast_ref::<H>().map_or_else(rune::el, |s| shells_view::media_row(s, p, m, w)),
        shells_view_end: |h, p, key, kind, ms, w| h.downcast_ref::<H>().map_or_else(rune::el, |s| shells_view::end(s, p, key, kind, ms, w)),
        shells_view_media_detail: shells_view::media_detail,
        shells_view_stop_on_delete: shells_view::stop_on_delete,
        shells_view_badge_w: shells_view::badge_w,
        shells_view_max_time_w: |clock, starts| shells_view::max_time_w(clock, starts),
        shells_view_panel_end_w: shells_view::panel_end_w,
    }
}

mod cold {
    use super::PanelHooks;
    pub(super) fn build<H: 'static>() -> PanelHooks { PanelHooks { panel: super::super::panel_any::<H> } }
}
