//! Lazy WebAssembly code-splitting boundary (`#[rune::split("composer_undo")]`) for deferred
//! undo rollback/commit arms, archive-trail transitions, and toast offer pruning.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds execute [`super`] eagerly with zero split machinery. `FreeLimitFeature`
//! registers [`setup_waker`] and [`on_close`] before Frame 0 with no scheduled poll system; idle
//! windows allocate neither [`UNDO_SPLIT_DRIVER`] nor [`UNDO_SPLIT`] (`0` new `App` fields).
//! Callers allocate `status_toast::undoable` IDs synchronously, queue mutations FIFO in
//! [`UNDO_SPLIT`] while `composer_undo` downloads, and pop/drain one item at a time on install.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::{cell::Cell, collections::VecDeque};

use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use opencode_runtime::machines::archive_trail::{DEPTH, KEEP_SECS};
use opencode_runtime::machines::composer_undo::Deferrable;
use rune::{KeyEvent, Tracked, Tx, WakeKey, Waker, tracked::Paused};

use super::{By, Undoable};
use crate::{App, archive_trail::{Archived, TabWas}, session_menu::DeletedTab, surfaces::split::MAX_PENDING_ACTIONS};
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
};

/// Unique even ASCII `WakeKey` (`b"cmp_und0"`, LSB `0`, disjoint from all other split wake keys).
const COMPOSER_UNDO_WAKE_KEY: WakeKey = WakeKey::new(0x636d_705f_756e_6430);
const SURFACE_NAME: &str = "undo";

static UNDO_SPLIT_DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
static UNDO_SPLIT: Slot<UndoSplit> = Slot::new_untracked_mut();

thread_local! {
    static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
    static MODULE: Cell<Option<UndoModule>> = const { Cell::new(None) };
    static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
    static CLOSED: Cell<bool> = const { Cell::new(false) };
    static DISCARDING: Cell<bool> = const { Cell::new(false) };
    static REDO_ARCHIVE_AT: Cell<Option<f64>> = const { Cell::new(None) };
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BridgeState { #[default] Idle, Requested { retry: bool }, Loading, Failed { stale: bool }, Ready }

#[derive(Default)]
struct UndoSplit { pending: VecDeque<PendingUndo>, restores: VecDeque<Undoable>, restore_scheduled: bool }

struct DiscardGuard(bool);
impl Drop for DiscardGuard {
    fn drop(&mut self) { DISCARDING.set(self.0); }
}

pub(super) struct RedoAtGuard(Option<f64>);
impl Drop for RedoAtGuard {
    fn drop(&mut self) { REDO_ARCHIVE_AT.set(self.0); }
}

type PendingBatch<'a> = (Vec<&'a Archived>, f64);

enum PendingUndo {
    Offer { toast: u64, what: Box<Undoable> },
    Commit(Box<Undoable>),
    DismissOffer(u64),
    Archived { session: Archived, was: TabWas, by: By, now: f64 },
    WithdrawArchived { server: ServerKey, session: String },
    Pressed(u64),
    ArchiveStep { redo: bool, now: f64 },
    ToastClosed(u64),
}

/// `Copy` vtable of plain function pointers installed when `#[rune::split("composer_undo")]` loads.
#[derive(Clone, Copy)]
struct UndoModule {
    record_offer: fn(&mut App, u64, Undoable),
    dismiss_offer: fn(&mut App, u64),
    archived_at: fn(&mut App, Archived, TabWas, By, f64),
    withdraw_archived: fn(&mut App, &ServerKey, &str),
    pressed: fn(&mut App, u64, &mut Tx),
    key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    archive_step: fn(&mut App, bool, f64, &mut Tx),
    toast_closed: fn(&mut App, u64),
    prune_pending_deleted: fn(&mut App, &ServerKey, &[String], &dyn Fn(&DeletedTab) -> bool) -> bool,
    prune_unqueued_for_server: fn(&mut App, &ServerKey),
    prune_comments_for_server: fn(&mut App, &ServerKey),
    rekey_sections: fn(&mut App, &str, &str),
    commit_all: fn(&mut App),
    commit: fn(&mut App, Undoable),
}

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &UNDO_SPLIT_DRIVER, local: &LOCAL, wake_key: COMPOSER_UNDO_WAKE_KEY,
    load: load_boxed, poll_fn: poll, register_host: || {},
    has_request, take_requests, set_loading, set_failed,
    on_close_discard: Some(reset_on_close),
    mode: HookMode::Retryable {
        surface: SURFACE_NAME, stale_toast: StaleToast::Once,
        on_failed: Some(|s, tx, _| discard_pending(s, Some(tx))),
        on_retry_pending: None,
    },
};

