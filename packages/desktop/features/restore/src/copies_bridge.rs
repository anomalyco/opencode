//! Safe function-pointer bridge, `restore_snapshots`-owned `CopiesCoreOps` vtable, load-state
//! tracking, and bounded FIFO pending-work buffer for the lazy `restore_copies` WebAssembly chunk
//! (`copies.rs` offline transcript cache and `undo.rs` 10 s debounced draft undo persistence).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-restore` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely via
//! `copies_ops` / `undo_ops` aliases in `crate`. Unsplit web builds call [`install_core_for`] and
//! [`install_for`] synchronously before Frame 0; split web builds call [`install_core_for`] inside
//! `restore_snapshots` (keeping `<App as RestoreHost>`, `preview::{payload_sig, stamp}`, and
//! `opencode_kit::model::preview` encode/decode helpers out of `shared.wasm`) and [`install_for`]
//! exclusively from the `restore_copies` split loader with `H: 'static` only.

#![forbid(unsafe_code)]

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::Arc;

use opencode_kit::model::Message;
use opencode_kit::servers::{ServerKey, TabKey};
use opencode_storage::Lookup;
use rune::{TextEdit, Tx};

use crate::state::Digest;
use crate::wake::{RESTORE_UNDO_WAKE_KEY, arm_cell, cancel_cell};
use crate::{Restore, RestoreHost, RestoreRoute};

/// Re-exported suffix message limit kept by offline `rune.copy` rows (`copies::MESSAGES`).
pub(crate) const MESSAGES: usize = crate::copies::MESSAGES;
/// Maximum queued `copies`/`undo` entries retained while `restore_copies` loads.
const MAX_PENDING_WORK: usize = 128;
/// Trailing quiet delay matching `undo::SETTLE` so typing `< 10 s` stays unloaded.
const UNDO_SETTLE_SECS: f64 = 10.0;
/// Base transient-failure retry cooldown (seconds); doubles up to [`RETRY_MAX_SECS`].
const RETRY_BASE_SECS: f64 = 15.0;
/// Maximum transient-failure retry cooldown (seconds).
const RETRY_MAX_SECS: f64 = 60.0;
/// Maximum cooldown-gated retry attempts before requiring a different session/tab trigger.
const MAX_RETRY_ATTEMPTS: u32 = 4;

const TRIG_ASK_COPY: u8 = 1;
const TRIG_COPY_DUE: u8 = 2;
const TRIG_UNDO: u8 = 3;

/// Load lifecycle mirrored from `opencode-desktop`'s `restore_copies` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

/// Bounded FIFO work queued while the lazy `restore_copies` WebAssembly chunk is unloaded.
pub enum PendingCopiesWork {
    AskCopy { window: String, server: ServerKey, id: String },
    CopyDue { window: String, server: ServerKey, id: String },
    ArmUndoSettle { window: String, tab_encoded: String },
    PollUndo { window: String, tab_encoded: String },
    ForgetUndo { window: String, tab: TabKey, tab_encoded: String },
}

type FlushDueFn = fn(&mut dyn RestoreHost, Option<&(ServerKey, String)>, bool, Option<(&ServerKey, &str)>);
type ArmUndoFn = fn(&Restore, &str, &ServerKey, &TextEdit, u64, f64, &mut Tx);

#[derive(Clone, Copy)]
struct CopiesCoreOps {
    host_type: TypeId,
    as_restore_host_mut: fn(&mut dyn Any) -> Option<&mut dyn RestoreHost>,
    payload_sig: fn(&str, &[u8]) -> (usize, u64),
    stamp: fn(&[Message], Option<u64>) -> u64,
    draft_tab_key: fn(&dyn RestoreHost, &str) -> TabKey,
    digest_str: fn(&str) -> Digest,
    undo_document: fn(&str, &TabKey) -> String,
    encode_copy_bytes: fn(&[Message], usize) -> Vec<u8>,
    decode_preview: fn(&[u8]) -> Option<Vec<Message>>,
}

