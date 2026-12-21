//! Safe `Copy` function-pointer hook table, readiness bridge, and unloaded placeholders for lazy
//! `panel_chrome` loading on `wasm32`.
//!
//! Compiled strictly under `target_arch = "wasm32"` (this feature crate has no `build.rs`
//! check-cfg for split web builds). Native builds bypass this module completely with direct calls.
//! `opencode-desktop` calls [`install_panel_chrome_hooks`] synchronously before Frame 0 on unsplit
//! `wasm32` builds and exclusively inside its lazy `panel_chrome` loader on split builds.

#![forbid(unsafe_code)]

use std::{any::Any, cell::Cell, rc::Rc, sync::OnceLock};
use opencode_i18n::t;
use opencode_ui::{focus::FocusExt, palette::Pal, style::UI};
use rune::{Align, Drag, El, PointerPress, Tracked, Transition, Tx, col, el, row, text};
use crate::{SessionPane, host::PanelsHost, state::{ResolvedEntry, ResolvedRegion, SideMenu}};

/// Load lifecycle mirrored from `opencode-desktop`'s `panel_chrome` split loader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadState { #[default] Idle, Loading, Ready, Failed { stale: bool } }

/// Object-safe layout query forwarded across the `open_side_body` split hook.
pub(crate) trait SideLayoutQuery {
    fn window_height(&self) -> f32;
    fn spacer_collapsed(&self) -> bool;
    fn column_height(&self) -> Option<f32>;
}

/// Packed arguments for the open side-region body hook (keeps hook arity `<= 7`).
pub(crate) struct OpenSideBodyCall<'a> {
    pub host: &'a dyn Any,
    pub prep: &'a dyn Any,
    pub layout: &'a dyn SideLayoutQuery,
    pub zoomed_w: f32,
    pub bottom_reserve: f32,
    pub scale: f32,
    pub col_open: bool,
    pub sliding: bool,
    pub resizing_w: bool,
    pub compact: bool,
}

/// Packed arguments for the `pane_box` split hook (keeps hook arity `<= 7`).
pub(crate) struct PaneBoxCall<'a> {
    pub reg: &'a ResolvedRegion,
    pub pane: SessionPane,
    pub pane_size: (f32, f32),
    pub env_scale: f32,
    pub pose_owner: Option<SessionPane>,
    pub held: Option<&'a ResolvedEntry>,
    pub compact_key: Option<&'a str>,
    pub flags: (bool, bool, bool, bool),
}

/// Packed arguments for the `side_tab_gesture` split hook (keeps hook arity `<= 7`).
pub(crate) struct TabGestureArgs<'a> {
    pub key: &'a str,
    pub title: &'a str,
    pub draggable: bool,
    pub shown: bool,
    pub drag: &'a Drag,
}