#[inline(never)]
fn install_hooks(s: &mut App, tx: &mut Tx) {
    let module = UndoModule {
        record_offer: super::record_offer_impl, dismiss_offer: super::dismiss_offer_impl,
        archived_at: super::archived_at_impl, withdraw_archived: super::withdraw_archived_impl,
        pressed: super::pressed_impl, key: super::key_impl, archive_step: super::archive_step_impl,
        toast_closed: super::toast_closed_impl,
        prune_pending_deleted: super::prune_pending_deleted_impl,
        prune_unqueued_for_server: super::prune_unqueued_for_server_impl,
        prune_comments_for_server: super::prune_comments_for_server_impl,
        rekey_sections: super::rekey_sections_impl,
        commit_all: super::commit_all_impl, commit: super::commit_impl,
    };
    MODULE.set(Some(module));
    STATE.set(BridgeState::Ready);
    // Pop one item at a time so remaining queued deletes stay visible to `visit_pending_deleted_tabs`
    // if an earlier item triggers `App::save_tabs`.
    while let Some(item) = slot_mut(s).and_then(|st| st.pending.pop_front()) {
        match item {
            PendingUndo::Offer { toast, what } => (module.record_offer)(s, toast, *what),
            PendingUndo::Commit(what) => (module.commit)(s, *what),
            PendingUndo::DismissOffer(toast) => (module.dismiss_offer)(s, toast),
            PendingUndo::Archived { session, was, by, now } => (module.archived_at)(s, session, was, by, now),
            PendingUndo::WithdrawArchived { server, session } => (module.withdraw_archived)(s, &server, &session),
            PendingUndo::Pressed(toast) => (module.pressed)(s, toast, tx),
            PendingUndo::ArchiveStep { redo, now } => (module.archive_step)(s, redo, now, tx),
            PendingUndo::ToastClosed(toast) => (module.toast_closed)(s, toast),
        }
    }
    if let Some(st) = slot_mut(s) { st.pending = VecDeque::new(); }
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;
    #[rune::split("composer_undo")]
    pub(super) async fn load_composer_undo_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_composer_undo_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }
fn slot_ref(s: &App) -> Option<&UndoSplit> { s.kernel.slots.try_untracked(&UNDO_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut UndoSplit> { s.kernel.slots.try_get_mut_untracked(&UNDO_SPLIT) }
fn slot_init(s: &mut App) -> &mut UndoSplit { s.kernel.slots.get_or_default_mut_untracked(&UNDO_SPLIT) }
fn has_request() -> bool { matches!(STATE.get(), BridgeState::Requested { .. }) }
fn set_loading() {
    if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true } | BridgeState::Requested { .. }) {
        STATE.set(BridgeState::Loading);
    }
}
fn set_failed(stale: bool) {
    if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
        STATE.set(BridgeState::Failed { stale });
    }
}
fn reset_on_close() {
    if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) { STATE.set(BridgeState::Idle); }
}
fn take_requests() -> (bool, bool) {
    match STATE.get() {
        BridgeState::Requested { retry } => { STATE.set(BridgeState::Loading); (true, retry) }
        BridgeState::Idle | BridgeState::Loading | BridgeState::Failed { .. } | BridgeState::Ready => (false, false),
    }
}

fn has_toast(pending: &VecDeque<PendingUndo>, toast: u64) -> bool {
    pending.iter().any(|item| matches!(item, PendingUndo::Offer { toast: t, .. } if *t == toast))
}
fn has_pending_toast(s: &App, toast: u64) -> bool {
    slot_ref(s).is_some_and(|st| has_toast(&st.pending, toast))
}
fn tracks_toast(s: &App, toast: u64) -> bool {
    Tracked::untracked(&s.composer_ext.undos).offers(toast) || has_pending_toast(s, toast)
}
fn is_evictable(item: &PendingUndo) -> bool {
    matches!(item, PendingUndo::Offer { what, .. } if !what.deferred())
}

fn request_load() {
    if CLOSED.get() { return; }
    let next = match STATE.get() {
        BridgeState::Idle => BridgeState::Requested { retry: false },
        BridgeState::Failed { stale: false } => BridgeState::Requested { retry: true },
        BridgeState::Requested { .. } | BridgeState::Loading | BridgeState::Failed { stale: true } | BridgeState::Ready => return,
    };
    STATE.set(next);
    SPEC.wake();
}