#[derive(Clone, Copy)]
struct CopiesUndoHooks {
    ask_copy: fn(&mut dyn RestoreHost, &ServerKey, &str),
    poll_copies: fn(&mut dyn RestoreHost, &mut Tx) -> bool,
    copy_due: fn(&dyn RestoreHost, &ServerKey, &str, u64, bool) -> bool,
    encode: fn(&[Message]) -> Vec<u8>,
    queue_encode: fn(&mut dyn RestoreHost, ServerKey, String, u64, Arc<[Message]>),
    flush_encoded: fn(&mut dyn RestoreHost, bool),
    flush_deferred_session: fn(&mut dyn RestoreHost, &ServerKey, &str),
    flush_due_deferred: FlushDueFn,
    store_or_defer: fn(&mut dyn RestoreHost, &ServerKey, &str, u64, Vec<u8>, bool),
    poll_undo: fn(&mut dyn RestoreHost, f64, &mut Tx),
    flush_undo: fn(&mut dyn RestoreHost),
    arm_undo_settle: ArmUndoFn,
    forget_undo: fn(&mut dyn RestoreHost, &TabKey),
}

struct UnloadedUndoSettle {
    window: String,
    key: String,
    tab_encoded: String,
    version: u64,
    since: f64,
}

struct EmptyUndoKey {
    window: String,
    key: String,
    tab_encoded: String,
}

thread_local! {
    static CORE_OPS: Cell<Option<CopiesCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<CopiesUndoHooks>> = const { Cell::new(None) };
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static CLOSED: Cell<bool> = const { Cell::new(false) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_AFTER: Cell<Option<f64>> = const { Cell::new(None) };
    static RETRY_ATTEMPTS: Cell<u32> = const { Cell::new(0) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static PENDING: RefCell<VecDeque<PendingCopiesWork>> = const { RefCell::new(VecDeque::new()) };
    static UNLOADED_UNDO: RefCell<Option<UnloadedUndoSettle>> = const { RefCell::new(None) };
    static LAST_EMPTY_UNDO: RefCell<Option<EmptyUndoKey>> = const { RefCell::new(None) };
    static LAST_TRIGGER: RefCell<Option<(u8, String)>> = const { RefCell::new(None) };
}

mod core_cold {
    use std::any::{Any, TypeId};
    use opencode_kit::model::{Message, preview};
    use super::CopiesCoreOps;
    use crate::RestoreHost;

    fn as_mut<H: RestoreHost + 'static>(any: &mut dyn Any) -> Option<&mut dyn RestoreHost> {
        any.downcast_mut::<H>().map(|h| h as &mut dyn RestoreHost)
    }

    fn encode_copy_bytes(messages: &[Message], max_bytes: usize) -> Vec<u8> {
        preview::encode_suffix_raw_within(messages, max_bytes).finish_raw_or_compress_within(max_bytes)
    }

    #[inline(never)]
    pub(super) fn build<H: RestoreHost + 'static>() -> CopiesCoreOps {
        CopiesCoreOps {
            host_type: TypeId::of::<H>(),
            as_restore_host_mut: as_mut::<H>,
            payload_sig: crate::preview::payload_sig,
            stamp: crate::preview::stamp,
            draft_tab_key: crate::draft_tab_key,
            digest_str: crate::state::digest_str,
            undo_document: crate::undo::undo_document,
            encode_copy_bytes,
            decode_preview: preview::decode,
        }
    }
}

mod cold {
    use super::CopiesUndoHooks;

    #[inline(never)]
    pub(super) fn build() -> CopiesUndoHooks {
        CopiesUndoHooks {
            ask_copy: crate::copies::ask_copy,
            poll_copies: crate::copies::poll_copies,
            copy_due: crate::copies::copy_due,
            encode: crate::copies::encode,
            queue_encode: crate::copies::queue_encode,
            flush_encoded: crate::copies::flush_encoded,
            flush_deferred_session: crate::copies::flush_deferred_session,
            flush_due_deferred: crate::copies::flush_due_deferred,
            store_or_defer: crate::copies::store_or_defer,
            poll_undo: crate::undo::poll_undo,
            flush_undo: crate::undo::flush_undo,
            arm_undo_settle: crate::undo::arm_undo_settle,
            forget_undo: crate::undo::forget_undo,
        }
    }
}

