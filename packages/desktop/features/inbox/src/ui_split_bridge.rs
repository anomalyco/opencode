//! Safe function-pointer hook table, `inbox`-owned [`InboxUiCoreOps`] vtable, and load-state
//! tracking for the lazy `inbox_ui` WebAssembly chunk (queue tray panel, row flights, transfer
//! flush, and per-message send-status footer).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-inbox` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_core_ops`] (via [`build_core_ops`]) and [`install_for`]
//! synchronously before Frame 0 on unsplit web builds; split web builds install [`InboxUiCoreOps`]
//! synchronously from the already-loaded `inbox` chunk (`inbox_ui_core_ops`) and call
//! [`install_for`] exclusively from the `inbox_ui` split loader so `<App as QueueHost>` and
//! `<App as SendFailedHost>` vtable coercions never enter `shared.wasm`.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_kit::model::InboxItem;
use opencode_ui::palette::Pal;
use rune::{El, Live, Tracked, Tx, col};

use crate::queue::QueueHost;
use crate::queue::machine::Queue;
use crate::queue::view::{Row, RowLabel, RowReveals};
use crate::send_failed::SendFailedHost;

/// Boxed caption builder passed across the `enqueue_card` split boundary.
pub type CardCaption = Box<dyn Fn(&Pal) -> El>;

/// Launch destination key and landing opacity gate returned by `enqueue_target`.
pub type EnqueueTarget = Option<(String, Live<f32>)>;

/// Load lifecycle mirrored from `opencode-desktop`'s `inbox_ui` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

/// `Copy` vtable of `inbox`-owned helpers and host-trait coercions invoked indirectly by
/// `inbox_ui` so shared queue/outbox helpers and host vtables stay out of `shared.wasm`.
#[derive(Clone, Copy)]
pub struct InboxUiCoreOps {
    as_queue_host: fn(&dyn Any) -> Option<&dyn QueueHost>,
    as_queue_host_mut: fn(&mut dyn Any) -> Option<&mut dyn QueueHost>,
    as_send_failed_host: fn(&dyn Any) -> Option<&dyn SendFailedHost>,
    as_send_failed_host_mut: fn(&mut dyn Any) -> Option<&mut dyn SendFailedHost>,
    rows: fn(&dyn QueueHost, &str) -> Vec<Row>,
    row_label: fn(&InboxItem) -> RowLabel,
    retain_session_rows: fn(&RowReveals, &str, &[Row], Option<&Queue>),
    edit_queued: fn(&mut dyn QueueHost, &str, &str) -> bool,
    reorder_queued: fn(&mut dyn QueueHost, &str, Vec<String>),
    steer_queued: fn(&mut dyn QueueHost, &str, &str),
    undo_queued: fn(&mut dyn QueueHost, &str, &str),
    withdraw: fn(&mut dyn QueueHost, &str, &str, &mut Tx),
    arm_timers_wake: fn(&dyn QueueHost, f64, f32, &mut Tx),
    release_descent: fn(&mut dyn QueueHost, &str, u32),
    outbox_action: fn(&mut dyn SendFailedHost, &str, &str),
    retry_send: fn(&mut dyn SendFailedHost, &str),
    edit_failed_send: fn(&mut dyn SendFailedHost, &str),
}

#[derive(Clone, Copy)]
struct InboxUiHooks {
    panel: fn(&dyn Any, &Pal, &str, bool) -> El,
    dismiss_row: fn(&dyn QueueHost, &str, Option<&mut Tx>),
    flush_descents: fn(&mut dyn QueueHost, &mut Tx) -> bool,
    launch_row_steer: fn(&dyn QueueHost, &str, &str, &str, &str, &mut Tx),
    enqueue_target: fn(&mut dyn QueueHost, &str, &str, &mut Tx) -> EnqueueTarget,
    enqueue_card: fn(&mut dyn QueueHost, &str, &str, &str, CardCaption, &mut Tx),
    flight_targets: fn(&dyn QueueHost, &str) -> Vec<(String, bool)>,
    footer: fn(&dyn Any, &Pal, &str) -> Option<El>,
}