pub(crate) type OpenSideBodyFn = fn(&Pal, OpenSideBodyCall<'_>) -> El;
pub(crate) type StoryCardFn = fn(&dyn Any, &Pal, f32, f32) -> El;
pub(crate) type PaneBoxFn = fn(&dyn Any, &Pal, PaneBoxCall<'_>) -> El;

/// Zero-variant marker letting private `view::{pane,region}` submodules supply their hook pointers
/// via crate-global trait impls without editing `view/mod.rs`.
pub(crate) enum PaneChromeRegistrar {}
pub(crate) trait PaneBoxProvider<H: PanelsHost + 'static> { fn pane_box_hook() -> PaneBoxFn; }
pub(crate) trait RegionChromeProvider<H: PanelsHost + 'static> {
    fn open_side_body_hook() -> OpenSideBodyFn;
    fn story_card_hook() -> StoryCardFn;
}

#[derive(Clone, Copy)]
struct PanelChromeHooks {
    open_side_body: OpenSideBodyFn,
    story_card: StoryCardFn,
    pane_box: PaneBoxFn,
    context_menus: fn(&dyn Any, &Pal) -> Vec<El>,
    side_tab_gesture: fn(&mut dyn PanelsHost, TabGestureArgs<'_>, &mut Tx),
    note_zones: fn(&dyn PanelsHost),
    drag_layer: fn(&dyn PanelsHost, &Pal) -> Option<El>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReopenGate { Off, WaitClose, Armed }

static HOOKS: OnceLock<PanelChromeHooks> = OnceLock::new();
thread_local! {
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static REOPEN_GATE: Cell<ReopenGate> = const { Cell::new(ReopenGate::Off) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
}

/// Registers host callbacks invoked to schedule a lazy load or reload after a stale build error.
pub fn register_host(wake: fn(), reload: fn()) { HOST_WAKE.set(Some(wake)); HOST_RELOAD.set(Some(reload)); }

/// Updates the mirrored loader phase and invalidates subscribed panel regions on transitions.
pub fn set_load_state(next: LoadState) {
    if !matches!(next, LoadState::Failed { stale: false }) { REOPEN_GATE.set(ReopenGate::Off); }
    if LOAD_STATE.replace(next) != next {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

/// Waits for all panels to close after cooldown expiry so the next reopen wakes a fresh cycle.
pub fn wait_for_reopen() {
    if matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) { REOPEN_GATE.set(ReopenGate::WaitClose); }
}
#[inline] pub(crate) fn tracks_reopen() -> bool { REOPEN_GATE.get() == ReopenGate::WaitClose }
#[inline] pub(crate) fn arm_reopen() { if REOPEN_GATE.get() == ReopenGate::WaitClose { REOPEN_GATE.set(ReopenGate::Armed); } }

/// Exact bottom-dock visibility predicate matching `dock.rs:137-156` (including pending New tabs).
pub fn bottom_dock_visible(host: &dyn PanelsHost) -> bool {
    if host.active_session_id().is_none() || host.settings_open() || !crate::state::bottom_open(host) || !crate::dock::bottom_has_candidate(host) { return false; }
    let Some(reg) = crate::state::resolve_side_region(host) else { return false };
    !reg.pane_entries(SessionPane::Bottom).is_empty() || host.side().adding.iter().any(|n| n.session_id == reg.session_id && n.pane == SessionPane::Bottom)
}

#[inline] pub fn is_ready() -> bool { HOOKS.get().is_some() }
#[inline] pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
#[inline] pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
#[inline] pub fn has_deferred_rendered() -> bool { DEFERRED_RENDERED.get() }
#[inline] pub fn take_deferred_rendered() -> bool { DEFERRED_RENDERED.replace(false) }

fn side_tab_gesture_hook(host: &mut dyn PanelsHost, args: TabGestureArgs<'_>, tx: &mut Tx) {
    crate::drag::side_tab_gesture_impl(host, args.key, args.title, args.draggable, args.shown, args.drag, tx);
}

/// Installs the live `PanelChromeHooks` table (idempotent) for host `H`.
pub fn install_panel_chrome_hooks<H: PanelsHost + 'static>() {
    let _installed = HOOKS.get_or_init(|| PanelChromeHooks {
        open_side_body: <PaneChromeRegistrar as RegionChromeProvider<H>>::open_side_body_hook(),
        story_card: <PaneChromeRegistrar as RegionChromeProvider<H>>::story_card_hook(),
        pane_box: <PaneChromeRegistrar as PaneBoxProvider<H>>::pane_box_hook(),
        context_menus: crate::menus::context_menus_hook::<H>,
        side_tab_gesture: side_tab_gesture_hook,
        note_zones: crate::drag::note_zones_impl,
        drag_layer: crate::drag::layer_impl,
    });
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    set_load_state(LoadState::Ready);
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

pub(crate) fn request_load() {
    if HOOKS.get().is_some() { return; }
    match LOAD_STATE.get() {
        LoadState::Idle => {}
        LoadState::Failed { stale: false } if REOPEN_GATE.get() == ReopenGate::Armed => REOPEN_GATE.set(ReopenGate::Off),
        _ => return,
    }
    if !LOAD_REQ.replace(true) && let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn defer_load(fetch: bool) {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    if fetch { request_load(); }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) { return; }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(LoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn pane_placeholder<H: PanelsHost + 'static>(p: &Pal, key: &'static str, compact: bool) -> El {
    let pad = if compact { 8.0 } else { 16.0 };
    if let LoadState::Failed { stale } = LOAD_STATE.get() {
        let title = if stale { "A new version is available" } else { "Couldn't load panel" };
        let label = if stale { t!("rune.plugins.reload") } else { t!("common.retry") };
        let action = row().key("panel-split-action").role("button").label_static(label)
            .h(24.0).px(10.0).center().radius(4.0)
            .fill(p.layer2).border(0.5, p.border).hover(p.hover).press(p.pressed)
            .focusable(true).focus_inset(p)
            .on_press(move |_: &mut H, tx: &mut Tx| {
                tx.instant();
                if stale { if let Some(reload) = HOST_RELOAD.get() { reload(); } } else { request_retry(); }
            })
            .child(text(label).font(UI).color(p.text));
        return col().key(key).w_full().grow(1.0).shrink().min_w(0.0).min_h(0.0)
            .center().padding(pad).gap(if compact { 6.0 } else { 10.0 })
            .child(text(title).font(UI).color(p.muted).wrap().align(Align::Center).w_full())
            .child(action);
    }
    let bar = |w: f32, h: f32, a: f32| el().w_full().max_w(w).h(h).radius(4.0).fill(p.border_muted.alpha(a));
    let mut body = col().key(key).w_full().grow(1.0).shrink().min_w(0.0).min_h(0.0)
        .padding(pad).gap(if compact { 8.0 } else { 10.0 })
        .child(bar(if compact { 120.0 } else { 180.0 }, 12.0, 0.75))
        .child(bar(if compact { 160.0 } else { 280.0 }, 10.0, 0.45))
        .child(bar(if compact { 100.0 } else { 220.0 }, 10.0, 0.35));
    if !compact { body = body.child(bar(240.0, 10.0, 0.28)); }
    body
}

pub(crate) fn open_side_body<H: PanelsHost + 'static>(p: &Pal, call: OpenSideBodyCall<'_>) -> Option<El> {
    if let Some(h) = HOOKS.get() { return Some((h.open_side_body)(p, call)); }
    if !call.col_open && !call.sliding { subscribe_ready(); return None; }
    defer_load(call.col_open);
    let wrap = col().key("side-body-clip").w_full().grow(1.0).min_h(0.0);
    let wrap = if call.sliding || call.resizing_w { wrap.clip_soft(0.0) } else { wrap.clip_rounded(10.0) };
    Some(wrap.child(pane_placeholder::<H>(p, "side-body-loading", call.compact)))
}

pub(crate) fn story_card<H: PanelsHost + 'static>(host: &H, p: &Pal, width: f32, height: f32) -> El {
    if let Some(h) = HOOKS.get() { return (h.story_card)(host, p, width, height); }
    defer_load(true);
    el().key("side-panel").size(width, height)
}

pub(crate) fn pane_box<H: PanelsHost + 'static>(host: &H, p: &Pal, call: PaneBoxCall<'_>) -> El {
    if let Some(h) = HOOKS.get() { return (h.pane_box)(host, p, call); }
    let key = match call.pane { SessionPane::Side => "pane-side", SessionPane::Split => "pane-split", SessionPane::Bottom => "pane-bottom" };
    if !call.flags.1 { subscribe_ready(); return col().key(key).w_full().min_w(0.0).min_h(0.0); }
    defer_load(true);
    let compact = call.pane == SessionPane::Bottom || call.pane_size.0 <= 88.0;
    col().key(key).w_full().grow(1.0).min_w(0.0).min_h(0.0).child(pane_placeholder::<H>(p, "pane-loading", compact))
}

fn dismiss_menu(host: &mut dyn PanelsHost, tx: &mut Tx) { tx.instant(); host.side_mut().menu = SideMenu::Closed; }

pub(crate) fn context_menus<H: PanelsHost + 'static>(host: &H, p: &Pal) -> Vec<El> {
    if let Some(h) = HOOKS.get() { return (h.context_menus)(host, p); }
    if matches!(LOAD_STATE.get(), LoadState::Failed { stale: true }) { return Vec::new(); }
    defer_load(true);
    let scrim = el().key("side-menu-backdrop").transition(Transition::none()).absolute(0.0, 0.0)
        .w_full().h_full().focusable(false).a11y_hidden().press_focuses_below()
        .on_press(|s: &mut H, tx: &mut Tx| dismiss_menu(s, tx))
        .on_secondary_press(|s: &mut H, _: PointerPress, tx: &mut Tx| dismiss_menu(s, tx));
    vec![if opencode_ui::popup::PRESS_ON_DOWN { scrim.press_on_down() } else { scrim }]
}

pub(crate) fn side_tab_gesture(host: &mut dyn PanelsHost, args: TabGestureArgs<'_>, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() { (h.side_tab_gesture)(host, args, tx); return; }
    request_load(); tx.live_only();
}

pub(crate) fn note_zones(host: &dyn PanelsHost) {
    if let Some(h) = HOOKS.get() { (h.note_zones)(host); return; }
    request_load();
}

pub(crate) fn drag_layer(host: &dyn PanelsHost, p: &Pal) -> Option<El> {
    if let Some(h) = HOOKS.get() { return (h.drag_layer)(host, p); }
    defer_load(true); None
}