fn enqueue(s: &mut App, item: PendingUndo) {
    if !can_accept() { return; }
    let evicted = {
        let st = slot_init(s);
        let evicted_toast = if st.pending.len() >= MAX_PENDING_ACTIONS
            && let Some(pos) = st.pending.iter().position(is_evictable)
            && let Some(PendingUndo::Offer { toast, .. }) = st.pending.remove(pos)
        {
            Some(toast)
        } else {
            None
        };
        st.pending.push_back(item);
        // Check sharing after pushing so a replacement reusing the evicted toast id is kept open.
        evicted_toast.filter(|&toast| !has_toast(&st.pending, toast))
    };
    if let Some(toast) = evicted { crate::status_toast::dismiss_id(s, toast); }
    request_load();
}

pub(super) fn enter_redo_at(at: f64) -> RedoAtGuard { RedoAtGuard(REDO_ARCHIVE_AT.replace(Some(at))) }

pub(super) fn schedule_restore(s: &mut App, what: Undoable) {
    if !what.deferred() || CLOSED.get() { return; }
    let needs_wake = {
        let st = slot_init(s);
        st.restores.push_back(what);
        !std::mem::replace(&mut st.restore_scheduled, true)
    };
    if needs_wake {
        let _paused = Paused::new();
        s.later(Box::new(drain_restores));
    }
}

fn drain_restores(s: &mut App, tx: &mut Tx) {
    if let Some(st) = slot_mut(s) { st.restore_scheduled = false; }
    if CLOSED.get() {
        if let Some(st) = slot_mut(s) { st.restores = VecDeque::new(); }
        return;
    }
    let _guard = DiscardGuard(DISCARDING.replace(true));
    while let Some(what) = slot_mut(s).and_then(|st| st.restores.pop_back()) {
        super::restore_deferred(s, what, tx);
    }
    if let Some(st) = slot_mut(s) { st.restores = VecDeque::new(); }
}

fn reject_unaccepted(s: &mut App, toast: Option<u64>, what: Undoable) {
    schedule_restore(s, what);
    if let Some(id) = toast && !DISCARDING.get() && !has_pending_toast(s, id) {
        crate::status_toast::dismiss_id(s, id);
    }
}

fn discard_pending(s: &mut App, mut restore_tx: Option<&mut Tx>) {
    let _guard = DiscardGuard(DISCARDING.replace(true));
    while let Some(item) = slot_mut(s).and_then(|st| st.pending.pop_back()) {
        match item {
            PendingUndo::Offer { toast, what } => {
                if let Some(tx) = restore_tx.as_deref_mut() && what.deferred() {
                    super::restore_deferred(s, *what, tx);
                }
                if !has_pending_toast(s, toast) { crate::status_toast::dismiss_id(s, toast); }
            }
            PendingUndo::Commit(what) => {
                if let Some(tx) = restore_tx.as_deref_mut() && what.deferred() {
                    super::restore_deferred(s, *what, tx);
                }
            }
            _ => {}
        }
    }
    if let Some(st) = slot_mut(s) {
        st.pending = VecDeque::new();
        if restore_tx.is_none() {
            st.restores = VecDeque::new();
            st.restore_scheduled = false;
        }
    }
}

fn retain_restores(s: &mut App, keep_offer: impl FnMut(&mut Undoable) -> bool) {
    if let Some(st) = slot_mut(s) && !st.restores.is_empty() {
        st.restores.retain_mut(keep_offer);
    }
}

fn retain_pending_offers(s: &mut App, mut keep_offer: impl FnMut(&mut Undoable) -> bool) {
    let mut dismissed = Vec::new();
    if let Some(st) = slot_mut(s) {
        st.pending.retain_mut(|item| {
            let (toast, what) = match item {
                PendingUndo::Offer { toast, what } => (Some(*toast), what.as_mut()),
                PendingUndo::Commit(what) => (None, what.as_mut()),
                _ => return true,
            };
            let keep = keep_offer(what);
            if !keep && let Some(id) = toast { dismissed.push(id); }
            keep
        });
        dismissed.retain(|id| !has_toast(&st.pending, *id));
    }
    for toast in dismissed { crate::status_toast::dismiss_id(s, toast); }
}