thread_local! {
    static CORE_OPS: Cell<Option<InboxUiCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<InboxUiHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn touch_ready() {
    MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
    READY_GEN.with(Tracked::touch);
}

#[inline]
fn wake_host() {
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

/// Subscribes the enclosing reactive region and `rune::memo` scope to `inbox_ui` state changes.
#[inline]
pub fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

/// Registers the host wake callback used to schedule `inbox_ui` split-driver polls.
pub fn register_host(wake: fn()) { HOST_WAKE.set(Some(wake)); }

/// Updates the mirrored loader phase, preserving terminal `Ready` and stale-build states.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next || cur == LoadState::Ready || (matches!(cur, LoadState::Failed { stale: true }) && next != LoadState::Ready) {
        return;
    }
    LOAD_STATE.set(next);
    touch_ready();
}

#[inline] pub fn load_state() -> LoadState { LOAD_STATE.get() }
#[inline] pub fn is_ready() -> bool { HOOKS.get().is_some() }
#[inline] pub fn has_core_ops() -> bool { CORE_OPS.get().is_some() }
#[inline] pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
#[inline] pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
#[inline] pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }
#[inline] pub fn take_driver_reset() -> bool { NEEDS_DRIVER_RESET.replace(false) }

#[inline]
pub fn needs_poll() -> bool {
    DEFERRED_RENDERED.get() || has_request() || NEEDS_DRIVER_RESET.get()
        || matches!(LOAD_STATE.get(), LoadState::Loading | LoadState::Failed { stale: false })
}

/// Unconditionally consumes and clears both queued load and retry request flags.
pub fn take_requests() -> (bool, bool) {
    let load = LOAD_REQ.replace(false);
    let retry = RETRY_REQ.replace(false);
    (load, retry)
}

/// Marks a deferred UI render and requests an initial `inbox_ui` load when idle.
pub fn request_load_if_idle() {
    DEFERRED_RENDERED.set(true);
    if HOOKS.get().is_none() && LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) {
        wake_host();
    }
}

/// Marks a deferred UI render and requests a load or retry after a transient failure.
pub fn request_retry() {
    DEFERRED_RENDERED.set(true);
    if HOOKS.get().is_some() { return; }
    match LOAD_STATE.get() {
        LoadState::Idle => if !LOAD_REQ.replace(true) { wake_host(); },
        LoadState::Failed { stale: false } => {
            let prev_retry = RETRY_REQ.replace(true);
            let prev_load = LOAD_REQ.replace(true);
            if !prev_retry || !prev_load { wake_host(); }
        }
        LoadState::Loading | LoadState::Ready | LoadState::Failed { stale: true } => {}
    }
}

/// Clears queued requests and resets non-terminal loader state (preserving `Ready` and stale).
pub fn cancel_pending() {
    DEFERRED_RENDERED.set(false);
    let cleared_load = LOAD_REQ.replace(false);
    let cleared_retry = RETRY_REQ.replace(false);
    let cleared_req = cleared_load || cleared_retry;
    let cur = LOAD_STATE.get();
    if matches!(cur, LoadState::Loading | LoadState::Failed { stale: false }) || (cleared_req && cur == LoadState::Idle) {
        LOAD_STATE.set(LoadState::Idle);
        NEEDS_DRIVER_RESET.set(true);
        touch_ready();
    }
}

/// Clears pending state when the host window closes before the chunk settles.
pub fn reset_on_close() { cancel_pending(); }

/// Compact tag (`0` when ready, `1..=4` while unloaded) mixed into non-zero `footer_version`
/// hashes so timeline rows invalidate when `inbox_ui` transitions state.
#[inline]
pub fn footer_state_tag() -> u64 {
    if HOOKS.get().is_some() { return 0; }
    match LOAD_STATE.get() {
        LoadState::Idle => 1,
        LoadState::Loading => 2,
        LoadState::Failed { stale: false } => 3,
        LoadState::Failed { stale: true } => 4,
        LoadState::Ready => 0,
    }
}

