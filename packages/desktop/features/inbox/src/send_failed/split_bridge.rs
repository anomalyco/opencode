//! Safe function-pointer bridge between `inbox` / `inbox_ui` / `inbox_rewrite` and the lazy
//! `inbox_send_failed` WebAssembly chunk (durable prompt outbox, receipt checks, and
//! `<App as SendFailedHost>` coercion).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-inbox` has no
//! `build.rs` check-cfg for split web builds. Native builds call `send_failed` and
//! `queue::restore::retire_restores` directly. Unsplit web builds install both
//! [`SendFailedCoreOps`] and the live [`SendFailedHooks`] table synchronously before Frame 0;
//! split web builds install [`SendFailedCoreOps`] synchronously from the `inbox` chunk
//! (`inbox_send_failed_core_ops`) once loaded and call [`install_for`] exclusively from the
//! `inbox_send_failed` split loader so `<App as SendFailedHost>` and outbox internals stay out of
//! `inbox.wasm` and `shared.wasm`.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;

use opencode_kit::client::Write;

use super::{SendFailedHost, Sent};

/// `Copy` vtable of `inbox`-owned helpers invoked indirectly by `inbox_send_failed`.
#[derive(Clone, Copy)]
pub struct SendFailedCoreOps {
    retire_restores: fn(&mut dyn SendFailedHost) -> bool,
}

#[derive(Clone, Copy)]
struct SendFailedHooks {
    as_host: fn(&dyn Any) -> Option<&dyn SendFailedHost>,
    as_host_mut: fn(&mut dyn Any) -> Option<&mut dyn SendFailedHost>,
    enqueue_prompt: fn(&mut dyn SendFailedHost, Sent, Write) -> bool,
    enqueue_prompt_first: fn(&mut dyn SendFailedHost, Sent, Write) -> bool,
    show_outbox: fn(&mut dyn SendFailedHost),
    steer_waiting_outbox: fn(&mut dyn SendFailedHost, &str, &str) -> bool,
    remap_first_after: fn(&mut dyn SendFailedHost, &str, &[(String, String)]),
    pump_outbox: fn(&mut dyn SendFailedHost) -> bool,
    drop_cancelled: fn(&mut dyn SendFailedHost, &str, &str) -> bool,
    admitted_send: fn(&mut dyn SendFailedHost, &str) -> bool,
    accept_send: fn(&mut dyn SendFailedHost, &str) -> bool,
    judge_sends_by_inbox: fn(&mut dyn SendFailedHost, &str, &[String]) -> bool,
    check_sends: fn(&mut dyn SendFailedHost),
    outbox_action: fn(&mut dyn SendFailedHost, &str, &str),
    retry_send: fn(&mut dyn SendFailedHost, &str),
    edit_failed_send: fn(&mut dyn SendFailedHost, &str),
}

thread_local! {
    static CORE_OPS: Cell<Option<SendFailedCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<SendFailedHooks>> = const { Cell::new(None) };
}

#[inline] pub fn has_core_ops() -> bool { CORE_OPS.get().is_some() }
#[inline] pub fn is_ready() -> bool { HOOKS.get().is_some() }

/// Builds the `inbox`-owned [`SendFailedCoreOps`] table.
///
/// Call only from the `inbox` chunk (or unsplit web startup before Frame 0).
#[inline(never)]
pub fn build_core_ops() -> SendFailedCoreOps { core_cold::build() }

/// Registers the `inbox`-owned [`SendFailedCoreOps`] table (idempotent; first install wins).
#[inline]
pub fn install_core_ops(ops: SendFailedCoreOps) {
    if CORE_OPS.get().is_none() { CORE_OPS.set(Some(ops)); }
}

/// Registers the live `inbox_send_failed` hook table for host `H` (idempotent; first install wins).
///
/// Call only from the `inbox_send_failed` chunk (or unsplit web startup before Frame 0).
#[inline(never)]
pub fn install_for<H: SendFailedHost + 'static>() {
    if HOOKS.get().is_none() { HOOKS.set(Some(cold::build::<H>())); }
}

#[inline]
pub(super) fn retire_restores(host: &mut dyn SendFailedHost) -> bool {
    match CORE_OPS.get() { Some(c) => (c.retire_restores)(host), None => false }
}

#[inline]
pub(crate) fn as_host(host: &dyn Any) -> Option<&dyn SendFailedHost> {
    match HOOKS.get() { Some(h) => (h.as_host)(host), None => None }
}

#[inline]
pub(crate) fn with_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn SendFailedHost)) {
    if let Some(h) = HOOKS.get() && let Some(sf) = (h.as_host_mut)(host) { f(sf); }
}

