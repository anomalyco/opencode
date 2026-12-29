//! Safe function-pointer hook table, readiness bridge, and unloaded placeholder for the
//! `#[rune::split("approval_dock")]` WebAssembly chunk (`approval_dock`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Inherits
//! `#![forbid(unsafe_code)]` from the `session-view` crate root. Until `approval_dock` loads,
//! unloaded Frame-0 callers keep zero static edges into `dock::question::face`,
//! `dock::permission::face`, or `dock::question::key`.

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, KeyEvent, Tracked, Tx, row, spacer, text};

use super::{DockHost, ops, question};
use crate::composer::{RADIUS, composer_fill};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::style::UI;

const ROW_H: f32 = 28.0;

/// Load lifecycle mirrored from `opencode-desktop`'s `approval_dock` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DockLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadKind { Initial, Retry }

/// Consolidated request lifecycle mirrored with `HookSplitDriver`.
/// `Ready` and `Failed { stale: true }` are terminal so stale loads never silently retry.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BridgeState {
    #[default]
    Idle,
    Requested(LoadKind),
    Loading,
    Failed { stale: bool },
    Ready,
}

impl BridgeState {
    fn visible(self) -> DockLoadState {
        match self {
            Self::Idle | Self::Requested(_) | Self::Loading => DockLoadState::Loading,
            Self::Failed { stale } => DockLoadState::Failed { stale },
            Self::Ready => DockLoadState::Ready,
        }
    }
}

#[derive(Clone, Copy)]
struct DockSplitHooks {
    face: fn(&dyn Any, &Pal) -> Option<Vec<El>>,
    question_key: fn(&mut dyn Any, &KeyEvent, &mut Tx) -> bool,
}

thread_local! {
    static HOOKS: Cell<Option<DockSplitHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
}

pub fn register_host(wake: fn(), reload: fn(&mut dyn Any)) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
}

fn set_state(next: BridgeState) {
    if STATE.replace(next).visible() != next.visible() {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

pub fn set_load_state(next: DockLoadState) {
    let mapped = match (STATE.get(), next) {
        (BridgeState::Ready, _) | (_, DockLoadState::Ready) => BridgeState::Ready,
        (BridgeState::Failed { stale: true }, _) | (_, DockLoadState::Failed { stale: true }) => {
            BridgeState::Failed { stale: true }
        }
        (BridgeState::Requested(_), DockLoadState::Loading) => return,
        (_, DockLoadState::Loading) => BridgeState::Loading,
        (_, DockLoadState::Failed { stale: false }) => BridgeState::Failed { stale: false },
        (_, DockLoadState::Idle) => BridgeState::Idle,
    };
    set_state(mapped);
}

#[inline]
pub fn has_request() -> bool { matches!(STATE.get(), BridgeState::Requested(_)) }

#[inline]
pub fn take_requests() -> (bool, bool) {
    match STATE.get() {
        BridgeState::Requested(LoadKind::Initial) => { STATE.set(BridgeState::Loading); (true, false) }
        BridgeState::Requested(LoadKind::Retry) => { STATE.set(BridgeState::Loading); (true, true) }
        BridgeState::Idle | BridgeState::Loading | BridgeState::Failed { .. } | BridgeState::Ready => (false, false),
    }
}

#[inline]
pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
#[inline]
pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }

pub fn reset_on_close() {
    DEFERRED_RENDERED.set(false);
    if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
        STATE.set(BridgeState::Idle);
    }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if STATE.get() != BridgeState::Idle { return; }
    STATE.set(BridgeState::Requested(LoadKind::Initial));
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn defer_load() {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
}

fn request_retry() {
    if !matches!(STATE.get(), BridgeState::Failed { stale: false }) { return; }
    set_state(BridgeState::Requested(LoadKind::Retry));
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn face_hook<S: DockHost>(host: &dyn Any, p: &Pal) -> Option<Vec<El>> {
    super::face_impl(host.downcast_ref::<S>()?, p)
}

fn question_key_hook<S: DockHost>(host: &mut dyn Any, ev: &KeyEvent, tx: &mut Tx) -> bool {
    host.downcast_mut::<S>().is_some_and(|s| super::question_key_impl(s, ev, tx))
}

/// Installs the split-chunk view and key hooks once `#[rune::split("approval_dock")]` loads.
pub fn install_split_hooks<S: DockHost>() {
    HOOKS.set(Some(DockSplitHooks { face: face_hook::<S>, question_key: question_key_hook::<S> }));
}

fn placeholder_bar<S: 'static>(p: &Pal, title: &'static str, state: DockLoadState) -> El {
    let base = row()
        .w_full().h(ROW_H).px(12.0).center_y().gap(8.0)
        .radius(RADIUS)
        .child(text(title).key("title").font(UI).color(p.muted));
    let base = if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(base, opencode_ui::glass::GlassTier::Composer)
    } else {
        base.fill(composer_fill(p)).box_shadow(Pal::ring_out(p.bg_base)).elevate(p.raised)
    };
    let DockLoadState::Failed { stale } = state else {
        let loading = t!("common.loading");
        return base.role("status").label_static(loading)
            .child(text(loading).key("status").font(UI).color(p.faint));
    };
    let label = if stale { t!("rune.plugins.reload") } else { t!("common.retry") };
    let action = row()
        .key("action").role("button").label_static(label)
        .h(20.0).px(6.0).center().radius(4.0)
        .hover(p.hover).press(p.pressed).focus_default(p)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            if !stale { request_retry(); return; }
            if let Some(reload) = HOST_RELOAD.get() { reload(s); }
        })
        .child(text(label).font(UI).color(p.text));
    base.child(spacer()).child(action)
}

pub(super) fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    if let Some(h) = HOOKS.get() { return (h.face)(s, p); }
    let Some(id) = ops::shown(s) else {
        s.dock().clear_rendered();
        return None;
    };
    defer_load();
    let title = if question::has_asking_ops(s) {
        t!("notification.question.title")
    } else {
        t!("notification.permission.title")
    };
    let bar = placeholder_bar::<S>(p, title, STATE.get().visible());
    Some(vec![with_prefixed_key("approval-dock-", &id, |k| bar.key(k))])
}

pub(super) fn question_key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() { return (h.question_key)(s, ev, tx); }
    if ops::shown(s).is_some() { request_load(); }
    false
}
