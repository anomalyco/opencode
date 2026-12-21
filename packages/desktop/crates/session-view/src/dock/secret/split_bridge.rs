//! Safe function-pointer hook table, readiness bridge, and unloaded placeholders for the
//! `#[rune::split("secret_forms")]` WebAssembly chunk (`dock::secret`, `tools::secret`, and
//! `question_row`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Unloaded Frame-0
//! callers keep zero static edges into `render_secret_form_parts`, `rune_kit::TextInput`,
//! `tools::secret::{pending_card, settled_card}`, or `question_row::{answered, cached_answers}`.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{ToolPayload, ToolStatus};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tracked, Tx, col, row, spacer, text};

use crate::TimelineHost;
use crate::composer::{RADIUS, composer_fill};
use crate::dock::DockHost;
use crate::focus::FocusExt;
use crate::palette::{Elevate, Pal};
use crate::style::UI;

const ROW_H: f32 = 28.0;

/// Load lifecycle mirrored from `opencode-desktop`'s `secret_forms` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SecretFormsLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

#[derive(Clone, Copy)]
struct SecretFormHooks {
    dock_face: fn(&dyn Any, &Pal) -> Option<Vec<El>>,
    tool_view: fn(&dyn Any, &Pal, &str, &str, &ToolStatus, &ToolPayload) -> El,
    question_view: fn(&dyn Any, &Pal, &str, &str, &ToolStatus, &ToolPayload) -> El,
    question_is_open: fn(&dyn Any, &str, &ToolStatus, &ToolPayload) -> bool,
}

thread_local! {
    static HOOKS: Cell<Option<SecretFormHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<SecretFormsLoadState> = const { Cell::new(SecretFormsLoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_DOCK: Cell<bool> = const { Cell::new(false) };
}

pub fn register_host(wake: fn(), reload: fn(&mut dyn Any)) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
}

pub fn set_load_state(next: SecretFormsLoadState) {
    if LOAD_STATE.replace(next) != next {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

#[inline]
pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
#[inline]
pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
#[inline]
pub fn has_deferred() -> (bool, bool) { (DEFERRED_RENDERED.get(), DEFERRED_DOCK.get()) }
#[inline]
pub fn take_deferred() -> (bool, bool) { (DEFERRED_RENDERED.replace(false), DEFERRED_DOCK.replace(false)) }

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if LOAD_STATE.get() == SecretFormsLoadState::Idle
        && !LOAD_REQ.replace(true)
        && let Some(wake) = HOST_WAKE.get()
    {
        wake();
    }
}

fn defer_load() {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), SecretFormsLoadState::Failed { stale: false }) {
        return;
    }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(SecretFormsLoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn dock_face_hook<S: DockHost>(host: &dyn Any, p: &Pal) -> Option<Vec<El>> {
    host.downcast_ref::<S>().and_then(|s| super::face_impl(s, p))
}

fn tool_view_hook<S: TimelineHost>(
    host: &dyn Any, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload,
) -> El {
    match host.downcast_ref::<S>() {
        Some(s) => crate::tools::secret::view_impl(s, p, session, id, status, payload),
        None => col().w_full(),
    }
}

fn question_view_hook<S: TimelineHost>(
    host: &dyn Any, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload,
) -> El {
    match host.downcast_ref::<S>() {
        Some(s) => crate::question_row::view_impl(s, p, session, id, status, payload),
        None => col().w_full(),
    }
}

fn question_is_open_hook<S: TimelineHost>(
    host: &dyn Any, id: &str, status: &ToolStatus, payload: &ToolPayload,
) -> bool {
    host.downcast_ref::<S>().is_some_and(|s| crate::question_row::is_open_impl(s, id, status, payload))
}

/// Installs the split-chunk render hooks once `#[rune::split("secret_forms")]` finishes loading.
pub fn install_split_hooks<S: DockHost>() {
    HOOKS.set(Some(SecretFormHooks {
        dock_face: dock_face_hook::<S>,
        tool_view: tool_view_hook::<S>,
        question_view: question_view_hook::<S>,
        question_is_open: question_is_open_hook::<S>,
    }));
}

fn placeholder_bar<S: 'static>(p: &Pal, title: &'static str, state: SecretFormsLoadState) -> El {
    let base = row().w_full().h(ROW_H).center_y().gap(8.0)
        .child(text(title).key("title").font(UI).color(p.muted));
    let SecretFormsLoadState::Failed { stale } = state else {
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
    if let Some(h) = HOOKS.get() { return (h.dock_face)(s, p); }
    let form_id = super::id_ops(s)?;
    s.dock().set_rendered(None);
    DEFERRED_DOCK.set(true);
    defer_load();
    let title = t!("settings.secrets.title");
    let card = with_prefixed_key("secret-dock-", &form_id, |k| col().key(k))
        .role("region").label_static(title).w_full().px(14.0).py(12.0)
        .radius(RADIUS).fill(composer_fill(p)).box_shadow(Pal::ring_out(p.bg_base)).elevate(p.raised)
        .child(placeholder_bar::<S>(p, title, LOAD_STATE.get()));
    Some(vec![card])
}

pub(crate) fn tool_view<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload,
) -> El {
    if let Some(h) = HOOKS.get() { return (h.tool_view)(s, p, session, id, status, payload); }
    defer_load();
    let bar = placeholder_bar::<S>(p, t!("settings.secrets.title"), LOAD_STATE.get());
    with_prefixed_key("secret-card-", id, |k| bar.key(k))
}

pub(crate) fn question_view<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload,
) -> El {
    if let Some(h) = HOOKS.get() { return (h.question_view)(s, p, session, id, status, payload); }
    defer_load();
    let bar = placeholder_bar::<S>(p, t!("ui.tool.questions"), LOAD_STATE.get());
    with_prefixed_key("question-", id, |k| bar.key(k))
}

pub(crate) fn question_is_open<S: TimelineHost>(
    s: &S, id: &str, status: &ToolStatus, payload: &ToolPayload,
) -> bool {
    if let Some(h) = HOOKS.get() { return (h.question_is_open)(s, id, status, payload); }
    defer_load();
    false
}
