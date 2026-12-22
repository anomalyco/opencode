//! Safe function-pointer hook table, `pickers_overlay`-owned core helper vtable, load-state
//! tracking, and unloaded modal fallback for the lazy `picker_manage` WebAssembly chunk
//! (`manage::layer` and `manage_ui`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-pickers` does not declare a
//! split-web build cfg. Native builds bypass this module completely. The host installs
//! [`ManageCoreOps`] from `pickers_overlay` (or synchronously before Frame 0 on unsplit web builds)
//! and calls [`install_for`] from the `picker_manage` chunk loader (or eagerly on unsplit web).

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{FreeSplit, Model};
use opencode_ui::dialog::DialogSize;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::widgets::{BODY, DIALOG_CLOSE, button};
use rune::{
    El, EscapeBand, Icon, Spring, TextStyle, Tracked, Transition, Tx, col, el, icon, row, text,
};
use rune_kit::{ButtonVariant, Kit, Loader};
use rune_knobs::Knobs;

use crate::{ModelAction, PickerHost, Pickers, search};

const TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

/// Load lifecycle mirrored from the host's `picker_manage` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type LayerHook = fn(&dyn Any, &Pal) -> Vec<El>;
type ReloadHook = fn(&mut dyn Any);
type CancelHook = fn(&mut dyn Any, &mut Tx);
type VisibleHook = fn(&dyn Any) -> bool;
type CaptureOriginHook = fn(&dyn Any, bool);
type MenuCloseFn = fn(&mut Pickers, &mut Tx);
type SplitFreeFn = for<'a> fn(Vec<(String, Vec<&'a Model>)>) -> FreeSplit<'a>;

/// `Copy` table of `pickers_overlay`-owned helpers invoked indirectly by `picker_manage` so the
/// lazy modal never references `PickerHost` impls or `pickers_overlay`-only helpers directly.
#[derive(Clone, Copy)]
pub struct ManageCoreOps {
    pickers: fn(&dyn Any) -> Option<&Pickers>,
    pickers_mut: fn(&mut dyn Any) -> Option<&mut Pickers>,
    knobs: fn(&dyn Any) -> Option<&Knobs>,
    model_actions: fn(&dyn Any) -> Vec<ModelAction>,
    run_model_action: fn(&mut dyn Any, ModelAction, &mut Tx),
    wire_search_edit: fn(El) -> El,
    menu_scrim: fn(String, MenuCloseFn) -> El,
    cmp_provider_rank: fn(&Model, &Model) -> Ordering,
    newest_first: fn(&Model, &Model) -> Ordering,
    console_provider_ids: fn(&Pickers) -> HashSet<String>,
    split_free_models: SplitFreeFn,
    set_manage_shown: fn(&mut Pickers, Vec<String>, bool),
    visible: fn(&Pickers, &Model) -> bool,
    provider_mark: fn(&str) -> &'static Icon,
    query_new: fn(&str) -> search::Query,
    query_score: fn(&search::Query, &[&str]) -> Option<i64>,
}

#[derive(Clone, Copy)]
struct ManageHooks {
    layer: LayerHook,
}

