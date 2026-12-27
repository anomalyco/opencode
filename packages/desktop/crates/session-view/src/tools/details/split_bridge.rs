//! Safe function-pointer hook table, load-state tracking, and unloaded overlay cards for the
//! `#[rune::split("tool_details")]` WebAssembly chunk (`tools::details` and its `calls`, `chrome`,
//! `lines`, `tree`, and `zone` submodules).
//!
//! Inherits `#![forbid(unsafe_code)]` from `session_view`'s crate root. Installed once from
//! `apps/desktop` via [`DetailsSplitBridge::install_for`] after `tool_details` loads so
//! `media_lightbox.wasm` and unloaded Frame-0 builds retain zero static edges into `overlay_inner`,
//! `resolve_prepared`, `build_details`, `DETAILS_CACHE`, or `<S as DetailsOps>`.

use std::any::Any;
use std::cell::Cell;

use opencode_i18n::t;
use opencode_ui::style::activity_ring_sized;
use opencode_ui::widgets::{BODY, BODY_MED, button, modal};
use rune::{Cx, El, Tracked, Tx, col, row, text};
use rune_kit::ButtonVariant;

use super::{
    cache_bytes_impl, cached_has_call_impl, clear_details_cache, clear_on_rest_impl,
    close_overlay_inner, is_open_inner, overlay_inner,
};
use crate::TimelineHost;
use crate::diagram::DetailsSplitBridge;
use crate::palette::{Elevate as _, Pal, kit};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type OverlayFn = fn(&dyn Any, &Pal, &dyn Fn() -> [f32; 2]) -> Vec<El>;
type CachedHasCallFn = fn(u64, &str, u64, &str) -> Option<bool>;

#[derive(Clone, Copy)]
struct SplitHooks {
    overlay: OverlayFn,
    clear_cache: fn(),
    clear_on_rest: fn(),
    cache_bytes: fn() -> usize,
    cached_has_call: CachedHasCallFn,
}

thread_local! {
    static HOOKS: Cell<Option<SplitHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static WAS_OPEN: Cell<bool> = const { Cell::new(false) };
    static DEFERRED: Cell<bool> = const { Cell::new(false) };
    static CLOSED: Cell<bool> = const { Cell::new(false) };
}

fn set_load_state(next: LoadState) {
    if LOAD_STATE.replace(next) != next {
        READY_GEN.with(Tracked::touch);
    }
}

fn reset_pending_state() {
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    DEFERRED.set(false);
    WAS_OPEN.set(false);
    if !matches!(LOAD_STATE.get(), LoadState::Ready | LoadState::Failed { stale: true }) {
        LOAD_STATE.set(LoadState::Idle);
    }
}

fn overlay_impl<S: TimelineHost>(h: &dyn Any, p: &Pal, ws: &dyn Fn() -> [f32; 2]) -> Vec<El> {
    h.downcast_ref::<S>().map_or_else(Vec::new, |s| overlay_inner(s, p, ws))
}

// Anchored on `DetailsSplitBridge` so `tools::details` stays private without touching `tools/mod.rs`.
impl DetailsSplitBridge {
    #[doc(hidden)]
    pub fn install_for<S: TimelineHost>() {
        HOOKS.set(Some(SplitHooks {
            overlay: overlay_impl::<S>,
            clear_cache: clear_details_cache,
            clear_on_rest: clear_on_rest_impl,
            cache_bytes: cache_bytes_impl,
            cached_has_call: cached_has_call_impl,
        }));
        set_load_state(LoadState::Ready);
    }

    #[doc(hidden)]
    pub fn tool_details_open() { CLOSED.set(false); }

    #[doc(hidden)]
    pub fn tool_details_register_host(wake: fn(), reload: fn(&mut dyn Any)) {
        HOST_WAKE.set(Some(wake));
        HOST_RELOAD.set(Some(reload));
    }

    #[doc(hidden)]
    pub fn tool_details_has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }

    #[doc(hidden)]
    pub fn tool_details_take_requests() -> (bool, bool) {
        (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
    }

    #[doc(hidden)]
    pub fn tool_details_set_loading() {
        if !matches!(LOAD_STATE.get(), LoadState::Ready | LoadState::Failed { stale: true }) {
            set_load_state(LoadState::Loading);
        }
    }

    #[doc(hidden)]
    pub fn tool_details_set_failed(stale: bool) {
        if !matches!(LOAD_STATE.get(), LoadState::Ready | LoadState::Failed { stale: true }) {
            set_load_state(LoadState::Failed { stale });
        }
    }

    #[doc(hidden)]
    pub fn tool_details_has_deferred() -> bool { DEFERRED.get() }

    #[doc(hidden)]
    pub fn tool_details_take_deferred() -> bool { DEFERRED.replace(false) }

    #[doc(hidden)]
    pub fn tool_details_is_ready() -> bool { HOOKS.get().is_some() }

    #[doc(hidden)]
    pub fn tool_details_is_closed() -> bool { CLOSED.get() }

    #[doc(hidden)]
    pub fn tool_details_should_reset_driver() -> bool {
        !matches!(LOAD_STATE.get(), LoadState::Ready | LoadState::Failed { stale: true })
    }

    #[doc(hidden)]
    pub fn tool_details_cancel_pending() { reset_pending_state(); }

    #[doc(hidden)]
    pub fn tool_details_reset_on_close() {
        CLOSED.set(true);
        reset_pending_state();
    }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
}