/// Installs the `restore_snapshots`-owned `CopiesCoreOps` table (idempotent; first install wins).
///
/// Call only from `restore_snapshots` (or unsplit web startup before Frame 0).
#[inline(never)]
pub fn install_core_for<H: RestoreHost + 'static>() {
    if CORE_OPS.get().is_none() { CORE_OPS.set(Some(core_cold::build::<H>())); }
}

/// Installs the live `restore_copies` hook table once matching `CopiesCoreOps` is registered.
///
/// Binds `H: 'static` only so `<App as RestoreHost>` stays strictly inside `restore_snapshots`.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_some() { return; }
    if CORE_OPS.get().is_some_and(|c| c.host_type == TypeId::of::<H>()) {
        HOOKS.set(Some(cold::build()));
        LOAD_STATE.set(LoadState::Ready);
        LOAD_REQ.set(false);
    }
}

#[inline] pub fn has_core_ops() -> bool { CORE_OPS.get().is_some() }
#[inline] pub fn is_ready() -> bool { HOOKS.get().is_some() }
#[inline] pub fn has_request() -> bool { LOAD_REQ.get() }
#[inline] pub fn take_request() -> bool { LOAD_REQ.replace(false) }
#[inline] pub fn register_host(wake: fn()) { HOST_WAKE.set(Some(wake)); }
#[inline] pub fn clear_preview_poll_stamp(r: &Restore) { r.preview_poll_stamp.set(None); }

#[inline]
pub fn needs_poll() -> bool {
    !CLOSED.get() && !is_ready() && (LOAD_REQ.get() || LOAD_STATE.get() == LoadState::Loading)
}

#[inline]
pub fn mark_open() {
    if !is_ready() && !is_stale() { CLOSED.set(false); }
}

pub fn set_state(state: LoadState) {
    LOAD_STATE.set(state);
    if state != LoadState::Ready { return; }
    LOAD_REQ.set(false);
    RETRY_AFTER.set(None);
    RETRY_ATTEMPTS.set(0);
    UNLOADED_UNDO.with(|c| *c.borrow_mut() = None);
    LAST_EMPTY_UNDO.with(|c| *c.borrow_mut() = None);
    LAST_TRIGGER.with(|c| *c.borrow_mut() = None);
}

pub fn set_failed(stale: bool, now: f64) {
    LOAD_STATE.set(LoadState::Failed { stale });
    LOAD_REQ.set(false);
    PENDING.with(|c| c.borrow_mut().clear());
    if stale {
        RETRY_AFTER.set(None);
        RETRY_ATTEMPTS.set(0);
        UNLOADED_UNDO.with(|c| *c.borrow_mut() = None);
        LAST_EMPTY_UNDO.with(|c| *c.borrow_mut() = None);
        LAST_TRIGGER.with(|c| *c.borrow_mut() = None);
        return;
    }
    let attempt = RETRY_ATTEMPTS.get();
    let delay = (RETRY_BASE_SECS * f64::from(1u32 << attempt.min(2))).min(RETRY_MAX_SECS);
    RETRY_AFTER.set(now.is_finite().then_some(now + delay).filter(|d| d.is_finite()));
    RETRY_ATTEMPTS.set(attempt.saturating_add(1).min(MAX_RETRY_ATTEMPTS));
}

pub fn reset_on_close() {
    CLOSED.set(true);
    LOAD_REQ.set(false);
    PENDING.with(|c| c.borrow_mut().clear());
    UNLOADED_UNDO.with(|c| *c.borrow_mut() = None);
    LAST_EMPTY_UNDO.with(|c| *c.borrow_mut() = None);
    HOST_WAKE.set(None);
    if LOAD_STATE.get() == LoadState::Loading { LOAD_STATE.set(LoadState::Idle); }
}