thread_local! {
    static CORE_OPS: Cell<Option<ManageCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<ManageHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static HOST_CANCEL: Cell<Option<CancelHook>> = const { Cell::new(None) };
    static HOST_VISIBLE: Cell<Option<VisibleHook>> = const { Cell::new(None) };
    static HOST_CAPTURE_ORIGIN: Cell<Option<CaptureOriginHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static WAS_OPEN: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
    static NEEDS_ORIGIN_RESET: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn touch_ready() {
    MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
    READY_GEN.with(Tracked::touch);
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn wake_host() {
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

/// Registers host callbacks used to wake polling, reload on stale builds, cancel immediately on
/// dismiss, query foreground visibility, and snapshot the originating foreground before load.
pub fn register_host(
    wake: fn(),
    reload: ReloadHook,
    cancel: CancelHook,
    visible: VisibleHook,
    capture_origin: CaptureOriginHook,
) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
    HOST_CANCEL.set(Some(cancel));
    HOST_VISIBLE.set(Some(visible));
    HOST_CAPTURE_ORIGIN.set(Some(capture_origin));
}

/// Updates the mirrored loader phase and invalidates subscribed overlay regions on change.
/// Preserves terminal `Ready` and stale-build states.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next
        || cur == LoadState::Ready
        || (matches!(cur, LoadState::Failed { stale: true }) && next != LoadState::Ready)
    {
        return;
    }
    LOAD_STATE.set(next);
    touch_ready();
}

#[inline]
pub fn load_state() -> LoadState {
    LOAD_STATE.get()
}

#[inline]
pub fn is_ready() -> bool {
    HOOKS.get().is_some()
}

#[inline]
pub fn has_core_ops() -> bool {
    CORE_OPS.get().is_some()
}

#[inline]
pub fn has_request() -> bool {
    LOAD_REQ.get() || RETRY_REQ.get()
}

#[inline]
pub fn has_deferred() -> bool {
    DEFERRED_RENDERED.get()
}

#[inline]
pub fn take_deferred() -> bool {
    DEFERRED_RENDERED.replace(false)
}

#[inline]
pub fn has_pending_view() -> bool {
    DEFERRED_RENDERED.get()
        || has_request()
        || matches!(LOAD_STATE.get(), LoadState::Loading | LoadState::Failed { stale: false })
}

pub fn take_requests() -> (bool, bool) {
    let load = LOAD_REQ.replace(false);
    let retry = RETRY_REQ.replace(false);
    (load, retry)
}

#[inline]
pub fn take_driver_reset() -> bool {
    NEEDS_DRIVER_RESET.replace(false)
}

#[inline]
pub fn needs_origin_reset() -> bool {
    NEEDS_ORIGIN_RESET.get()
}

#[inline]
pub fn take_origin_reset() -> bool {
    NEEDS_ORIGIN_RESET.replace(false)
}

/// Clears pending load demand when Manage models closes or loses foreground visibility before
/// settling. Preserves terminal `Ready` and stale-build states. Returns `true` when an unsettled
/// driver reset was queued.
pub fn cancel_pending() -> bool {
    WAS_OPEN.set(false);
    DEFERRED_RENDERED.set(false);
    let cleared_load = LOAD_REQ.replace(false);
    let cleared_retry = RETRY_REQ.replace(false);
    let cleared_req = cleared_load || cleared_retry;
    let cur = LOAD_STATE.get();
    if matches!(cur, LoadState::Loading | LoadState::Failed { stale: false })
        || (cleared_req && cur == LoadState::Idle)
    {
        LOAD_STATE.set(LoadState::Idle);
        NEEDS_DRIVER_RESET.set(true);
        touch_ready();
        return true;
    }
    false
}

/// Clears pending state when the host window closes before the chunk settles.
pub fn reset_on_close() {
    let _ = cancel_pending();
}

/// Builds the `pickers_overlay`-owned [`ManageCoreOps`] table for host `H`.
#[inline(never)]
pub fn build_core_ops<H: PickerHost>() -> ManageCoreOps {
    core_ops::build::<H>()
}

/// Installs a previously constructed [`ManageCoreOps`] table (idempotent).
pub fn install_core_ops(ops: ManageCoreOps) {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(ops));
    }
}

/// Builds and installs [`ManageCoreOps`] for host `H` (idempotent).
#[inline(never)]
pub fn install_core_for<H: PickerHost>() {
    if CORE_OPS.get().is_none() {
        install_core_ops(build_core_ops::<H>());
    }
}

/// Installs the live [`ManageHooks`] table (idempotent) for host `H` without requiring `PickerHost`.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    NEEDS_DRIVER_RESET.set(false);
    set_state(LoadState::Ready);
}

#[inline]
pub(super) fn note_opened() {
    if !is_ready() {
        NEEDS_ORIGIN_RESET.set(true);
    }
}

#[inline]
pub(super) fn cancel_and_wake() {
    if !is_ready() && cancel_pending() {
        wake_host();
    }
}

fn request_load_for(host: &dyn Any) {
    if LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.get() {
        if let Some(capture) = HOST_CAPTURE_ORIGIN.get() {
            capture(host, false);
        }
        LOAD_REQ.set(true);
        wake_host();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) {
        return;
    }
    let prev_retry = RETRY_REQ.replace(true);
    let prev_load = LOAD_REQ.replace(true);
    if !prev_retry || !prev_load {
        wake_host();
    }
}