#[inline] pub(crate) fn enqueue_prompt(host: &mut dyn SendFailedHost, sent: Sent, write: Write) -> bool { match HOOKS.get() { Some(h) => (h.enqueue_prompt)(host, sent, write), None => false } }
#[inline] pub(crate) fn enqueue_prompt_first(host: &mut dyn SendFailedHost, sent: Sent, write: Write) -> bool { match HOOKS.get() { Some(h) => (h.enqueue_prompt_first)(host, sent, write), None => false } }
#[inline] pub(crate) fn show_outbox(host: &mut dyn SendFailedHost) { if let Some(h) = HOOKS.get() { (h.show_outbox)(host); } }
#[inline] pub(crate) fn steer_waiting_outbox(host: &mut dyn SendFailedHost, session: &str, id: &str) -> bool { match HOOKS.get() { Some(h) => (h.steer_waiting_outbox)(host, session, id), None => false } }
#[inline] pub(crate) fn remap_first_after(host: &mut dyn SendFailedHost, session: &str, moved: &[(String, String)]) { if let Some(h) = HOOKS.get() { (h.remap_first_after)(host, session, moved); } }
#[inline] pub(crate) fn pump_outbox(host: &mut dyn SendFailedHost) -> bool { match HOOKS.get() { Some(h) => (h.pump_outbox)(host), None => false } }
#[inline] pub(crate) fn drop_cancelled(host: &mut dyn SendFailedHost, session: &str, id: &str) -> bool { match HOOKS.get() { Some(h) => (h.drop_cancelled)(host, session, id), None => false } }
#[inline] pub(crate) fn admitted_send(host: &mut dyn SendFailedHost, id: &str) -> bool { match HOOKS.get() { Some(h) => (h.admitted_send)(host, id), None => false } }
#[inline] pub(crate) fn accept_send(host: &mut dyn SendFailedHost, id: &str) -> bool { match HOOKS.get() { Some(h) => (h.accept_send)(host, id), None => false } }
#[inline] pub(crate) fn judge_sends_by_inbox(host: &mut dyn SendFailedHost, session: &str, ids: &[String]) -> bool { match HOOKS.get() { Some(h) => (h.judge_sends_by_inbox)(host, session, ids), None => false } }
#[inline] pub(crate) fn check_sends(host: &mut dyn SendFailedHost) { if let Some(h) = HOOKS.get() { (h.check_sends)(host); } }
#[inline] pub(crate) fn outbox_action(host: &mut dyn SendFailedHost, id: &str, action: &str) { if let Some(h) = HOOKS.get() { (h.outbox_action)(host, id, action); } }
#[inline] pub(crate) fn retry_send(host: &mut dyn SendFailedHost, id: &str) { if let Some(h) = HOOKS.get() { (h.retry_send)(host, id); } }
#[inline] pub(crate) fn edit_failed_send(host: &mut dyn SendFailedHost, id: &str) { if let Some(h) = HOOKS.get() { (h.edit_failed_send)(host, id); } }

mod core_cold {
    use super::SendFailedCoreOps;

    pub(super) fn build() -> SendFailedCoreOps {
        SendFailedCoreOps { retire_restores: crate::queue::restore::retire_restores }
    }
}

mod cold {
    use std::any::Any;

    use super::SendFailedHooks;
    use crate::send_failed::{self, SendFailedHost};

    fn as_host<H: SendFailedHost + 'static>(host: &dyn Any) -> Option<&dyn SendFailedHost> { host.downcast_ref::<H>().map(|s| s as &dyn SendFailedHost) }
    fn as_host_mut<H: SendFailedHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn SendFailedHost> { host.downcast_mut::<H>().map(|s| s as &mut dyn SendFailedHost) }

    pub(super) fn build<H: SendFailedHost + 'static>() -> SendFailedHooks {
        SendFailedHooks {
            as_host: as_host::<H>,
            as_host_mut: as_host_mut::<H>,
            enqueue_prompt: send_failed::enqueue_prompt,
            enqueue_prompt_first: send_failed::enqueue_prompt_first,
            show_outbox: send_failed::show_outbox,
            steer_waiting_outbox: send_failed::steer_waiting_outbox,
            remap_first_after: send_failed::remap_first_after,
            pump_outbox: send_failed::pump_outbox,
            drop_cancelled: send_failed::drop_cancelled,
            admitted_send: send_failed::admitted_send,
            accept_send: send_failed::accept_send,
            judge_sends_by_inbox: send_failed::judge_sends_by_inbox,
            check_sends: send_failed::check_sends,
            outbox_action: send_failed::outbox_action,
            retry_send: send_failed::retry_send,
            edit_failed_send: send_failed::edit_failed_send,
        }
    }
}