/// Drains all queued pending work outside any caller callback so replay never holds `PENDING`.
pub fn take_pending() -> VecDeque<PendingCopiesWork> {
    PENDING.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

pub fn shown_tab_matches(r: &Restore, server: &ServerKey, tab_encoded: &str) -> bool {
    r.shown.as_deref().is_some_and(|key| shown_tab_encoded(r, key, server) == tab_encoded)
}

#[inline] fn is_stale() -> bool { matches!(LOAD_STATE.get(), LoadState::Failed { stale: true }) }
#[inline] fn wake_host() { if let Some(wake) = HOST_WAKE.get() { wake(); } }

fn shown_tab_encoded(r: &Restore, key: &str, server: &ServerKey) -> String {
    if key.starts_with("draft_") { return TabKey::draft(key).encode(); }
    TabKey::session(r.shown_server().cloned().unwrap_or_else(|| server.clone()), key).encode()
}

fn clear_unloaded_undo_for(window: &str) {
    UNLOADED_UNDO.with(|c| {
        let mut slot = c.borrow_mut();
        if slot.as_ref().is_some_and(|u| u.window == window) { *slot = None; }
    });
}

fn retry_blocked(now: f64, kind: u8, key: &str) -> bool {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) { return false; }
    if RETRY_AFTER.get().is_some_and(|d| now.is_finite() && now < d) { return true; }
    RETRY_ATTEMPTS.get() >= MAX_RETRY_ATTEMPTS
        && LAST_TRIGGER.with(|c| c.borrow().as_ref().is_some_and(|(k, v)| *k == kind && v == key))
}

fn record_retry_trigger(kind: u8, key: &str) {
    LAST_TRIGGER.with(|c| {
        let mut slot = c.borrow_mut();
        if slot.as_ref().is_some_and(|(k, v)| *k == kind && v == key) { return; }
        if RETRY_ATTEMPTS.get() >= MAX_RETRY_ATTEMPTS { RETRY_ATTEMPTS.set(0); }
        *slot = Some((kind, key.to_owned()));
    });
}

fn last_forget_index(q: &VecDeque<PendingCopiesWork>, window: &str, tab: &str) -> Option<usize> {
    q.iter().rposition(|e| matches!(e, PendingCopiesWork::ForgetUndo { window: w, tab_encoded: t, .. } if w == window && t == tab))
}

fn has_undo_after(q: &VecDeque<PendingCopiesWork>, start: usize, window: &str, tab: &str, poll_only: bool) -> bool {
    q.iter().skip(start).any(|e| match e {
        PendingCopiesWork::PollUndo { window: w, tab_encoded: t } => w == window && t == tab,
        PendingCopiesWork::ArmUndoSettle { window: w, tab_encoded: t } if !poll_only => w == window && t == tab,
        _ => false,
    })
}

fn remove_arm_after(q: &mut VecDeque<PendingCopiesWork>, start: usize, window: &str, tab: &str) {
    let mut idx = 0usize;
    q.retain(|e| {
        let keep = idx < start || !matches!(e, PendingCopiesWork::ArmUndoSettle { window: w, tab_encoded: t } if w == window && t == tab);
        idx += 1;
        keep
    });
}

fn make_room(q: &mut VecDeque<PendingCopiesWork>, incoming_forget: bool) -> bool {
    if q.len() < MAX_PENDING_WORK { return true; }
    let victim = q.iter().position(|w| matches!(w, PendingCopiesWork::AskCopy { .. }))
        .or_else(|| q.iter().position(|w| matches!(w, PendingCopiesWork::ArmUndoSettle { .. })))
        .or_else(|| q.iter().position(|w| matches!(w, PendingCopiesWork::CopyDue { .. })))
        .or_else(|| q.iter().position(|w| matches!(w, PendingCopiesWork::PollUndo { .. })))
        .or_else(|| incoming_forget.then_some(0));
    let Some(idx) = victim else { return false };
    let _evicted = q.remove(idx);
    true
}