fn close_manage_tx<S: PickerHost>(s: &mut S, tx: &mut Tx) {
    tx.instant();
    let _ = cancel_pending();
    s.pickers_mut().close_manage();
    if let Some(cancel) = HOST_CANCEL.get() {
        cancel(s, tx);
    }
}

pub(super) fn layer<S: PickerHost>(s: &S, p: &Pal) -> Vec<El> {
    if s.pickers().manage.is_none() {
        if WAS_OPEN.replace(false) {
            cancel_and_wake();
        }
        return Vec::new();
    }
    if let Some(hooks) = HOOKS.get() {
        WAS_OPEN.set(true);
        return (hooks.layer)(s, p);
    }
    if let Some(capture) = HOST_CAPTURE_ORIGIN.get()
        && NEEDS_ORIGIN_RESET.replace(false)
    {
        capture(s, true);
    }
    if HOST_VISIBLE.get().is_some_and(|is_visible| !is_visible(s)) {
        if WAS_OPEN.replace(false) {
            cancel_and_wake();
        }
        return Vec::new();
    }
    WAS_OPEN.set(true);
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load_for(s);
    fallback_layer::<S>(p, LOAD_STATE.get(), RETRY_REQ.get())
}

#[inline(never)]
fn skeleton_bar(p: &Pal, w: f32, h: f32, alpha: f32) -> El {
    el().w(w).h(h).radius(4.0).fill(p.border_muted.alpha(alpha))
}

#[inline(never)]
fn fallback_loading(p: &Pal, k: &Kit) -> El {
    col()
        .key("manage-models-split-loading")
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .child(
            row()
                .role("status")
                .gap(8.0)
                .center_y()
                .child(Loader::new().size(14.0).build(k))
                .child(text(t!("common.loading")).font(BODY).color(p.muted)),
        )
        .child(skeleton_bar(p, 180.0, 12.0, 0.7))
        .child(skeleton_bar(p, 260.0, 10.0, 0.45))
        .child(skeleton_bar(p, 220.0, 10.0, 0.35))
        .child(skeleton_bar(p, 240.0, 10.0, 0.25))
}

fn fallback_failed<S: PickerHost>(p: &Pal, k: &Kit, stale: bool) -> El {
    let (action_label, action_key) = if stale {
        (t!("rune.plugins.reload"), "manage-models-split-reload")
    } else {
        (t!("common.retry"), "manage-models-split-retry")
    };
    let primary = button(action_label, ButtonVariant::Contrast)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            if stale {
                if let Some(reload) = HOST_RELOAD.get() {
                    reload(s);
                }
                return;
            }
            request_retry();
            touch_ready();
        })
        .build(k)
        .key(action_key);
    let close = button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(close_manage_tx::<S>)
        .build(k)
        .key("manage-models-split-failed-close");
    col()
        .key("manage-models-split-failed")
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .child(
            text(t!("common.requestFailed"))
                .role("alert")
                .font(BODY)
                .color(p.muted)
                .wrap()
                .w_full(),
        )
        .child(row().gap(8.0).child(primary).child(close))
}

