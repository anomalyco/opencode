//! Safe function-pointer hook table, load-state tracking, and pending-intent buffer for the lazy
//! `inbox_rewrite` WebAssembly chunk (queue edit load/confirm, reorder, queue-first activation,
//! unwithdraw, rewrite execution, and rewrite/restore reply handling).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-inbox` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `edit::{rows, base_rows, editing}`, `restore::retire_restores`, normal queue display, steer,
//! cancel, and durable `send_failed` stay eager in `inbox`. `opencode-desktop` calls
//! [`install_core_hooks`] before [`install`] synchronously prior to Frame 0 on unsplit web builds,
//! and calls [`install_core_hooks`] inside `inbox`'s `build_module` plus [`install`] exclusively
//! from its `inbox_rewrite` split loader on split builds.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use opencode_kit::model::Delivery;
use rune::machine::Attempt;
pub use super::core_ops::wasm::{CoreQueueHooks, install_core_hooks};
use super::{QueueHost, edit::ConfirmedEdit, machine::{Effect, Operation, Queue}, restore::Removed, run::{QueueJob, QueueReply}};

const MAX_PENDING_FIRST: usize = 32;
const MAX_PENDING_UNWITHDRAW: usize = 64;

/// Load lifecycle mirrored from `opencode-desktop`'s `inbox_rewrite` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState { #[default] Idle, Loading, Ready, Failed { stale: bool } }

/// Deferred queue-first request preserved while `inbox_rewrite` downloads.
pub struct PendingFirst { pub origin_id: u64, pub session: String, pub id: String, pub after: Vec<String>, pub force: bool, pub was_queued: bool }

/// Accepted busy-session undo-removal entry kept in FIFO order independently of `PendingAction`
/// because clicking Undo already consumed its toast offer (`composer_undo`).
pub struct PendingUnwithdraw { pub origin_id: u64, pub session: String, pub removed: Removed }

/// Latest replaceable interactive queue rewrite action while `inbox_rewrite` downloads.
pub enum PendingAction {
    Edit { origin_id: u64, session: String, id: String },
    Reorder { origin_id: u64, session: String, revision: u64, expected_order: Vec<String>, ids: Vec<String> },
}

impl PendingAction {
    pub fn origin_id(&self) -> u64 {
        match self { Self::Edit { origin_id, .. } | Self::Reorder { origin_id, .. } => *origin_id }
    }
    pub fn session(&self) -> &str {
        match self { Self::Edit { session, .. } | Self::Reorder { session, .. } => session.as_str() }
    }
}

/// Buffered pending work drained once `inbox_rewrite` finishes loading.
pub struct PendingQueue { pub first: Vec<PendingFirst>, pub unwithdraw: Vec<PendingUnwithdraw>, pub action: Option<PendingAction> }

impl PendingQueue {
    const fn new() -> Self { Self { first: Vec::new(), unwithdraw: Vec::new(), action: None } }
    pub fn is_empty(&self) -> bool { self.first.is_empty() && self.unwithdraw.is_empty() && self.action.is_none() }
}

type CaptureOriginFn = fn(&mut dyn Any, &str, bool) -> u64;
type MatchesServerFn = fn(&mut dyn Any, u64) -> bool;
type DropOriginFn = fn(u64);

#[derive(Clone, Copy)]
struct RewriteHooks {
    edit_queued: fn(&mut dyn QueueHost, &str, &str) -> bool,
    confirm_edit: fn(&mut dyn QueueHost, bool) -> ConfirmedEdit,
    reorder_queued: fn(&mut dyn QueueHost, &str, Vec<String>),
    first_queued: fn(&mut dyn QueueHost, &str, &str, Vec<String>, bool),
    unwithdraw: fn(&mut dyn QueueHost, &str, Removed),
    run_rewrite: fn(&mut dyn QueueHost, &str, Attempt, Operation),
    apply_reply: fn(&mut dyn QueueHost, QueueReply),
}

thread_local! {
    static HOOKS: Cell<Option<RewriteHooks>> = const { Cell::new(None) };
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_CAPTURE: Cell<Option<CaptureOriginFn>> = const { Cell::new(None) };
    static HOST_MATCHES: Cell<Option<MatchesServerFn>> = const { Cell::new(None) };
    static HOST_DROP: Cell<Option<DropOriginFn>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<PendingQueue> = const { RefCell::new(PendingQueue::new()) };
}