fn push_archive_batch<'a>(done: &mut Vec<PendingBatch<'a>>, open: &mut bool, session: &'a Archived, at: f64) {
    if *open && let Some(batch) = done.last_mut() {
        batch.0.retain(|s| *s != session);
        batch.0.push(session);
        batch.1 = at;
        return;
    }
    done.push((vec![session], at));
    let over = done.len().saturating_sub(DEPTH);
    done.drain(..over);
    *open = true;
}

fn pending_archive_at(pending: &VecDeque<PendingUndo>, redo: bool, now: f64) -> Option<f64> {
    if !pending.iter().any(|it| matches!(it, PendingUndo::Archived { .. } | PendingUndo::ArchiveStep { .. })) {
        return None;
    }
    let (mut done, mut undone): (Vec<PendingBatch<'_>>, Vec<PendingBatch<'_>>) = (Vec::new(), Vec::new());
    let mut open = false;
    for item in pending {
        match item {
            PendingUndo::Archived { session, by, now: at, .. } => {
                if *by != By::Redo { undone.clear(); }
                push_archive_batch(&mut done, &mut open, session, *at);
            }
            PendingUndo::WithdrawArchived { server, session } => {
                if let Some(i) = done.iter().position(|b| b.0.iter().any(|(srv, id)| srv == server && id == session)) {
                    done[i].0.retain(|(srv, id)| !(srv == server && id == session));
                    if done[i].0.is_empty() {
                        if i + 1 == done.len() { open = false; }
                        done.remove(i);
                    }
                }
            }
            PendingUndo::ArchiveStep { redo: true, now: at } => {
                if let Some((sessions, _)) = undone.pop() {
                    for session in sessions { push_archive_batch(&mut done, &mut open, session, *at); }
                }
            }
            PendingUndo::ArchiveStep { redo: false, now: at } => {
                done.retain(|b| *at - b.1 <= KEEP_SECS);
                if let Some((sessions, _)) = done.pop() {
                    undone.push((sessions, *at));
                    let over = undone.len().saturating_sub(DEPTH);
                    undone.drain(..over);
                    open = false;
                }
            }
            _ => {}
        }
    }
    if redo { undone.last().map(|b| b.1) } else { done.iter().rev().find(|b| now - b.1 <= KEEP_SECS).map(|b| b.1) }
}

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(crate) fn setup_waker(s: &mut App, waker: Waker) { CLOSED.set(false); SPEC.setup_waker(s, waker); }

/// Discards queued undo items, dismisses their toasts, and disarms split timers on window close.
pub(crate) fn on_close(s: &mut App) { CLOSED.set(true); discard_pending(s, None); SPEC.on_close(s); }