fn fallback_layer<S: PickerHost>(p: &Pal, state: LoadState, retrying: bool) -> Vec<El> {
    let k = &kit(p);
    let close_btn = el()
        .key("manage-models-split-close")
        .role("button")
        .label_static(t!("common.close"))
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .focusable(true)
        .focus_inset(p)
        .on_press(close_manage_tx::<S>)
        .child(icon(&DIALOG_CLOSE, 16.0).color(p.icon_muted));
    let header = row()
        .key("manage-models-header")
        .w_full()
        .pt(14.0)
        .px(16.0)
        .pb(8.0)
        .gap(8.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text(t!("dialog.model.manage")).font(TITLE).color(p.text))
                .child(text(t!("dialog.model.manage.description")).font(TITLE).color(p.muted)),
        )
        .child(close_btn);
    let body = match state {
        LoadState::Failed { stale } if !retrying => fallback_failed::<S>(p, k, stale),
        LoadState::Idle | LoadState::Loading | LoadState::Ready | LoadState::Failed { .. } => {
            fallback_loading(p, k)
        }
    };
    let dialog = col()
        .elevate(p.overlay)
        .key("manage-models")
        .role("dialog")
        .label_static(t!("dialog.model.manage"))
        .w_full()
        .max_w(DialogSize::Large.width(f32::INFINITY))
        .h(DialogSize::Large.height(f32::INFINITY))
        .shrink()
        .min_h(0.0)
        .radius(12.0)
        .fill(p.bg_base)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .escape_band(EscapeBand::MODAL)
        .modal_tx(true, close_manage_tx::<S>)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .clip_rounded(12.0)
                .child(header)
                .child(rune::hairline(p.border).key("manage-models-rule"))
                .child(body),
        );
    let scrim = el()
        .key("manage-models-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(p.scrim)
        .transition(Transition::none());
    let modal = col()
        .key("manage-models-modal")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .px(16.0)
        .py(48.0)
        .center()
        .transition(Transition::none())
        .child(dialog)
        .raise();
    vec![scrim, modal]
}

#[inline]
pub(super) fn pickers(host: &dyn Any) -> Option<&Pickers> {
    CORE_OPS.get().and_then(|core| (core.pickers)(host))
}

#[inline]
pub(super) fn with_pickers_mut(host: &mut dyn Any, f: impl FnOnce(&mut Pickers)) {
    if let Some(pk) = CORE_OPS.get().and_then(|core| (core.pickers_mut)(host)) {
        f(pk);
    }
}

#[inline]
pub(super) fn with_pickers_mut_or<R>(
    host: &mut dyn Any,
    default: R,
    f: impl FnOnce(&mut Pickers) -> R,
) -> R {
    match CORE_OPS.get().and_then(|core| (core.pickers_mut)(host)) {
        Some(pk) => f(pk),
        None => default,
    }
}

#[inline]
pub(super) fn knobs(host: &dyn Any) -> Option<&Knobs> {
    CORE_OPS.get().and_then(|core| (core.knobs)(host))
}

#[inline]
pub(super) fn model_actions(host: &dyn Any) -> Vec<ModelAction> {
    match CORE_OPS.get() {
        Some(core) => (core.model_actions)(host),
        None => Vec::new(),
    }
}

#[inline]
pub(super) fn run_model_action(host: &mut dyn Any, action: ModelAction, tx: &mut Tx) {
    if let Some(core) = CORE_OPS.get() {
        (core.run_model_action)(host, action, tx);
    }
}

#[inline]
pub(super) fn wire_search_edit(field: El) -> El {
    match CORE_OPS.get() {
        Some(core) => (core.wire_search_edit)(field),
        None => field,
    }
}

#[inline]
pub(super) fn menu_scrim(key: String, close: MenuCloseFn) -> El {
    match CORE_OPS.get() {
        Some(core) => (core.menu_scrim)(key, close),
        None => el().key(key),
    }
}

#[inline]
pub(super) fn cmp_provider_rank(a: &Model, b: &Model) -> Ordering {
    match CORE_OPS.get() {
        Some(core) => (core.cmp_provider_rank)(a, b),
        None => Ordering::Equal,
    }
}

#[inline]
pub(super) fn newest_first(a: &Model, b: &Model) -> Ordering {
    match CORE_OPS.get() {
        Some(core) => (core.newest_first)(a, b),
        None => Ordering::Equal,
    }
}

#[inline]
pub(super) fn console_provider_ids(pk: &Pickers) -> HashSet<String> {
    match CORE_OPS.get() {
        Some(core) => (core.console_provider_ids)(pk),
        None => HashSet::new(),
    }
}

#[inline]
pub(super) fn split_free_models<'a>(groups: Vec<(String, Vec<&'a Model>)>) -> FreeSplit<'a> {
    match CORE_OPS.get() {
        Some(core) => (core.split_free_models)(groups),
        None => FreeSplit { groups: Vec::new(), free: None },
    }
}