fn wake_host() { if let Some(wake) = HOST_WAKE.get() { wake(); } }
fn is_stale() -> bool { matches!(LOAD_STATE.get(), LoadState::Failed { stale: true }) }
fn drop_origin(origin_id: u64) { if origin_id != 0 && let Some(f) = HOST_DROP.get() { f(origin_id); } }
fn toast_reverted(host: &mut dyn QueueHost) { host.toast_say(opencode_i18n::t!("session.queue.reverted").into(), String::new()); }

fn restore_to_composer(host: &mut dyn QueueHost, session: &str, removed: Removed, title: &str, desc: &str) {
    let _rest = super::edit::apply_draft_effect(host, session, Effect::Merge { text: removed.text, pills: Vec::new(), files: removed.files, paths: removed.paths, quotes: removed.comments });
    host.toast_say(title.into(), desc.into());
}

fn capture_origin(host: &mut dyn QueueHost, session: &str, fg: bool) -> u64 {
    let (Some(f), Some(any)) = (HOST_CAPTURE.get(), host.host_any_mut()) else { return 0 }; f(any, session, fg)
}
fn matches_server(host: &mut dyn QueueHost, id: u64) -> bool {
    let (Some(f), Some(any)) = (HOST_MATCHES.get(), host.host_any_mut()) else { return true }; f(any, id)
}

/// Registers host callbacks used to wake the split loader and track opaque origin tokens.
pub fn register_host(wake: fn(), capture: CaptureOriginFn, matches: MatchesServerFn, drop_fn: DropOriginFn) {
    HOST_WAKE.set(Some(wake)); HOST_CAPTURE.set(Some(capture)); HOST_MATCHES.set(Some(matches)); HOST_DROP.set(Some(drop_fn));
}

/// Updates the mirrored loader phase, preserving terminal `Ready` and stale-build states.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next || cur == LoadState::Ready || (matches!(cur, LoadState::Failed { stale: true }) && next != LoadState::Ready) { return; }
    LOAD_STATE.set(next);
}

#[inline]
pub fn load_state() -> LoadState { LOAD_STATE.get() }
#[inline]
pub fn is_ready() -> bool { HOOKS.get().is_some() }
#[inline]
pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
#[inline]
pub fn has_pending() -> bool { PENDING.with(|cell| !cell.borrow().is_empty()) }
#[inline]
pub fn has_pending_first() -> bool { PENDING.with(|cell| !cell.borrow().first.is_empty()) }
#[inline]
pub fn take_driver_reset() -> bool { NEEDS_DRIVER_RESET.replace(false) }

#[inline]
pub fn needs_poll() -> bool {
    has_pending() || has_request() || NEEDS_DRIVER_RESET.get() || matches!(LOAD_STATE.get(), LoadState::Loading | LoadState::Failed { stale: false })
}

pub fn take_requests() -> (bool, bool) { let load = LOAD_REQ.replace(false); let retry = RETRY_REQ.replace(false); (load, retry) }

pub fn take_pending() -> PendingQueue { PENDING.with(|c| std::mem::replace(&mut *c.borrow_mut(), PendingQueue::new())) }

/// Drains matching buffered `unwithdraw` entries in FIFO order without dropping their origin
/// tokens so the host can restore them into each session's composer or parked draft.
pub fn take_unwithdraws_if(mut take: impl FnMut(&PendingUnwithdraw) -> bool) -> Vec<PendingUnwithdraw> {
    PENDING.with(|c| c.borrow_mut().unwithdraw.extract_if(.., |u| take(u)).collect())
}

fn clear_requests_if_idle() {
    let cleared_load = LOAD_REQ.replace(false);
    let cleared_retry = RETRY_REQ.replace(false);
    let cleared_req = cleared_load || cleared_retry;
    let cur = LOAD_STATE.get();
    if matches!(cur, LoadState::Loading | LoadState::Failed { stale: false }) || (cleared_req && cur == LoadState::Idle) {
        LOAD_STATE.set(LoadState::Idle);
        NEEDS_DRIVER_RESET.set(true);
    }
}