fn enqueue_work(item: PendingCopiesWork, request_fetch: bool, now: f64, trig: Option<(u8, &str)>) {
    if CLOSED.get() || is_ready() || is_stale() { return; }
    if request_fetch {
        if let Some((kind, key)) = trig {
            if retry_blocked(now, kind, key) { return; }
            record_retry_trigger(kind, key);
        } else if RETRY_AFTER.get().is_some_and(|d| now.is_finite() && now < d) {
            return;
        }
    }
    let state = LOAD_STATE.get();
    let active_req = LOAD_REQ.get();
    let cancel_req = PENDING.with(|c| {
        let mut q = c.borrow_mut();
        match item {
            PendingCopiesWork::AskCopy { window, server, id } => {
                let dup = q.iter().any(|e| matches!(e, PendingCopiesWork::AskCopy { window: w, server: s, id: i } if *w == window && *s == server && *i == id));
                if !dup && make_room(&mut q, false) { q.push_back(PendingCopiesWork::AskCopy { window, server, id }); }
            }
            PendingCopiesWork::CopyDue { window, server, id } => {
                let dup = q.iter().any(|e| matches!(e, PendingCopiesWork::CopyDue { window: w, server: s, id: i } if *w == window && *s == server && *i == id));
                if !dup && make_room(&mut q, false) { q.push_back(PendingCopiesWork::CopyDue { window, server, id }); }
            }
            PendingCopiesWork::ArmUndoSettle { window, tab_encoded } => {
                let start = last_forget_index(&q, &window, &tab_encoded).map_or(0, |i| i + 1);
                if !has_undo_after(&q, start, &window, &tab_encoded, false) && make_room(&mut q, false) {
                    q.push_back(PendingCopiesWork::ArmUndoSettle { window, tab_encoded });
                }
            }
            PendingCopiesWork::PollUndo { window, tab_encoded } => {
                let start = last_forget_index(&q, &window, &tab_encoded).map_or(0, |i| i + 1);
                remove_arm_after(&mut q, start, &window, &tab_encoded);
                if !has_undo_after(&q, start, &window, &tab_encoded, true) && make_room(&mut q, false) {
                    q.push_back(PendingCopiesWork::PollUndo { window, tab_encoded });
                }
            }
            PendingCopiesWork::ForgetUndo { window, tab, tab_encoded } => {
                q.retain(|e| !matches!(e,
                    PendingCopiesWork::ArmUndoSettle { window: w, tab_encoded: t }
                    | PendingCopiesWork::PollUndo { window: w, tab_encoded: t }
                    | PendingCopiesWork::ForgetUndo { window: w, tab_encoded: t, .. }
                    if *w == window && *t == tab_encoded));
                let has_fetch = q.iter().any(|e| !matches!(e, PendingCopiesWork::ForgetUndo { .. }));
                if state != LoadState::Loading && !has_fetch { return active_req; }
                if (state == LoadState::Loading || has_fetch) && make_room(&mut q, true) {
                    q.push_back(PendingCopiesWork::ForgetUndo { window, tab, tab_encoded });
                }
            }
        }
        false
    });
    if cancel_req { LOAD_REQ.set(false); return; }
    if request_fetch && state != LoadState::Loading && !active_req {
        if matches!(state, LoadState::Failed { stale: false }) { RETRY_AFTER.set(None); }
        LOAD_REQ.set(true);
        wake_host();
    }
}

// ── `CopiesCoreOps` back-edge helpers (invoked from `copies.rs` / `undo.rs`) ────────────────────

#[inline] pub(crate) fn payload_sig(server: &str, bytes: &[u8]) -> (usize, u64) { CORE_OPS.get().map_or((bytes.len(), 0), |c| (c.payload_sig)(server, bytes)) }
#[inline] pub(crate) fn stamp(messages: &[Message], version: Option<u64>) -> u64 { CORE_OPS.get().map_or(0, |c| (c.stamp)(messages, version)) }
#[inline] pub(crate) fn draft_tab_key(host: &dyn RestoreHost, key: &str) -> TabKey { CORE_OPS.get().map_or_else(|| TabKey::draft(key), |c| (c.draft_tab_key)(host, key)) }
#[inline] pub(crate) fn digest_str(s: &str) -> Digest { CORE_OPS.get().map_or((s.len(), 0, 0), |c| (c.digest_str)(s)) }
#[inline] pub(crate) fn undo_document(window: &str, tab: &TabKey) -> String { CORE_OPS.get().map_or_else(String::new, |c| (c.undo_document)(window, tab)) }
#[inline] pub(crate) fn encode_copy_bytes(messages: &[Message], max_bytes: usize) -> Vec<u8> { CORE_OPS.get().map_or_else(Vec::new, |c| (c.encode_copy_bytes)(messages, max_bytes)) }
#[inline] pub(crate) fn decode_preview(bytes: &[u8]) -> Option<Vec<Message>> { CORE_OPS.get().and_then(|c| (c.decode_preview)(bytes)) }