/// Builds the `inbox`-owned [`InboxUiCoreOps`] table for host `H`.
///
/// Call only from the `inbox` chunk (or unsplit web startup before Frame 0).
#[inline(never)]
pub fn build_core_ops<H: QueueHost + SendFailedHost + 'static>() -> InboxUiCoreOps {
    core_cold::build::<H>()
}

/// Registers the `inbox`-owned [`InboxUiCoreOps`] table (idempotent; first install wins).
#[inline]
pub fn install_core_ops(ops: InboxUiCoreOps) {
    if CORE_OPS.get().is_none() { CORE_OPS.set(Some(ops)); }
}

/// Installs the live `InboxUiHooks` table (idempotent) for host `H`.
///
/// Bounds `H: 'static` only so `inbox_ui` emits no host-trait vtable relocations.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() { HOOKS.set(Some(cold::build::<H>())); }
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    NEEDS_DRIVER_RESET.set(false);
    set_state(LoadState::Ready);
}

#[inline]
pub(crate) fn empty_panel() -> El {
    col().key("queue").w_full().max_w(opencode_ui::style::dock_w()).radius(10.0).clip_soft(0.0).h(0.0)
}

pub fn panel_any(host: &dyn Any, p: &Pal, session: &str, busy: bool) -> El {
    if let Some(hooks) = HOOKS.get() && has_core_ops() { return (hooks.panel)(host, p, session, busy); }
    empty_panel()
}

pub fn footer_any(host: &dyn Any, p: &Pal, id: &str) -> Option<El> {
    if let Some(hooks) = HOOKS.get() && has_core_ops() { return (hooks.footer)(host, p, id); }
    None
}

pub fn dismiss_row_any(host: &dyn Any, session: &str, tx: Option<&mut Tx>) {
    if let Some(hooks) = HOOKS.get() && let Some(q) = as_queue_host(host) { (hooks.dismiss_row)(q, session, tx); }
}

pub fn flush_descents_any(host: &mut dyn Any, tx: &mut Tx) -> bool {
    if let Some(hooks) = HOOKS.get() && let Some(c) = CORE_OPS.get() && let Some(q) = (c.as_queue_host_mut)(host) {
        return (hooks.flush_descents)(q, tx);
    }
    false
}

pub fn launch_row_steer_any(host: &dyn Any, session: &str, from: &str, id: &str, target: &str, tx: &mut Tx) {
    if let Some(hooks) = HOOKS.get() && let Some(q) = as_queue_host(host) {
        (hooks.launch_row_steer)(q, session, from, id, target, tx);
        return;
    }
    tx.instant();
}

pub fn enqueue_target_any(host: &mut dyn Any, session: &str, id: &str, tx: &mut Tx) -> EnqueueTarget {
    if let Some(hooks) = HOOKS.get() && let Some(c) = CORE_OPS.get() && let Some(q) = (c.as_queue_host_mut)(host) {
        return (hooks.enqueue_target)(q, session, id, tx);
    }
    None
}

pub fn enqueue_card_any(host: &mut dyn Any, session: &str, prompt: &str, file: &str, caption: CardCaption, tx: &mut Tx) {
    if let Some(hooks) = HOOKS.get() && let Some(c) = CORE_OPS.get() && let Some(q) = (c.as_queue_host_mut)(host) {
        (hooks.enqueue_card)(q, session, prompt, file, caption, tx);
    }
}

pub(crate) fn panel<H: QueueHost + 'static>(host: &H, p: &Pal, session: &str, busy: bool) -> El {
    if let Some(hooks) = HOOKS.get() && has_core_ops() { return (hooks.panel)(host, p, session, busy); }
    let inbox = host.inboxes().get(session);
    let has_rows = !host.dock_shown() && match host.queue_ops().get(session) {
        Some(q) => q.has_rows(inbox),
        None => inbox.is_some_and(|i| i.queued().next().is_some()),
    };
    if has_rows { subscribe_ready(); request_load_if_idle(); }
    empty_panel()
}