pub(super) fn can_accept() -> bool {
    !CLOSED.get()
        && !DISCARDING.get()
        && (MODULE.get().is_some() || !matches!(STATE.get(), BridgeState::Failed { stale: true }))
}
pub(super) fn record_offer(s: &mut App, toast: u64, what: Undoable) {
    if !can_accept() { reject_unaccepted(s, Some(toast), what); return; }
    if let Some(m) = MODULE.get() { (m.record_offer)(s, toast, what); return; }
    enqueue(s, PendingUndo::Offer { toast, what: Box::new(what) });
}
pub(super) fn commit(s: &mut App, what: Undoable) {
    if !can_accept() { reject_unaccepted(s, None, what); return; }
    if let Some(m) = MODULE.get() { (m.commit)(s, what); return; }
    if what.deferred() { enqueue(s, PendingUndo::Commit(Box::new(what))); }
}
pub(super) fn dismiss_offer(s: &mut App, toast: u64) {
    if let Some(m) = MODULE.get() { (m.dismiss_offer)(s, toast); return; }
    if tracks_toast(s, toast) { enqueue(s, PendingUndo::DismissOffer(toast)); }
    crate::status_toast::dismiss_id(s, toast);
}
pub(super) fn archived_at(s: &mut App, session: Archived, was: TabWas, by: By, now: f64) {
    if !can_accept() { return; }
    let now = if by == By::Redo { REDO_ARCHIVE_AT.get().unwrap_or(now) } else { now };
    if let Some(m) = MODULE.get() { (m.archived_at)(s, session, was, by, now); return; }
    enqueue(s, PendingUndo::Archived { session, was, by, now });
}
pub(super) fn withdraw_archived(s: &mut App, server: &ServerKey, session: &str) {
    if let Some(m) = MODULE.get() { (m.withdraw_archived)(s, server, session); return; }
    let has_pending = slot_ref(s).is_some_and(|st| st.pending.iter().any(|it| matches!(it, PendingUndo::Archived { .. })));
    if Tracked::untracked(&s.composer_ext.undos).trail.newest().is_some() || has_pending {
        enqueue(s, PendingUndo::WithdrawArchived { server: server.clone(), session: session.to_owned() });
    }
}
pub(super) fn pressed(s: &mut App, toast: u64, tx: &mut Tx) {
    if CLOSED.get() { return; }
    if let Some(m) = MODULE.get() { (m.pressed)(s, toast, tx); return; }
    if tracks_toast(s, toast) { enqueue(s, PendingUndo::Pressed(toast)); }
}
pub(super) fn toast_closed(s: &mut App, toast: u64) {
    if let Some(m) = MODULE.get() { (m.toast_closed)(s, toast); return; }
    if tracks_toast(s, toast) { enqueue(s, PendingUndo::ToastClosed(toast)); }
}
pub(super) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(redo) = super::undo_chord(ev) else { return false };
    if CLOSED.get() { return false; }
    if let Some(m) = MODULE.get() { return (m.key)(s, ev, tx); }
    if s.settings_open() || !s.kernel.overlays.is_empty() || crate::popup::modal_open_below_popup(s) || s.plugins.overlay.is_open() {
        return false;
    }
    let now = *s.clock;
    let trail_at = Tracked::untracked(&s.composer_ext.undos).trail.latest_at(redo, now);
    let queued_at = slot_ref(s).and_then(|st| pending_archive_at(&st.pending, redo, now));
    let archive_at = match (trail_at, queued_at) {
        (Some(a), Some(b)) => Some(if a.total_cmp(&b).is_ge() { a } else { b }),
        (a, b) => a.or(b),
    };
    let sections_at = crate::tabs::sections::undo_at(s, redo);
    let winner_archive = match (archive_at, sections_at) {
        (None, None) => return false,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (Some(a), Some(sec)) => a.total_cmp(&sec).is_gt(),
    };
    if tx.key_repeat() { return true; }
    if !winner_archive || !can_accept() {
        return sections_at.is_some() && crate::tabs::sections::run_undo(s, redo, tx);
    }
    enqueue(s, PendingUndo::ArchiveStep { redo, now });
    true
}
pub(super) fn visit_pending_offers<'a>(s: &'a App, mut f: impl FnMut(&'a Undoable)) {
    let Some(st) = slot_ref(s) else { return };
    for item in &st.pending {
        if let PendingUndo::Offer { what, .. } | PendingUndo::Commit(what) = item { f(what); }
    }
    for what in &st.restores { f(what); }
}
pub(super) fn prune_pending_deleted(
    s: &mut App, server: &ServerKey, gone: &[String], tab_matches: &dyn Fn(&DeletedTab) -> bool,
) -> bool {
    let mut removed = false;
    let is_gone = |id: &str| gone.iter().any(|g| g == id);
    retain_restores(s, |what| super::prune_deleted_entry(what, server, tab_matches, &is_gone, &mut removed));
    if let Some(m) = MODULE.get() {
        return removed | (m.prune_pending_deleted)(s, server, gone, tab_matches);
    }
    retain_pending_offers(s, |what| super::prune_deleted_entry(what, server, tab_matches, &is_gone, &mut removed));
    removed
}
pub(super) fn prune_unqueued_for_server(s: &mut App, server: &ServerKey) {
    if let Some(m) = MODULE.get() { (m.prune_unqueued_for_server)(s, server); return; }
    retain_pending_offers(s, |what| !matches!(what, Undoable::Unqueued { server: srv, .. } if crate::servers::runtime::same_peer_key(srv, server)));
}
pub(super) fn prune_comments_for_server(s: &mut App, server: &ServerKey) {
    if let Some(m) = MODULE.get() { (m.prune_comments_for_server)(s, server); return; }
    retain_pending_offers(s, |what| !matches!(what, Undoable::Comment(d) if crate::servers::runtime::same_peer_key(d.server(), server)));
}
pub(super) fn rekey_sections(s: &mut App, from: &str, to: &str) {
    if let Some(m) = MODULE.get() { (m.rekey_sections)(s, from, to); return; }
    retain_pending_offers(s, |what| {
        if let Undoable::Sections(doc) = what { doc.rekey(from, to); }
        true
    });
}
pub(super) fn commit_all(s: &mut App) {
    if let Some(m) = MODULE.get() {
        if Tracked::untracked(&s.composer_ext.undos).any_offer(Deferrable::deferred) { (m.commit_all)(s); }
        return;
    }
    discard_pending(s, None);
}