fn drop_matching_pending(
    mut keep_first: impl FnMut(&PendingFirst) -> bool,
    mut keep_unwithdraw: impl FnMut(&PendingUnwithdraw) -> bool,
    mut keep_action: impl FnMut(&PendingAction) -> bool,
    wake_on_reset: bool,
) -> bool {
    let (dropped, became_empty) = PENDING.with(|cell| {
        let mut q = cell.borrow_mut();
        let mut ids = Vec::new();
        q.first.retain(|f| if keep_first(f) { true } else { ids.push(f.origin_id); false });
        q.unwithdraw.retain(|u| if keep_unwithdraw(u) { true } else { ids.push(u.origin_id); false });
        if q.action.as_ref().is_some_and(|a| !keep_action(a)) && let Some(prev) = q.action.take() { ids.push(prev.origin_id()); }
        (ids, q.is_empty())
    });
    let changed = !dropped.is_empty();
    for id in dropped { drop_origin(id); }
    if changed && became_empty {
        clear_requests_if_idle();
        if wake_on_reset && NEEDS_DRIVER_RESET.get() { wake_host(); }
    }
    changed
}

/// Filters buffered entries, dropping evicted origins after releasing `PENDING` and arming a driver
/// reset when no pending work remains.
pub fn retain_pending(kf: impl FnMut(&PendingFirst) -> bool, ku: impl FnMut(&PendingUnwithdraw) -> bool, ka: impl FnMut(&PendingAction) -> bool) -> bool {
    drop_matching_pending(kf, ku, ka, false)
}

/// Drops all buffered entries and resets non-terminal loader state (preserving `Ready` and stale).
pub fn cancel_all_pending() {
    let _changed = drop_matching_pending(|_| false, |_| false, |_| false, false);
    clear_requests_if_idle();
}

/// Clears pending state when the host window closes before the chunk settles.
pub fn reset_on_close() { cancel_all_pending(); }

/// Installs the live `RewriteHooks` table (idempotent).
#[inline(never)]
pub fn install() {
    if HOOKS.get().is_none() { HOOKS.set(Some(cold::build())); }
    LOAD_REQ.set(false); RETRY_REQ.set(false); NEEDS_DRIVER_RESET.set(false); set_state(LoadState::Ready);
}

/// Replays a buffered queue-first entry via installed hooks without unsizing `QueueHost` in `inbox_rewrite`.
pub fn replay_first(host: &mut dyn Any, session: &str, id: &str, after: Vec<String>, force: bool) -> Result<(), Vec<String>> {
    let Some(hooks) = HOOKS.get() else { return Err(after) };
    let Some(h) = super::core_ops::wasm::as_host_mut(host) else { return Err(after) };
    (hooks.first_queued)(h, session, id, after, force);
    Ok(())
}

/// Replays a buffered unwithdraw entry via installed hooks without unsizing `QueueHost` in `inbox_rewrite`.
pub fn replay_unwithdraw(host: &mut dyn Any, session: &str, removed: Removed) -> Result<(), Removed> {
    let Some(hooks) = HOOKS.get() else { return Err(removed) };
    let Some(h) = super::core_ops::wasm::as_host_mut(host) else { return Err(removed) };
    (hooks.unwithdraw)(h, session, removed);
    Ok(())
}

/// Replays a buffered queue edit via installed hooks without unsizing `QueueHost` in `inbox_rewrite`.
pub fn replay_edit(host: &mut dyn Any, session: &str, id: &str) -> Option<bool> {
    let hooks = HOOKS.get()?;
    let h = super::core_ops::wasm::as_host_mut(host)?;
    Some((hooks.edit_queued)(h, session, id))
}

/// Replays a buffered queue reorder via installed hooks without unsizing `QueueHost` in `inbox_rewrite`.
pub fn replay_reorder(host: &mut dyn Any, session: &str, ids: Vec<String>) -> Result<(), Vec<String>> {
    let Some(hooks) = HOOKS.get() else { return Err(ids) };
    let Some(h) = super::core_ops::wasm::as_host_mut(host) else { return Err(ids) };
    (hooks.reorder_queued)(h, session, ids);
    Ok(())
}