pub(crate) fn dismiss_row(host: &dyn QueueHost, session: &str, tx: Option<&mut Tx>) {
    if let Some(hooks) = HOOKS.get() { (hooks.dismiss_row)(host, session, tx); }
}

pub(crate) fn flush_descents(host: &mut dyn QueueHost, tx: &mut Tx) -> bool {
    match HOOKS.get() { Some(hooks) => (hooks.flush_descents)(host, tx), None => false }
}

pub(crate) fn launch_row_steer(host: &dyn QueueHost, session: &str, from: &str, id: &str, target: &str, tx: &mut Tx) {
    match HOOKS.get() { Some(hooks) => (hooks.launch_row_steer)(host, session, from, id, target, tx), None => tx.instant() }
}

pub(crate) fn enqueue_target(host: &mut dyn QueueHost, session: &str, id: &str, tx: &mut Tx) -> EnqueueTarget {
    match HOOKS.get() { Some(hooks) => (hooks.enqueue_target)(host, session, id, tx), None => None }
}

pub(crate) fn enqueue_card(host: &mut dyn QueueHost, session: &str, prompt: &str, file: &str, caption: CardCaption, tx: &mut Tx) {
    if let Some(hooks) = HOOKS.get() { (hooks.enqueue_card)(host, session, prompt, file, caption, tx); }
}

pub(crate) fn flight_targets(host: &dyn QueueHost, session: &str) -> Vec<(String, bool)> {
    match HOOKS.get() { Some(hooks) => (hooks.flight_targets)(host, session), None => Vec::new() }
}

pub(crate) fn footer<H: SendFailedHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    if let Some(hooks) = HOOKS.get() && has_core_ops() { return (hooks.footer)(host, p, id); }
    if crate::send_failed::view::footer_version(host, id) != 0 { subscribe_ready(); request_load_if_idle(); }
    None
}

#[inline]
pub(crate) fn as_queue_host(host: &dyn Any) -> Option<&dyn QueueHost> {
    match CORE_OPS.get() { Some(c) => (c.as_queue_host)(host), None => None }
}

#[inline]
pub(crate) fn with_queue_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn QueueHost)) {
    if let Some(c) = CORE_OPS.get() && let Some(h) = (c.as_queue_host_mut)(host) { f(h); }
}

#[inline]
pub(crate) fn as_send_failed_host(host: &dyn Any) -> Option<&dyn SendFailedHost> {
    match CORE_OPS.get() { Some(c) => (c.as_send_failed_host)(host), None => None }
}

#[inline]
pub(crate) fn with_send_failed_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn SendFailedHost)) {
    if let Some(c) = CORE_OPS.get() && let Some(h) = (c.as_send_failed_host_mut)(host) { f(h); }
}