fn request_load() {
    if !LOAD_REQ.replace(true) && let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn queue_retry() {
    let already = RETRY_REQ.replace(true);
    LOAD_REQ.set(true);
    if !already && let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn request_retry() {
    if CLOSED.get() || !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) {
        return;
    }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(LoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn close_overlay_tx<S: TimelineHost>(s: &mut S, tx: &mut Tx) {
    close_overlay_inner(s);
    tx.instant();
}

pub(super) fn clear_on_rest_hook() {
    if let Some(h) = HOOKS.get() {
        (h.clear_on_rest)();
    }
}

pub(super) fn cache_bytes() -> usize {
    HOOKS.get().map_or(0, |h| (h.cache_bytes)())
}

pub(super) fn cached_has_call(src: u64, sid: &str, ver: u64, id: &str) -> Option<bool> {
    HOOKS.get().and_then(|h| (h.cached_has_call)(src, sid, ver, id))
}

pub(super) fn overlay<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
    if !is_open_inner(s) {
        if WAS_OPEN.replace(false) {
            if let Some(h) = HOOKS.get() {
                (h.clear_cache)();
            } else {
                DEFERRED.set(false);
                LOAD_REQ.set(false);
                RETRY_REQ.set(false);
                if !CLOSED.get()
                    && matches!(
                        LOAD_STATE.get(),
                        LoadState::Loading | LoadState::Failed { stale: false }
                    )
                    && let Some(wake) = HOST_WAKE.get()
                {
                    wake();
                }
            }
        }
        return Vec::new();
    }
    subscribe_ready();
    if let Some(h) = HOOKS.get() {
        WAS_OPEN.set(true);
        return (h.overlay)(
            s,
            p,
            &|| cx.layout_size("zoomed").or_else(|| cx.layout_size("window")).unwrap_or([1280.0, 820.0]),
        );
    }
    let fresh = !WAS_OPEN.replace(true);
    DEFERRED.set(true);
    let state = LOAD_STATE.get();
    if !CLOSED.get() {
        if state == LoadState::Idle {
            request_load();
        } else if fresh && matches!(state, LoadState::Failed { stale: false }) {
            queue_retry();
        }
    }
    let card = match state {
        LoadState::Failed { stale } if !RETRY_REQ.get() => {
            failed_card(p, stale, close_overlay_tx::<S>)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready | LoadState::Failed { .. } => {
            loading_card(p)
        }
    };
    modal("tool-details-split", p, card.modal_tx(true, close_overlay_tx::<S>), None)
}

#[inline(never)]
fn loading_card(p: &Pal) -> El {
    row()
        .key("tool-details-loading")
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .center_y()
        .radius(10.0)
        .fill(p.layer1)
        .border(0.5, p.border_muted)
        .elevate(p.overlay)
        .child(activity_ring_sized(p, 14.0))
        .child(text(t!("common.loading")).font(BODY).color(p.muted))
}

#[inline(never)]
fn failed_card<S: TimelineHost>(p: &Pal, stale: bool, dismiss: fn(&mut S, &mut Tx)) -> El {
    let (title, detail) = if stale {
        (
            "A new version is available",
            "Reload the page to open tool details with the latest build.",
        )
    } else {
        ("Couldn't load tool details", "Check your connection and try again.")
    };
    let k = &kit(p);
    let primary = if stale {
        button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|s: &mut S, tx: &mut Tx| {
                tx.instant();
                if let Some(reload) = HOST_RELOAD.get() {
                    reload(s);
                }
            })
            .build(k)
            .key("tool-details-reload")
    } else {
        button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|_: &mut S, tx: &mut Tx| {
                tx.instant();
                request_retry();
            })
            .build(k)
            .key("tool-details-retry")
    };
    let close = button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            dismiss(s, tx);
        })
        .build(k)
        .key("tool-details-close");
    col()
        .key("tool-details-failed")
        .w_full()
        .max_w(360.0)
        .padding(18.0)
        .gap(10.0)
        .radius(10.0)
        .fill(p.layer1)
        .border(0.5, p.border_muted)
        .elevate(p.overlay)
        .child(text(title).font(BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary).child(close))
}