// ── Type-erased replay entrypoints (called by `copies_split` without `App: RestoreHost`) ────────

pub fn ask_copy_any(any: &mut dyn Any, server: &ServerKey, id: &str) {
    if let (Some(c), Some(h)) = (CORE_OPS.get(), HOOKS.get()) && let Some(host) = (c.as_restore_host_mut)(any) {
        (h.ask_copy)(host, server, id);
    }
}

pub fn poll_copies_any(any: &mut dyn Any, tx: &mut Tx) -> bool {
    if let (Some(c), Some(h)) = (CORE_OPS.get(), HOOKS.get()) && let Some(host) = (c.as_restore_host_mut)(any) {
        return (h.poll_copies)(host, tx);
    }
    false
}

pub fn poll_undo_any(any: &mut dyn Any, now: f64, tx: &mut Tx) {
    if let (Some(c), Some(h)) = (CORE_OPS.get(), HOOKS.get()) && let Some(host) = (c.as_restore_host_mut)(any) {
        (h.poll_undo)(host, now, tx);
    }
}

pub fn forget_undo_any(any: &mut dyn Any, tab: &TabKey) {
    if let (Some(c), Some(h)) = (CORE_OPS.get(), HOOKS.get()) && let Some(host) = (c.as_restore_host_mut)(any) {
        (h.forget_undo)(host, tab);
    }
}

// ── Dispatch shims (`copies_ops` / `undo_ops` under `wasm32`) ───────────────────────────────────

#[inline]
pub(crate) fn encode_slice(messages: &[Message]) -> &[Message] {
    &messages[messages.len().saturating_sub(MESSAGES)..]
}

#[inline]
pub(crate) fn track_shown(host: &dyn RestoreHost, current: Option<&(ServerKey, String)>) -> Option<(ServerKey, String)> {
    crate::copies::track_shown(host, current)
}

pub fn ask_copy(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    if let Some(h) = HOOKS.get() { (h.ask_copy)(host, server, id); return; }
    if !host.persists() || host.has_transcript(id) { return; }
    let norm = host.normalize_peer_key(server);
    let item = PendingCopiesWork::AskCopy { window: host.window_id().to_owned(), server: norm, id: id.to_owned() };
    enqueue_work(item, true, host.clock(), Some((TRIG_ASK_COPY, id)));
}

pub(crate) fn poll_copies(host: &mut dyn RestoreHost, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() { return (h.poll_copies)(host, tx); }
    let r = host.restore();
    match r.preview_debounce.get().due().filter(|&u| u.is_finite() && u > host.clock() + 1e-9) {
        Some(at) => arm_cell(&r.copies.armed_wake, tx, crate::copies::COPIES_WAKE_KEY, at),
        None => cancel_cell(&r.copies.armed_wake, tx, crate::copies::COPIES_WAKE_KEY),
    }
    if let Some(id) = host.active_session_id()
        && !host.has_transcript(id)
        && let RestoreRoute::Session { server, id } = host.route()
        && host.same_peer_key(&server, &host.active_server())
    {
        ask_copy(host, &server, &id);
    }
    false
}

pub(crate) fn copy_due(host: &dyn RestoreHost, server: &ServerKey, id: &str, msg_stamp: u64, sync: bool) -> bool {
    if let Some(h) = HOOKS.get() { return (h.copy_due)(host, server, id, msg_stamp, sync); }
    if !host.persists() || CLOSED.get() { return false; }
    let norm = host.normalize_peer_key(server);
    let item = PendingCopiesWork::CopyDue { window: host.window_id().to_owned(), server: norm, id: id.to_owned() };
    enqueue_work(item, true, host.clock(), Some((TRIG_COPY_DUE, id)));
    false
}

#[inline]
pub(crate) fn encode(messages: &[Message]) -> Vec<u8> {
    HOOKS.get().map_or_else(Vec::new, |h| (h.encode)(messages))
}