#[inline] pub(crate) fn rows(host: &dyn QueueHost, session: &str) -> Vec<Row> { match CORE_OPS.get() { Some(c) => (c.rows)(host, session), None => Vec::new() } }
#[inline] pub(crate) fn row_label(item: &InboxItem) -> RowLabel { match CORE_OPS.get() { Some(c) => (c.row_label)(item), None => RowLabel::default() } }
#[inline] pub(crate) fn retain_session_rows(reveals: &RowReveals, session: &str, rows: &[Row], ops: Option<&Queue>) { if let Some(c) = CORE_OPS.get() { (c.retain_session_rows)(reveals, session, rows, ops); } }
#[inline] pub(crate) fn edit_queued(host: &mut dyn QueueHost, session: &str, id: &str) -> bool { match CORE_OPS.get() { Some(c) => (c.edit_queued)(host, session, id), None => false } }
#[inline] pub(crate) fn reorder_queued(host: &mut dyn QueueHost, session: &str, ids: Vec<String>) { if let Some(c) = CORE_OPS.get() { (c.reorder_queued)(host, session, ids); } }
#[inline] pub(crate) fn steer_queued(host: &mut dyn QueueHost, session: &str, id: &str) { if let Some(c) = CORE_OPS.get() { (c.steer_queued)(host, session, id); } }
#[inline] pub(crate) fn undo_queued(host: &mut dyn QueueHost, session: &str, id: &str) { if let Some(c) = CORE_OPS.get() { (c.undo_queued)(host, session, id); } }
#[inline] pub(crate) fn withdraw(host: &mut dyn QueueHost, session: &str, id: &str, tx: &mut Tx) { if let Some(c) = CORE_OPS.get() { (c.withdraw)(host, session, id, tx); } }
#[inline] pub(crate) fn arm_timers_wake(host: &dyn QueueHost, now: f64, scale: f32, tx: &mut Tx) { if let Some(c) = CORE_OPS.get() { (c.arm_timers_wake)(host, now, scale, tx); } }
#[inline] pub(crate) fn release_descent(host: &mut dyn QueueHost, session: &str, serial: u32) { if let Some(c) = CORE_OPS.get() { (c.release_descent)(host, session, serial); } }
#[inline] pub(crate) fn outbox_action(host: &mut dyn SendFailedHost, id: &str, action: &str) { if let Some(c) = CORE_OPS.get() { (c.outbox_action)(host, id, action); } }
#[inline] pub(crate) fn retry_send(host: &mut dyn SendFailedHost, id: &str) { if let Some(c) = CORE_OPS.get() { (c.retry_send)(host, id); } }
#[inline] pub(crate) fn edit_failed_send(host: &mut dyn SendFailedHost, id: &str) { if let Some(c) = CORE_OPS.get() { (c.edit_failed_send)(host, id); } }

mod core_cold {
    use std::any::Any;

    use super::InboxUiCoreOps;
    use crate::queue::{self, QueueHost, edit, transfer, view};
    use crate::send_failed::{self, SendFailedHost};

    fn as_queue_host<H: QueueHost + 'static>(host: &dyn Any) -> Option<&dyn QueueHost> { host.downcast_ref::<H>().map(|s| s as &dyn QueueHost) }
    fn as_queue_host_mut<H: QueueHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn QueueHost> { host.downcast_mut::<H>().map(|s| s as &mut dyn QueueHost) }
    fn as_send_failed_host<H: SendFailedHost + 'static>(host: &dyn Any) -> Option<&dyn SendFailedHost> { host.downcast_ref::<H>().map(|s| s as &dyn SendFailedHost) }
    fn as_send_failed_host_mut<H: SendFailedHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn SendFailedHost> { host.downcast_mut::<H>().map(|s| s as &mut dyn SendFailedHost) }

    pub(super) fn build<H: QueueHost + SendFailedHost + 'static>() -> InboxUiCoreOps {
        InboxUiCoreOps {
            as_queue_host: as_queue_host::<H>,
            as_queue_host_mut: as_queue_host_mut::<H>,
            as_send_failed_host: as_send_failed_host::<H>,
            as_send_failed_host_mut: as_send_failed_host_mut::<H>,
            rows: edit::rows,
            row_label: view::row_label,
            retain_session_rows: queue::retain_session_rows,
            edit_queued: edit::edit_queued,
            reorder_queued: queue::reorder_queued,
            steer_queued: queue::steer_queued,
            undo_queued: queue::undo_queued,
            withdraw: queue::withdraw,
            arm_timers_wake: queue::arm_timers_wake,
            release_descent: transfer::release,
            outbox_action: send_failed::outbox_action,
            retry_send: send_failed::retry_send,
            edit_failed_send: send_failed::edit_failed_send,
        }
    }
}

mod cold {
    use super::InboxUiHooks;
    use crate::queue::{self, transfer, view};
    use crate::send_failed;

    pub(super) fn build<H: 'static>() -> InboxUiHooks {
        InboxUiHooks {
            panel: view::panel_any::<H>,
            dismiss_row: queue::dismiss_row_impl,
            flush_descents: transfer::flush_impl,
            launch_row_steer: view::launch_row_steer_impl,
            enqueue_target: view::enqueue_target_impl,
            enqueue_card: transfer::enqueue_card_boxed,
            flight_targets: view::flight_targets_impl,
            footer: send_failed::view::footer_any::<H>,
        }
    }
}