#[inline]
pub(super) fn set_manage_shown(pk: &mut Pickers, keys: Vec<String>, shown: bool) {
    if let Some(core) = CORE_OPS.get() {
        (core.set_manage_shown)(pk, keys, shown);
    }
}

#[inline]
pub(super) fn visible(pk: &Pickers, m: &Model) -> bool {
    CORE_OPS.get().is_some_and(|core| (core.visible)(pk, m))
}

#[inline]
pub(super) fn provider_mark(key: &str) -> Option<&'static Icon> {
    CORE_OPS.get().map(|core| (core.provider_mark)(key))
}

#[inline]
pub(super) fn query_new(query: &str) -> Option<search::Query> {
    CORE_OPS.get().map(|core| (core.query_new)(query))
}

#[inline]
pub(super) fn query_score(query: &search::Query, fields: &[&str]) -> Option<i64> {
    CORE_OPS.get().and_then(|core| (core.query_score)(query, fields))
}

/// Core helper bindings reachable exclusively through [`build_core_ops`] / [`install_core_for`].
mod core_ops {
    use std::any::Any;

    use opencode_ui::popover as pop;
    use rune::{El, Tx};
    use rune_knobs::Knobs;

    use super::{ManageCoreOps, MenuCloseFn};
    use crate::{ModelAction, PickerHost, Pickers, host, mark, order, search};

    fn pickers_impl<H: PickerHost>(host: &dyn Any) -> Option<&Pickers> {
        host.downcast_ref::<H>().map(<H as PickerHost>::pickers)
    }

    fn pickers_mut_impl<H: PickerHost>(host: &mut dyn Any) -> Option<&mut Pickers> {
        host.downcast_mut::<H>().map(<H as PickerHost>::pickers_mut)
    }

    fn knobs_impl<H: PickerHost>(host: &dyn Any) -> Option<&Knobs> {
        host.downcast_ref::<H>().map(<H as PickerHost>::knobs)
    }

    fn model_actions_impl<H: PickerHost>(host: &dyn Any) -> Vec<ModelAction> {
        match host.downcast_ref::<H>() {
            Some(s) => s.picker_model_actions(),
            None => Vec::new(),
        }
    }

    fn run_model_action_impl<H: PickerHost>(host: &mut dyn Any, action: ModelAction, tx: &mut Tx) {
        if let Some(s) = host.downcast_mut::<H>() {
            s.picker_model_action(action, tx);
        }
    }

    fn wire_search_edit_impl<H: PickerHost>(field: El) -> El {
        field.on_edit_opt(|s: &mut H| s.pickers_mut().manage_search_mut())
    }

    fn menu_scrim_impl<H: PickerHost>(key: String, close: MenuCloseFn) -> El {
        pop::scrim_with::<H>(key, |s: &H| s.knobs(), move |s: &mut H, tx: &mut Tx| {
            close(s.pickers_mut(), tx);
        })
    }

    pub(super) fn build<H: PickerHost>() -> ManageCoreOps {
        ManageCoreOps {
            pickers: pickers_impl::<H>,
            pickers_mut: pickers_mut_impl::<H>,
            knobs: knobs_impl::<H>,
            model_actions: model_actions_impl::<H>,
            run_model_action: run_model_action_impl::<H>,
            wire_search_edit: wire_search_edit_impl::<H>,
            menu_scrim: menu_scrim_impl::<H>,
            cmp_provider_rank: host::cmp_provider_rank,
            newest_first: order::newest_first,
            console_provider_ids: Pickers::console_provider_ids,
            split_free_models: opencode_kit::model::split_free_models,
            set_manage_shown: Pickers::set_manage_shown_direct,
            visible: Pickers::visible,
            provider_mark: mark::mark,
            query_new: search::Query::new,
            query_score: search::Query::score,
        }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use rune::El;

    use super::ManageHooks;

    fn layer_hook<H: 'static>(host: &dyn Any, p: &Pal) -> Vec<El> {
        let Some(s) = host.downcast_ref::<H>() else {
            return Vec::new();
        };
        super::super::layer_impl(s, p)
    }

    pub(super) fn build<H: 'static>() -> ManageHooks {
        ManageHooks {
            layer: layer_hook::<H>,
        }
    }
}