pub(crate) fn queue_encode(host: &mut dyn RestoreHost, server: ServerKey, id: String, msg_stamp: u64, messages: Arc<[Message]>) {
    if let Some(h) = HOOKS.get() { (h.queue_encode)(host, server, id, msg_stamp, messages); return; }
    if !host.persists() || CLOSED.get() { return; }
    let norm = host.normalize_peer_key(&server);
    let clock = host.clock();
    let window = host.window_id().to_owned();
    let trig_id = id.clone();
    enqueue_work(PendingCopiesWork::CopyDue { window, server: norm, id }, true, clock, Some((TRIG_COPY_DUE, &trig_id)));
}

#[inline] pub(crate) fn flush_encoded(host: &mut dyn RestoreHost, force: bool) { if let Some(h) = HOOKS.get() { (h.flush_encoded)(host, force); } }
#[inline] pub(crate) fn flush_deferred_session(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) { if let Some(h) = HOOKS.get() { (h.flush_deferred_session)(host, server, id); } }
#[inline] pub(crate) fn flush_due_deferred(host: &mut dyn RestoreHost, current: Option<&(ServerKey, String)>, force_all: bool, skip: Option<(&ServerKey, &str)>) { if let Some(h) = HOOKS.get() { (h.flush_due_deferred)(host, current, force_all, skip); } }
#[inline] pub(crate) fn store_or_defer(host: &mut dyn RestoreHost, server: &ServerKey, id: &str, msg_stamp: u64, bytes: Vec<u8>, force: bool) { if let Some(h) = HOOKS.get() { (h.store_or_defer)(host, server, id, msg_stamp, bytes, force); } }
#[inline] pub(crate) fn flush_undo(host: &mut dyn RestoreHost) { if let Some(h) = HOOKS.get() { (h.flush_undo)(host); } }