fn request_load_or_retry() {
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

fn set_pending_action(action: PendingAction) {
    let replaced = PENDING.with(|cell| cell.borrow_mut().action.replace(action).map(|a| a.origin_id()));
    if let Some(old_id) = replaced { drop_origin(old_id); }
}

fn push_pending_first(entry: PendingFirst) {
    let evicted = PENDING.with(|cell| {
        let mut q = cell.borrow_mut();
        let old = (q.first.len() >= MAX_PENDING_FIRST).then(|| q.first.remove(0).origin_id);
        q.first.push(entry);
        old
    });
    if let Some(old_id) = evicted { drop_origin(old_id); }
}

pub(super) fn cancel_for_session(host: &mut dyn QueueHost, session: &str, item_id: Option<&str>) {
    if is_ready() || !has_pending() { return; }
    let (act_oid, first_oids) = PENDING.with(|cell| {
        let q = cell.borrow();
        let act = q.action.as_ref().filter(|a| a.session() == session).map(PendingAction::origin_id);
        let first: Vec<u64> = item_id
            .map(|t| q.first.iter().filter(|f| f.session.as_str() == session && f.id.as_str() == t).map(|f| f.origin_id).collect())
            .unwrap_or_default();
        (act, first)
    });
    let drop_act = act_oid.filter(|&oid| matches_server(host, oid));
    let drop_first: Vec<u64> = first_oids.into_iter().filter(|&oid| matches_server(host, oid)).collect();
    if drop_act.is_none() && drop_first.is_empty() { return; }
    let _changed = drop_matching_pending(|f| !drop_first.contains(&f.origin_id), |_| true, |a| drop_act != Some(a.origin_id()), true);
}

pub(super) fn cancel_pending_edit(host: &mut dyn QueueHost, session: &str) -> bool {
    let candidate = PENDING.with(|cell| match cell.borrow().action.as_ref() {
        Some(PendingAction::Edit { origin_id, session: s, .. }) if s.as_str() == session => Some(*origin_id),
        _ => None,
    });
    let Some(oid) = candidate.filter(|&id| matches_server(host, id)) else { return false };
    drop_matching_pending(|_| true, |_| true, |a| !matches!(a, PendingAction::Edit { origin_id, .. } if *origin_id == oid), true)
}

pub(super) fn has_pending_edit(session: &str, id: &str) -> bool {
    PENDING.with(|cell| matches!(cell.borrow().action.as_ref(), Some(PendingAction::Edit { session: s, id: i, .. }) if s.as_str() == session && i.as_str() == id))
}

pub(super) fn edit_queued(host: &mut dyn QueueHost, session: &str, id: &str) -> bool {
    if let Some(hooks) = HOOKS.get() { return (hooks.edit_queued)(host, session, id); }
    let queue = host.queue_ops().get(session);
    if queue.is_some_and(|q| q.acting(id)) { return false; }
    let busy = queue.is_some_and(Queue::busy);
    if host.has_pending_draft_blobs(session) {
        host.toast_say(opencode_i18n::t!("rune.send.loadingAttachments.title").into(), opencode_i18n::t!("rune.send.loadingAttachments.description").into());
        return false;
    }
    if !host.inboxes().get(session).is_some_and(|i| i.queued().any(|i| i.id == id)) { return false; }
    if !busy && host.has_staged_revert(session) { toast_reverted(host); return false; }
    if is_stale() { return false; }
    let origin_id = capture_origin(host, session, true);
    set_pending_action(PendingAction::Edit { origin_id, session: session.to_owned(), id: id.to_owned() });
    request_load_or_retry();
    false
}

/// Reachable with an active edit only after `edit_queued` installed hooks; returns `None` pre-load.
pub(super) fn confirm_edit(host: &mut dyn QueueHost, alternate: bool) -> ConfirmedEdit {
    if let Some(hooks) = HOOKS.get() { return (hooks.confirm_edit)(host, alternate); }
    ConfirmedEdit::None
}

pub(super) fn reorder_queued(host: &mut dyn QueueHost, session: &str, ids: Vec<String>) {
    if let Some(hooks) = HOOKS.get() { (hooks.reorder_queued)(host, session, ids); return; }
    if host.queue_ops().get(session).is_some_and(Queue::busy) { return; }
    if host.has_staged_revert(session) { toast_reverted(host); return; }
    if ids.is_empty() || is_stale() { return; }
    let Some((revision, expected_order)) = host.inboxes().get(session).map(|ib| (ib.revision(), ib.queued().map(|i| i.id.clone()).collect::<Vec<_>>())) else { return };
    if expected_order.is_empty() { return; }
    let origin_id = capture_origin(host, session, true);
    set_pending_action(PendingAction::Reorder { origin_id, session: session.to_owned(), revision, expected_order, ids });
    request_load_or_retry();
}

pub(super) fn first_queued(host: &mut dyn QueueHost, session: &str, id: &str, after: Vec<String>, force: bool) {
    if let Some(hooks) = HOOKS.get() { (hooks.first_queued)(host, session, id, after, force); return; }
    if host.has_staged_revert(session) { toast_reverted(host); return; }
    let existing = host.inboxes().get(session).and_then(|ib| ib.items.iter().find(|i| i.id == id));
    if existing.is_some_and(|i| i.delivery != Delivery::Queue) { return; }
    let was_queued = existing.is_some();
    if !force {
        let current = super::edit::rows(host, session);
        let Some(pos) = current.iter().position(|r| r.id == id) else { return };
        let target = current.iter().filter(|r| r.id != id).enumerate().fold(0, |at, (k, r)| if after.iter().any(|a| a == &r.id) { k + 1 } else { at });
        if pos == target { return; }
    }
    if is_stale() { return; }
    let origin_id = capture_origin(host, session, false);
    push_pending_first(PendingFirst { origin_id, session: session.to_owned(), id: id.to_owned(), after, force, was_queued });
    request_load_or_retry();
}

pub(super) fn unwithdraw(host: &mut dyn QueueHost, session: &str, removed: Removed) {
    if let Some(hooks) = HOOKS.get() { (hooks.unwithdraw)(host, session, removed); return; }
    if !host.queue_can_wait(session) { return restore_to_composer(host, session, removed, opencode_i18n::t!("rune.queue.restoredToComposer"), ""); }
    if !host.is_fixture() && !host.can_write() { return restore_to_composer(host, session, removed, opencode_i18n::t!("rune.queue.restoreFailed"), opencode_i18n::t!("rune.send.disconnected")); }
    if is_stale() || PENDING.with(|c| c.borrow().unwithdraw.len() >= MAX_PENDING_UNWITHDRAW) { return restore_to_composer(host, session, removed, opencode_i18n::t!("rune.queue.restoreFailed"), ""); }
    let origin_id = capture_origin(host, session, false);
    PENDING.with(|c| c.borrow_mut().unwithdraw.push(PendingUnwithdraw { origin_id, session: session.to_owned(), removed }));
    request_load_or_retry();
}

pub(super) fn run_rewrite(host: &mut dyn QueueHost, session: &str, attempt: Attempt, operation: Operation) {
    if let Some(hooks) = HOOKS.get() { (hooks.run_rewrite)(host, session, attempt, operation); return; }
    let now = host.clock();
    host.spawn_queue_job(QueueJob::DeferFailed { session: session.to_owned(), attempt, now });
}

pub(super) fn apply_reply(host: &mut dyn QueueHost, reply: QueueReply) {
    if let Some(hooks) = HOOKS.get() { (hooks.apply_reply)(host, reply); }
}

mod cold {
    use super::RewriteHooks;
    use super::super::edit::{confirm_edit_impl, edit_queued_impl};
    use super::super::restore::unwithdraw_impl;
    use super::super::run::{apply_rewrite_reply_impl, run_rewrite_impl};
    use super::super::{first_queued_impl, reorder_queued_impl};
    pub(super) fn build() -> RewriteHooks {
        RewriteHooks {
            edit_queued: edit_queued_impl, confirm_edit: confirm_edit_impl, reorder_queued: reorder_queued_impl,
            first_queued: first_queued_impl, unwithdraw: unwithdraw_impl, run_rewrite: run_rewrite_impl, apply_reply: apply_rewrite_reply_impl,
        }
    }
}