pub fn arm_undo_settle(r: &Restore, window_id: &str, server: &ServerKey, composer: &TextEdit, composer_version: u64, now: f64, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() { (h.arm_undo_settle)(r, window_id, server, composer, composer_version, now, tx); return; }
    if CLOSED.get() || is_stale() || window_id.is_empty() || composer.is_secure() {
        r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        return;
    }
    let Some(key) = r.shown.as_deref().filter(|_| composer.history_len() != (0, 0)) else {
        clear_unloaded_undo_for(window_id);
        r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        return;
    };
    if LOAD_STATE.get() == LoadState::Loading || LOAD_REQ.get() || !now.is_finite() {
        let tab_encoded = shown_tab_encoded(r, key, server);
        let req = !now.is_finite();
        enqueue_work(PendingCopiesWork::ArmUndoSettle { window: window_id.to_owned(), tab_encoded }, req, now, req.then_some((TRIG_UNDO, key)));
        r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        return;
    }
    if retry_blocked(now, TRIG_UNDO, key) { r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
    let since = UNLOADED_UNDO.with(|c| {
        let mut slot = c.borrow_mut();
        if let Some(u) = slot.as_mut() && u.window == window_id && u.key == key {
            if u.version != composer_version { (u.version, u.since) = (composer_version, now); }
            return u.since;
        }
        let tab_encoded = shown_tab_encoded(r, key, server);
        *slot = Some(UnloadedUndoSettle { window: window_id.to_owned(), key: key.to_owned(), tab_encoded, version: composer_version, since: now });
        now
    });
    r.undo.wake.arm_at(tx, RESTORE_UNDO_WAKE_KEY, since + UNDO_SETTLE_SECS);
}

pub fn poll_undo(host: &mut dyn RestoreHost, now: f64, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() { (h.poll_undo)(host, now, tx); return; }
    let window_id = host.window_id();
    if CLOSED.get() || is_stale() || !host.persists() || window_id.is_empty() || host.composer().is_secure() {
        clear_unloaded_undo_for(window_id);
        host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        return;
    }
    let Some(key) = host.restore().shown.as_deref() else {
        clear_unloaded_undo_for(window_id);
        host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        return;
    };
    let active_server = host.active_server();
    let tab_encoded = shown_tab_encoded(host.restore(), key, &active_server);
    if host.composer().history_len() != (0, 0) {
        if LOAD_STATE.get() == LoadState::Loading || LOAD_REQ.get() {
            enqueue_work(PendingCopiesWork::PollUndo { window: window_id.to_owned(), tab_encoded }, false, now, None);
            host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
            return;
        }
        if retry_blocked(now, TRIG_UNDO, key) { host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
        let version = host.composer_version();
        let wake_at = if !now.is_finite() { clear_unloaded_undo_for(window_id); None } else {
            UNLOADED_UNDO.with(|c| {
                let mut slot = c.borrow_mut();
                if let Some(u) = slot.as_mut() && u.window == window_id && u.key == key {
                    if u.version != version { (u.version, u.since) = (version, now); }
                    if now - u.since + 1e-9 >= UNDO_SETTLE_SECS { *slot = None; None } else { Some(u.since + UNDO_SETTLE_SECS) }
                } else {
                    *slot = Some(UnloadedUndoSettle { window: window_id.to_owned(), key: key.to_owned(), tab_encoded: tab_encoded.clone(), version, since: now });
                    Some(now + UNDO_SETTLE_SECS)
                }
            })
        };
        if let Some(at) = wake_at { host.restore().undo.wake.arm_at(tx, RESTORE_UNDO_WAKE_KEY, at); return; }
        host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        enqueue_work(PendingCopiesWork::PollUndo { window: window_id.to_owned(), tab_encoded }, true, now, Some((TRIG_UNDO, key)));
        return;
    }
    clear_unloaded_undo_for(window_id);
    host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
    if !host.storage_is_ready() || retry_blocked(now, TRIG_UNDO, key) { return; }
    let draft_tab = crate::draft_tab_key(host, key);
    let draft_encoded = draft_tab.encode();
    let cached = LAST_EMPTY_UNDO.with(|c| c.borrow().as_ref().is_some_and(|e| e.window == window_id && e.key == key && e.tab_encoded == draft_encoded));
    if cached { return; }
    let doc = crate::undo::undo_document(window_id, &draft_tab);
    match host.storage_doc(&doc) {
        Lookup::Ready(None) => LAST_EMPTY_UNDO.with(|c| *c.borrow_mut() = Some(EmptyUndoKey { window: window_id.to_owned(), key: key.to_owned(), tab_encoded: draft_encoded })),
        Lookup::Ready(Some(_)) | Lookup::Pending => enqueue_work(PendingCopiesWork::PollUndo { window: window_id.to_owned(), tab_encoded }, true, now, Some((TRIG_UNDO, key))),
    }
}

pub(crate) fn forget_undo(host: &mut dyn RestoreHost, tab: &TabKey) {
    if let Some(h) = HOOKS.get() { (h.forget_undo)(host, tab); return; }
    let window_id = host.window_id().to_owned();
    let tab_encoded = tab.encode();
    let tab_id = match tab { TabKey::Draft(id) => id.as_str(), TabKey::Session { session_id, .. } => session_id.as_str() };
    if !window_id.is_empty() {
        let doc = crate::undo::undo_document(&window_id, tab);
        host.storage_set_doc(&doc, None);
    }
    UNLOADED_UNDO.with(|c| {
        let mut slot = c.borrow_mut();
        if slot.as_ref().is_some_and(|u| u.window == window_id && (u.tab_encoded == tab_encoded || u.key == tab_id)) { *slot = None; }
    });
    LAST_EMPTY_UNDO.with(|c| {
        let mut slot = c.borrow_mut();
        if slot.as_ref().is_some_and(|e| e.window == window_id && (e.tab_encoded == tab_encoded || e.key == tab_id)) { *slot = None; }
    });
    LAST_TRIGGER.with(|c| {
        let mut slot = c.borrow_mut();
        if slot.as_ref().is_some_and(|(k, v)| *k == TRIG_UNDO && (*v == tab_id || *v == tab_encoded)) { *slot = None; }
    });
    enqueue_work(PendingCopiesWork::ForgetUndo { window: window_id, tab: tab.clone(), tab_encoded }, false, 0.0, None);
}
