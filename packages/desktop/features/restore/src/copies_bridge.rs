//! Safe function-pointer bridge, `restore_snapshots`-owned `CopiesCoreOps` vtable, load-state
//! tracking, per-key retry backoff, and bounded FIFO pending-work buffer for the lazy
//! `restore_copies` WebAssembly chunk (`copies.rs` offline transcript cache and `undo.rs` 10 s
//! debounced draft undo persistence).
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

pub(crate) use crate::copies::encode_slice;
use crate::state::Digest;
use crate::wake::{RESTORE_UNDO_WAKE_KEY, arm_cell, cancel_cell};
use crate::{Restore, RestoreHost, RestoreRoute};

pub(crate) const MESSAGES: usize = crate::copies::MESSAGES;
const MAX_PENDING_WORK: usize = 128;
const MAX_PENDING_BYTES: usize = 16 * 1024;
const MAX_RETRY_BYTES: usize = MAX_PENDING_BYTES / 2;
const MAX_RETRY_KEYS: usize = 16;
const UNDO_SETTLE_SECS: f64 = 10.0;
const RETRY_BASE_SECS: f64 = 15.0;
const RETRY_MAX_SECS: f64 = 60.0;
const MAX_RETRY_ATTEMPTS: u32 = 4;

/// Load lifecycle mirrored from `opencode-desktop`'s `restore_copies` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState { #[default] Idle, Loading, Ready, Failed { stale: bool } }

/// Bounded FIFO work queued while the lazy `restore_copies` WebAssembly chunk is unloaded.
/// Optional `settle = Some((composer_version, since))` preserves the original 10 s timestamp.
pub enum PendingCopiesWork {
    AskCopy { window: String, server: ServerKey, id: String },
    CopyDue { window: String, server: ServerKey, id: String },
    ArmUndoSettle { window: String, tab_encoded: String, key: String, settle: Option<(u64, f64)>, trigger: bool, touch_seq: u64 },
    PollUndo { window: String, tab_encoded: String, key: String, settle: Option<(u64, f64)>, trigger: bool, touch_seq: u64 },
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
    seed_undo_candidate: fn(&dyn RestoreHost, &str, u64, f64),
    poll_undo: fn(&mut dyn RestoreHost, f64, &mut Tx),
    flush_undo: fn(&mut dyn RestoreHost),
    arm_undo_settle: ArmUndoFn,
    forget_undo: fn(&mut dyn RestoreHost, &TabKey),
}

#[derive(Clone, Copy)]
struct RetryEntry { attempts: u32, retry_after: Option<f64> }
#[derive(Clone, PartialEq, Eq)]
enum RetryKey {
    Copy { server: ServerKey, id: String },
    Undo { window: String, tab_encoded: String },
}
#[derive(Clone, Copy)]
enum RetryKeyRef<'a> {
    Copy { server: &'a ServerKey, id: &'a str },
    Undo { window: &'a str, tab_encoded: &'a str },
}
impl RetryKey {
    fn heap_bytes(&self) -> usize {
        match self {
            // Shared `ServerKey` `Arc<str>` payloads are excluded (matching `work_item_bytes` and `copies.rs`).
            Self::Copy { id, .. } => id.capacity(),
            Self::Undo { window, tab_encoded } => window.capacity().saturating_add(tab_encoded.capacity()),
        }
    }
}
impl RetryKeyRef<'_> {
    fn matches(self, key: &RetryKey) -> bool {
        match (self, key) {
            (Self::Copy { server, id }, RetryKey::Copy { server: ks, id: ki }) => ks == server && ki.as_str() == id,
            (Self::Undo { window, tab_encoded }, RetryKey::Undo { window: kw, tab_encoded: kt }) => kw.as_str() == window && kt.as_str() == tab_encoded,
            _ => false,
        }
    }
    fn to_owned_key(self) -> RetryKey {
        match self {
            Self::Copy { server, id } => RetryKey::Copy { server: server.clone(), id: id.to_owned() },
            Self::Undo { window, tab_encoded } => RetryKey::Undo { window: window.to_owned(), tab_encoded: tab_encoded.to_owned() },
        }
    }
}
struct UnloadedUndoSettle { window: String, key: String, tab_encoded: String, version: u64, since: f64, touch_seq: u64 }
struct EmptyUndoKey { window: String, key: String, tab_encoded: String }

thread_local! {
    static CORE_OPS: Cell<Option<CopiesCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<CopiesUndoHooks>> = const { Cell::new(None) };
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static CLOSED: Cell<bool> = const { Cell::new(false) };
    static SUPPRESSED: Cell<bool> = const { Cell::new(false) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static PENDING_BYTES: Cell<usize> = const { Cell::new(0) };
    static RETRY_BYTES: Cell<usize> = const { Cell::new(0) };
    static NEXT_UNDO_SEQ: Cell<u64> = const { Cell::new(0) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static PENDING: RefCell<VecDeque<PendingCopiesWork>> = const { RefCell::new(VecDeque::new()) };
    static RETRY_MAP: RefCell<Vec<(RetryKey, RetryEntry)>> = const { RefCell::new(Vec::new()) };
    static UNLOADED_UNDO: RefCell<Option<UnloadedUndoSettle>> = const { RefCell::new(None) };
    static LAST_EMPTY_UNDO: RefCell<Option<EmptyUndoKey>> = const { RefCell::new(None) };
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
            seed_undo_candidate: crate::undo::seed_candidate,
            poll_undo: crate::undo::poll_undo,
            flush_undo: crate::undo::flush_undo,
            arm_undo_settle: crate::undo::arm_undo_settle,
            forget_undo: crate::undo::forget_undo,
        }
    }
}

/// Installs `restore_snapshots`-owned `CopiesCoreOps` (idempotent; first install wins).
#[inline(never)]
pub fn install_core_for<H: RestoreHost + 'static>() {
    if CORE_OPS.get().is_none() { CORE_OPS.set(Some(core_cold::build::<H>())); }
}

/// Installs live `restore_copies` hooks once matching `CopiesCoreOps` is registered (`H: 'static`).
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
#[inline] pub fn is_suppressed() -> bool { SUPPRESSED.get() }
#[inline] pub fn set_suppressed(suppressed: bool) { SUPPRESSED.set(suppressed); }
#[inline] pub fn register_host(wake: fn()) { HOST_WAKE.set(Some(wake)); }
#[inline] pub fn clear_preview_poll_stamp(r: &Restore) { r.preview_poll_stamp.set(None); }
#[inline] pub fn mark_open() { if !is_ready() && !is_stale() { CLOSED.set(false); SUPPRESSED.set(false); } }
#[inline] pub fn needs_poll() -> bool {
    !CLOSED.get() && !SUPPRESSED.get() && !is_ready() && (LOAD_REQ.get() || LOAD_STATE.get() == LoadState::Loading)
}

/// Approximate heap bytes retained by the pending queue, retry map, and unloaded undo caches
/// (included in `Restore::estimated_bytes{,_dedup}` under `app.restore` in `breakdown/stores.rs`).
pub fn estimated_bytes() -> usize {
    let p_slack = PENDING.with(|c| c.try_borrow().map_or(0, |q| q.capacity().saturating_sub(q.len()).saturating_mul(size_of::<PendingCopiesWork>())));
    let r_slot = size_of::<(RetryKey, RetryEntry)>();
    let r_slack = RETRY_MAP.with(|c| c.try_borrow().map_or(0, |m| m.capacity().saturating_sub(m.len()).saturating_mul(r_slot)));
    let u_cache = UNLOADED_UNDO.with(|c| c.try_borrow().ok().and_then(|s| s.as_ref().map(|u| triple_cap(u.window.capacity(), u.key.capacity(), u.tab_encoded.capacity()))).unwrap_or(0));
    let e_cache = LAST_EMPTY_UNDO.with(|c| c.try_borrow().ok().and_then(|s| s.as_ref().map(|e| triple_cap(e.window.capacity(), e.key.capacity(), e.tab_encoded.capacity()))).unwrap_or(0));
    PENDING_BYTES.get().saturating_add(RETRY_BYTES.get()).saturating_add(p_slack).saturating_add(r_slack).saturating_add(u_cache).saturating_add(e_cache)
}

/// Moves any active unloaded 10 s undo-settle entry into `PENDING` right before `set_state(Ready)`.
pub fn promote_unloaded_undo() {
    let Some(u) = UNLOADED_UNDO.with(|c| c.borrow_mut().take()) else { return };
    let item = make_undo_item(u.window, u.tab_encoded, u.key, u.since.is_finite().then_some((u.version, u.since)), true, false, u.touch_seq);
    PENDING.with(|c| { let _cancel = insert_or_coalesce(&mut c.borrow_mut(), item, true); });
}

pub fn set_state(state: LoadState) {
    LOAD_STATE.set(state);
    if state != LoadState::Ready { return; }
    LOAD_REQ.set(false);
    drop_retry_map();
    clear_undo_caches();
}

pub fn set_failed(stale: bool, now: f64) {
    LOAD_STATE.set(LoadState::Failed { stale });
    LOAD_REQ.set(false);
    let dropped = take_pending();
    if stale { drop(dropped); drop_retry_map(); clear_undo_caches(); return; }
    let (mut seen, mut undo): (Vec<RetryKey>, Vec<UnloadedUndoSettle>) = (Vec::new(), Vec::new());
    for item in dropped {
        let rkey = match &item {
            PendingCopiesWork::AskCopy { server, id, .. } | PendingCopiesWork::CopyDue { server, id, .. } => Some(RetryKeyRef::Copy { server, id }),
            PendingCopiesWork::ArmUndoSettle { window, tab_encoded, trigger: true, .. } | PendingCopiesWork::PollUndo { window, tab_encoded, trigger: true, .. } => Some(RetryKeyRef::Undo { window, tab_encoded }),
            _ => None,
        };
        if let Some(key) = rkey && !seen.iter().any(|k| key.matches(k)) { seen.push(key.to_owned_key()); }
        fold_undo_candidate(&mut undo, item);
    }
    commit_undo_candidates(undo);
    for key in seen { record_retry_failure(key, now); }
}

/// Reversible `pagehide` / hide reset while unloaded (drops queue capacity without setting
/// `CLOSED` or clearing `HOST_WAKE` so BFCache restore resumes). Returns `true` if `CopyDue` dropped.
pub fn reset_on_hide() -> bool {
    SUPPRESSED.set(true);
    LOAD_REQ.set(false);
    let (mut had_copy, mut undo) = (false, Vec::new());
    for item in take_pending() {
        had_copy |= matches!(item, PendingCopiesWork::CopyDue { .. });
        fold_undo_candidate(&mut undo, item);
    }
    commit_undo_candidates(undo);
    if LOAD_STATE.get() == LoadState::Loading { LOAD_STATE.set(LoadState::Idle); }
    had_copy
}

pub fn reset_on_close() {
    CLOSED.set(true);
    SUPPRESSED.set(false);
    LOAD_REQ.set(false);
    drop(take_pending());
    drop_retry_map();
    clear_undo_caches();
    HOST_WAKE.set(None);
    if LOAD_STATE.get() == LoadState::Loading { LOAD_STATE.set(LoadState::Idle); }
}

/// Drains `PENDING` (freeing TLS deque capacity) outside caller callbacks.
pub fn take_pending() -> VecDeque<PendingCopiesWork> {
    PENDING_BYTES.set(0);
    PENDING.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

pub fn shown_tab_matches(r: &Restore, server: &ServerKey, tab_encoded: &str) -> bool {
    r.shown.as_deref().is_some_and(|key| shown_tab_encoded(r, key, server) == tab_encoded)
}

#[inline] fn is_stale() -> bool { matches!(LOAD_STATE.get(), LoadState::Failed { stale: true }) }
#[inline] fn wake_host() { if let Some(wake) = HOST_WAKE.get() { wake(); } }
fn triple_cap(a: usize, b: usize, c: usize) -> usize { a.saturating_add(b).saturating_add(c) }
fn retry_entry_bytes(key: &RetryKey) -> usize { size_of::<(RetryKey, RetryEntry)>().saturating_add(key.heap_bytes()) }
fn clear_undo_caches() { UNLOADED_UNDO.with(|c| *c.borrow_mut() = None); LAST_EMPTY_UNDO.with(|c| *c.borrow_mut() = None); }
fn drop_retry_map() { RETRY_MAP.with(|c| drop(std::mem::take(&mut *c.borrow_mut()))); RETRY_BYTES.set(0); }

fn next_undo_seq() -> u64 {
    let seq = NEXT_UNDO_SEQ.get().saturating_add(1);
    NEXT_UNDO_SEQ.set(seq);
    seq
}

fn make_undo_item(window: String, tab_encoded: String, key: String, settle: Option<(u64, f64)>, is_poll: bool, trigger: bool, touch_seq: u64) -> PendingCopiesWork {
    if is_poll { PendingCopiesWork::PollUndo { window, tab_encoded, key, settle, trigger, touch_seq } }
    else { PendingCopiesWork::ArmUndoSettle { window, tab_encoded, key, settle, trigger, touch_seq } }
}

fn is_fetch_trigger(item: &PendingCopiesWork) -> bool {
    match item {
        PendingCopiesWork::AskCopy { .. } | PendingCopiesWork::CopyDue { .. } => true,
        PendingCopiesWork::ArmUndoSettle { trigger, .. } | PendingCopiesWork::PollUndo { trigger, .. } => *trigger,
        PendingCopiesWork::ForgetUndo { .. } => false,
    }
}

fn fold_undo_candidate(surviving: &mut Vec<UnloadedUndoSettle>, item: PendingCopiesWork) {
    match item {
        PendingCopiesWork::ArmUndoSettle { window, tab_encoded, key, settle: Some((version, since)), touch_seq, .. }
        | PendingCopiesWork::PollUndo { window, tab_encoded, key, settle: Some((version, since)), touch_seq, .. }
            if since.is_finite() => {
            if let Some(p) = surviving.iter_mut().find(|p| p.window == window && p.tab_encoded == tab_encoded) {
                p.touch_seq = p.touch_seq.max(touch_seq);
                if let Some((v, s)) = merge_settle(Some((p.version, p.since)), Some((version, since))) { (p.version, p.since) = (v, s); }
                return;
            }
            surviving.push(UnloadedUndoSettle { window, key, tab_encoded, version, since, touch_seq });
        }
        PendingCopiesWork::ForgetUndo { window, tab_encoded, .. } => {
            surviving.retain(|p| !(p.window == window && p.tab_encoded == tab_encoded));
        }
        _ => {}
    }
}

fn commit_undo_candidates(surviving: Vec<UnloadedUndoSettle>) {
    let Some(restored) = surviving.into_iter().max_by_key(|u| u.touch_seq) else { return };
    UNLOADED_UNDO.with(|c| {
        let mut slot = c.borrow_mut();
        if let Some(cur) = slot.as_ref() {
            if cur.window == restored.window && cur.tab_encoded == restored.tab_encoded {
                if let Some((version, since)) = merge_settle(Some((cur.version, cur.since)), Some((restored.version, restored.since))) {
                    let touch_seq = cur.touch_seq.max(restored.touch_seq);
                    *slot = Some(UnloadedUndoSettle { version, since, touch_seq, ..restored });
                }
                return;
            }
            if cur.touch_seq > restored.touch_seq { return; }
        }
        *slot = Some(restored);
    });
}

fn work_item_bytes(item: &PendingCopiesWork) -> usize {
    let heap = match item {
        PendingCopiesWork::AskCopy { window, id, .. } | PendingCopiesWork::CopyDue { window, id, .. } => window.capacity().saturating_add(id.capacity()),
        PendingCopiesWork::ArmUndoSettle { window, tab_encoded, key, .. } | PendingCopiesWork::PollUndo { window, tab_encoded, key, .. } => {
            window.capacity().saturating_add(tab_encoded.capacity()).saturating_add(key.capacity())
        }
        PendingCopiesWork::ForgetUndo { window, tab, tab_encoded } => {
            let tab_cap = match tab { TabKey::Draft(id) => id.capacity(), TabKey::Session { session_id, .. } => session_id.capacity() };
            window.capacity().saturating_add(tab_cap).saturating_add(tab_encoded.capacity())
        }
    };
    size_of::<PendingCopiesWork>().saturating_add(heap)
}

fn remove_retry_key(key: RetryKeyRef<'_>) {
    if RETRY_BYTES.get() == 0 { return; }
    RETRY_MAP.with(|c| {
        let mut m = c.borrow_mut();
        if let Some(pos) = m.iter().position(|(k, _)| key.matches(k)) {
            let (old_k, _) = m.remove(pos);
            RETRY_BYTES.set(RETRY_BYTES.get().saturating_sub(retry_entry_bytes(&old_k)));
        }
        if m.is_empty() && m.capacity() > 0 { *m = Vec::new(); }
    });
}

fn record_retry_failure(key: RetryKey, now: f64) {
    RETRY_MAP.with(|c| {
        let mut m = c.borrow_mut();
        if let Some((_, entry)) = m.iter_mut().find(|(k, _)| *k == key) {
            let delay = (RETRY_BASE_SECS * f64::from(1u32 << entry.attempts.min(2))).min(RETRY_MAX_SECS);
            entry.attempts = entry.attempts.saturating_add(1).min(MAX_RETRY_ATTEMPTS);
            entry.retry_after = now.is_finite().then_some(now + delay).filter(|d| d.is_finite());
            return;
        }
        let bytes = retry_entry_bytes(&key);
        if bytes > MAX_RETRY_BYTES { return; }
        while m.len() >= MAX_RETRY_KEYS || RETRY_BYTES.get().saturating_add(bytes) > MAX_RETRY_BYTES {
            if m.is_empty() { break; }
            let (old_k, _) = m.remove(0);
            RETRY_BYTES.set(RETRY_BYTES.get().saturating_sub(retry_entry_bytes(&old_k)));
        }
        let retry_after = now.is_finite().then_some(now + RETRY_BASE_SECS).filter(|d| d.is_finite());
        m.push((key, RetryEntry { attempts: 1, retry_after }));
        RETRY_BYTES.set(RETRY_BYTES.get().saturating_add(bytes));
    });
}

fn retry_blocked(now: f64, key: RetryKeyRef<'_>) -> bool {
    RETRY_BYTES.get() > 0 && RETRY_MAP.with(|c| {
        c.borrow().iter().find(|(k, _)| key.matches(k)).is_some_and(|(_, e)| e.attempts >= MAX_RETRY_ATTEMPTS || e.retry_after.is_some_and(|d| now.is_finite() && now < d))
    })
}

fn retry_blocked_undo(now: f64, window: &str, tab_encoded: &str) -> bool {
    retry_blocked(now, RetryKeyRef::Undo { window, tab_encoded })
}

fn shown_tab_encoded(r: &Restore, key: &str, server: &ServerKey) -> String {
    if key.starts_with("draft_") { return TabKey::draft(key).encode(); }
    TabKey::session(r.shown_server().cloned().unwrap_or_else(|| server.clone()), key).encode()
}

fn clear_unloaded_undo_for(window: &str) {
    UNLOADED_UNDO.with(|c| { let mut s = c.borrow_mut(); if s.as_ref().is_some_and(|u| u.window == window) { *s = None; } });
}

fn take_matching_since(window: &str, tab_encoded: &str, key: &str, version: u64) -> Option<f64> {
    UNLOADED_UNDO.with(|c| {
        let mut s = c.borrow_mut();
        let cur_ver = s.as_ref().filter(|u| u.window == window && (u.tab_encoded == tab_encoded || u.key == key)).map(|u| u.version)?;
        if cur_ver == version { return s.take().map(|u| u.since); }
        if cur_ver < version { *s = None; }
        None
    })
}

fn merge_settle(old: Option<(u64, f64)>, new: Option<(u64, f64)>) -> Option<(u64, f64)> {
    match (old, new) {
        (Some((ov, os)), Some((nv, ns))) if ov == nv => Some((ov, os.min(ns))),
        (Some((ov, os)), Some((nv, _))) if ov > nv => Some((ov, os)),
        (Some(_), Some(n)) => Some(n),
        (old, None) => old,
        (None, new) => new,
    }
}

fn make_room(q: &mut VecDeque<PendingCopiesWork>, incoming_bytes: usize, incoming_forget: bool) -> bool {
    let budget = MAX_PENDING_BYTES.saturating_sub(RETRY_BYTES.get());
    if incoming_bytes > budget { return false; }
    if !incoming_forget {
        let reclaimable: usize = q.iter().filter(|w| !matches!(w, PendingCopiesWork::ForgetUndo { .. })).map(work_item_bytes).sum();
        let non_tombstones = q.iter().filter(|w| !matches!(w, PendingCopiesWork::ForgetUndo { .. })).count();
        if PENDING_BYTES.get().saturating_sub(reclaimable).saturating_add(incoming_bytes) > budget
            || q.len().saturating_sub(non_tombstones) >= MAX_PENDING_WORK { return false; }
    }
    while q.len() >= MAX_PENDING_WORK || PENDING_BYTES.get().saturating_add(incoming_bytes) > budget {
        let victim = q.iter().position(|w| matches!(w, PendingCopiesWork::AskCopy { .. }))
            .or_else(|| q.iter().position(|w| matches!(w, PendingCopiesWork::ArmUndoSettle { .. })))
            .or_else(|| q.iter().position(|w| matches!(w, PendingCopiesWork::CopyDue { .. })))
            .or_else(|| q.iter().position(|w| matches!(w, PendingCopiesWork::PollUndo { .. })))
            .or_else(|| incoming_forget.then_some(0));
        let Some(idx) = victim else { return false };
        if let Some(evicted) = q.remove(idx) { PENDING_BYTES.set(PENDING_BYTES.get().saturating_sub(work_item_bytes(&evicted))); }
    }
    true
}

fn push_with_budget(q: &mut VecDeque<PendingCopiesWork>, item: PendingCopiesWork, incoming_forget: bool) {
    let bytes = work_item_bytes(&item);
    if make_room(q, bytes, incoming_forget) {
        q.push_back(item);
        PENDING_BYTES.set(PENDING_BYTES.get().saturating_add(bytes));
    } else if q.is_empty() && q.capacity() > 0 {
        *q = VecDeque::new();
    }
}

struct UndoEntry { window: String, tab_encoded: String, key: String, settle: Option<(u64, f64)>, trigger: bool, touch_seq: u64 }

fn upsert_undo(q: &mut VecDeque<PendingCopiesWork>, entry: UndoEntry, is_poll: bool) {
    let start = q.iter().rposition(|e| matches!(e, PendingCopiesWork::ForgetUndo { window: w, tab_encoded: t, .. } if *w == entry.window && *t == entry.tab_encoded)).map_or(0, |i| i + 1);
    let existing = q.iter().enumerate().skip(start).find_map(|(i, e)| match e {
        PendingCopiesWork::PollUndo { window: w, tab_encoded: t, .. } | PendingCopiesWork::ArmUndoSettle { window: w, tab_encoded: t, .. } if *w == entry.window && *t == entry.tab_encoded => Some(i),
        _ => None,
    });
    if let Some(pos) = existing {
        let upgrade = match &mut q[pos] {
            PendingCopiesWork::PollUndo { settle: old, trigger: ot, touch_seq: os, .. } => { *old = merge_settle(*old, entry.settle); *ot |= entry.trigger; *os = (*os).max(entry.touch_seq); false }
            PendingCopiesWork::ArmUndoSettle { settle: old, trigger: ot, touch_seq: os, .. } if !is_poll => { *old = merge_settle(*old, entry.settle); *ot |= entry.trigger; *os = (*os).max(entry.touch_seq); false }
            PendingCopiesWork::ArmUndoSettle { .. } => true,
            _ => false,
        };
        if upgrade && let Some(PendingCopiesWork::ArmUndoSettle { window, tab_encoded, key, settle: old, trigger: ot, touch_seq: os }) = q.remove(pos) {
            q.insert(pos, PendingCopiesWork::PollUndo { window, tab_encoded, key, settle: merge_settle(old, entry.settle), trigger: ot || entry.trigger, touch_seq: os.max(entry.touch_seq) });
        }
        return;
    }
    push_with_budget(q, make_undo_item(entry.window, entry.tab_encoded, entry.key, entry.settle, is_poll, entry.trigger, entry.touch_seq), false);
}

fn insert_or_coalesce(q: &mut VecDeque<PendingCopiesWork>, item: PendingCopiesWork, is_loading: bool) -> bool {
    match item {
        PendingCopiesWork::AskCopy { window, server, id } => {
            if !q.iter().any(|e| matches!(e, PendingCopiesWork::AskCopy { window: w, server: s, id: i } if *w == window && *s == server && *i == id)) {
                push_with_budget(q, PendingCopiesWork::AskCopy { window, server, id }, false);
            }
        }
        PendingCopiesWork::CopyDue { window, server, id } => {
            if !q.iter().any(|e| matches!(e, PendingCopiesWork::CopyDue { window: w, server: s, id: i } if *w == window && *s == server && *i == id)) {
                push_with_budget(q, PendingCopiesWork::CopyDue { window, server, id }, false);
            }
        }
        PendingCopiesWork::ArmUndoSettle { window, tab_encoded, key, settle, trigger, touch_seq } => upsert_undo(q, UndoEntry { window, tab_encoded, key, settle, trigger, touch_seq }, false),
        PendingCopiesWork::PollUndo { window, tab_encoded, key, settle, trigger, touch_seq } => upsert_undo(q, UndoEntry { window, tab_encoded, key, settle, trigger, touch_seq }, true),
        PendingCopiesWork::ForgetUndo { window, tab, tab_encoded } => {
            let mut removed = 0usize;
            q.retain(|e| {
                let drop_it = matches!(e, PendingCopiesWork::ArmUndoSettle { window: w, tab_encoded: t, .. } | PendingCopiesWork::PollUndo { window: w, tab_encoded: t, .. } | PendingCopiesWork::ForgetUndo { window: w, tab_encoded: t, .. } if *w == window && *t == tab_encoded);
                if drop_it { removed = removed.saturating_add(work_item_bytes(e)); }
                !drop_it
            });
            PENDING_BYTES.set(PENDING_BYTES.get().saturating_sub(removed));
            let has_fetch = q.iter().any(is_fetch_trigger);
            if !is_loading && !has_fetch {
                let mut undo = Vec::new();
                for e in std::mem::take(q) { fold_undo_candidate(&mut undo, e); }
                PENDING_BYTES.set(0);
                commit_undo_candidates(undo);
                return true;
            }
            push_with_budget(q, PendingCopiesWork::ForgetUndo { window, tab, tab_encoded }, true);
        }
    }
    false
}

fn enqueue_work(item: PendingCopiesWork, request_fetch: bool, now: f64) {
    if CLOSED.get() || SUPPRESSED.get() || is_ready() || is_stale() { return; }
    if request_fetch && RETRY_BYTES.get() > 0 {
        let rkey = match &item {
            PendingCopiesWork::AskCopy { server, id, .. } | PendingCopiesWork::CopyDue { server, id, .. } => Some(RetryKeyRef::Copy { server, id }),
            PendingCopiesWork::ArmUndoSettle { window, tab_encoded, .. } | PendingCopiesWork::PollUndo { window, tab_encoded, .. } => Some(RetryKeyRef::Undo { window, tab_encoded }),
            PendingCopiesWork::ForgetUndo { .. } => None,
        };
        if rkey.is_some_and(|k| retry_blocked(now, k)) { return; }
    }
    let (state, active_req) = (LOAD_STATE.get(), LOAD_REQ.get());
    let (cancel_req, has_fetch) = PENDING.with(|c| {
        let mut q = c.borrow_mut();
        let cancel = insert_or_coalesce(&mut q, item, state == LoadState::Loading);
        (cancel, q.iter().any(is_fetch_trigger))
    });
    if cancel_req { if active_req { LOAD_REQ.set(false); } return; }
    if request_fetch && has_fetch && state != LoadState::Loading && !active_req { LOAD_REQ.set(true); wake_host(); }
}

fn queue_undo_while_loading(window_id: &str, key: &str, tab_encoded: String, version: u64, now: f64, is_poll: bool, req: bool) {
    let settle = take_matching_since(window_id, &tab_encoded, key, version).or_else(|| now.is_finite().then_some(now)).map(|s| (version, s));
    enqueue_work(make_undo_item(window_id.to_owned(), tab_encoded, key.to_owned(), settle, is_poll, req, next_undo_seq()), req, now);
}

#[inline] pub(crate) fn payload_sig(server: &str, bytes: &[u8]) -> (usize, u64) { CORE_OPS.get().map_or((bytes.len(), 0), |c| (c.payload_sig)(server, bytes)) }
#[inline] pub(crate) fn stamp(messages: &[Message], version: Option<u64>) -> u64 { CORE_OPS.get().map_or(0, |c| (c.stamp)(messages, version)) }
#[inline] pub(crate) fn draft_tab_key(host: &dyn RestoreHost, key: &str) -> TabKey { CORE_OPS.get().map_or_else(|| TabKey::draft(key), |c| (c.draft_tab_key)(host, key)) }
#[inline] pub(crate) fn digest_str(s: &str) -> Digest { CORE_OPS.get().map_or((s.len(), 0, 0), |c| (c.digest_str)(s)) }
#[inline] pub(crate) fn undo_document(window: &str, tab: &TabKey) -> String { CORE_OPS.get().map_or_else(String::new, |c| (c.undo_document)(window, tab)) }
#[inline] pub(crate) fn encode_copy_bytes(messages: &[Message], max_bytes: usize) -> Vec<u8> { CORE_OPS.get().map_or_else(Vec::new, |c| (c.encode_copy_bytes)(messages, max_bytes)) }
#[inline] pub(crate) fn decode_preview(bytes: &[u8]) -> Option<Vec<Message>> { CORE_OPS.get().and_then(|c| (c.decode_preview)(bytes)) }

fn with_host_mut<R>(any: &mut dyn Any, f: impl FnOnce(CopiesUndoHooks, &mut dyn RestoreHost) -> R) -> Option<R> {
    let (Some(c), Some(h)) = (CORE_OPS.get(), HOOKS.get()) else { return None };
    Some(f(h, (c.as_restore_host_mut)(any)?))
}

pub fn ask_copy_any(any: &mut dyn Any, server: &ServerKey, id: &str) { let _ran = with_host_mut(any, |h, host| (h.ask_copy)(host, server, id)); }
pub fn poll_copies_any(any: &mut dyn Any, tx: &mut Tx) -> bool { with_host_mut(any, |h, host| (h.poll_copies)(host, tx)).unwrap_or(false) }
pub fn forget_undo_any(any: &mut dyn Any, tab: &TabKey) { let _ran = with_host_mut(any, |h, host| (h.forget_undo)(host, tab)); }
pub fn poll_undo_any(any: &mut dyn Any, now: f64, tx: &mut Tx, seed: Option<(&str, u64, f64)>) {
    let _ran = with_host_mut(any, |h, host| { if let Some((k, v, s)) = seed { (h.seed_undo_candidate)(host, k, v, s); } (h.poll_undo)(host, now, tx); });
}
/// Reversible, idempotent synchronous flush for `pagehide` / hide (undo + finished/deferred copies).
pub fn flush_sync_any(any: &mut dyn Any) {
    let _ran = with_host_mut(any, |h, host| if host.persists() { (h.flush_undo)(host); (h.flush_encoded)(host, true); (h.flush_due_deferred)(host, None, true, None); });
}

#[inline] pub(crate) fn track_shown(host: &dyn RestoreHost, current: Option<&(ServerKey, String)>) -> Option<(ServerKey, String)> { crate::copies::track_shown(host, current) }
#[inline] pub(crate) fn encode(messages: &[Message]) -> Vec<u8> { HOOKS.get().map_or_else(Vec::new, |h| (h.encode)(messages)) }
#[inline] pub(crate) fn flush_encoded(host: &mut dyn RestoreHost, force: bool) { if let Some(h) = HOOKS.get() { (h.flush_encoded)(host, force); } }
#[inline] pub(crate) fn flush_deferred_session(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) { if let Some(h) = HOOKS.get() { (h.flush_deferred_session)(host, server, id); } }
#[inline] pub(crate) fn flush_due_deferred(host: &mut dyn RestoreHost, current: Option<&(ServerKey, String)>, force_all: bool, skip: Option<(&ServerKey, &str)>) { if let Some(h) = HOOKS.get() { (h.flush_due_deferred)(host, current, force_all, skip); } }
#[inline] pub(crate) fn store_or_defer(host: &mut dyn RestoreHost, server: &ServerKey, id: &str, msg_stamp: u64, bytes: Vec<u8>, force: bool) { if let Some(h) = HOOKS.get() { (h.store_or_defer)(host, server, id, msg_stamp, bytes, force); } }
#[inline] pub(crate) fn flush_undo(host: &mut dyn RestoreHost) { if let Some(h) = HOOKS.get() { (h.flush_undo)(host); } }

pub fn ask_copy(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    if let Some(h) = HOOKS.get() { (h.ask_copy)(host, server, id); return; }
    if !host.persists() || host.has_transcript(id) { return; }
    let norm = host.normalize_peer_key(server);
    enqueue_work(PendingCopiesWork::AskCopy { window: host.window_id().to_owned(), server: norm, id: id.to_owned() }, true, host.clock());
}

pub(crate) fn poll_copies(host: &mut dyn RestoreHost, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() { return (h.poll_copies)(host, tx); }
    let r = host.restore();
    match r.preview_debounce.get().due().filter(|&u| u.is_finite() && u > host.clock() + 1e-9) {
        Some(at) => arm_cell(&r.copies.armed_wake, tx, crate::copies::COPIES_WAKE_KEY, at),
        None => cancel_cell(&r.copies.armed_wake, tx, crate::copies::COPIES_WAKE_KEY),
    }
    if let Some(id) = host.active_session_id() && !host.has_transcript(id) && let RestoreRoute::Session { server, id } = host.route() && host.same_peer_key(&server, &host.active_server()) {
        ask_copy(host, &server, &id);
    }
    false
}

pub(crate) fn copy_due(host: &dyn RestoreHost, server: &ServerKey, id: &str, msg_stamp: u64, sync: bool) -> bool {
    if let Some(h) = HOOKS.get() { return (h.copy_due)(host, server, id, msg_stamp, sync); }
    if !host.persists() || CLOSED.get() || SUPPRESSED.get() { return false; }
    let norm = host.normalize_peer_key(server);
    enqueue_work(PendingCopiesWork::CopyDue { window: host.window_id().to_owned(), server: norm, id: id.to_owned() }, true, host.clock());
    false
}

pub(crate) fn queue_encode(host: &mut dyn RestoreHost, server: ServerKey, id: String, msg_stamp: u64, messages: Arc<[Message]>) {
    if let Some(h) = HOOKS.get() { (h.queue_encode)(host, server, id, msg_stamp, messages); return; }
    if !host.persists() || CLOSED.get() || SUPPRESSED.get() { return; }
    let norm = host.normalize_peer_key(&server);
    enqueue_work(PendingCopiesWork::CopyDue { window: host.window_id().to_owned(), server: norm, id }, true, host.clock());
}

pub fn arm_undo_settle(r: &Restore, window_id: &str, server: &ServerKey, composer: &TextEdit, composer_version: u64, now: f64, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() { (h.arm_undo_settle)(r, window_id, server, composer, composer_version, now, tx); return; }
    if CLOSED.get() || is_stale() || window_id.is_empty() || composer.is_secure() { r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
    let Some(key) = r.shown.as_deref().filter(|_| composer.history_len() != (0, 0)) else {
        clear_unloaded_undo_for(window_id);
        r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        return;
    };
    if SUPPRESSED.get() { r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
    if LOAD_STATE.get() == LoadState::Loading || LOAD_REQ.get() || !now.is_finite() {
        queue_undo_while_loading(window_id, key, shown_tab_encoded(r, key, server), composer_version, now, false, !now.is_finite());
        r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        return;
    }
    if RETRY_BYTES.get() > 0 && retry_blocked_undo(now, window_id, &shown_tab_encoded(r, key, server)) { r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
    let since = UNLOADED_UNDO.with(|c| {
        let mut slot = c.borrow_mut();
        if let Some(u) = slot.as_mut() && u.window == window_id && u.key == key {
            if u.version != composer_version { (u.version, u.since) = (composer_version, now); }
            u.touch_seq = next_undo_seq();
            return u.since;
        }
        *slot = Some(UnloadedUndoSettle { window: window_id.to_owned(), key: key.to_owned(), tab_encoded: shown_tab_encoded(r, key, server), version: composer_version, since: now, touch_seq: next_undo_seq() });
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
        if SUPPRESSED.get() { host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
        let version = host.composer_version();
        if LOAD_STATE.get() == LoadState::Loading || LOAD_REQ.get() {
            queue_undo_while_loading(window_id, key, tab_encoded, version, now, true, false);
            host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
            return;
        }
        if retry_blocked_undo(now, window_id, &tab_encoded) { host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
        let settled = if !now.is_finite() { clear_unloaded_undo_for(window_id); Ok(None) } else {
            UNLOADED_UNDO.with(|c| {
                let mut slot = c.borrow_mut();
                if let Some(u) = slot.as_mut() && u.window == window_id && u.key == key {
                    if u.version != version { (u.version, u.since) = (version, now); }
                    u.touch_seq = next_undo_seq();
                    if now - u.since + 1e-9 >= UNDO_SETTLE_SECS { let since = u.since; *slot = None; Ok(Some((version, since))) } else { Err(u.since + UNDO_SETTLE_SECS) }
                } else {
                    *slot = Some(UnloadedUndoSettle { window: window_id.to_owned(), key: key.to_owned(), tab_encoded: tab_encoded.clone(), version, since: now, touch_seq: next_undo_seq() });
                    Err(now + UNDO_SETTLE_SECS)
                }
            })
        };
        let settle = match settled { Err(at) => { host.restore().undo.wake.arm_at(tx, RESTORE_UNDO_WAKE_KEY, at); return; } Ok(s) => s };
        host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        enqueue_work(PendingCopiesWork::PollUndo { window: window_id.to_owned(), tab_encoded, key: key.to_owned(), settle, trigger: true, touch_seq: next_undo_seq() }, true, now);
        return;
    }
    clear_unloaded_undo_for(window_id);
    host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
    if !host.storage_is_ready() || SUPPRESSED.get() || retry_blocked_undo(now, window_id, &tab_encoded) { return; }
    let draft_tab = crate::draft_tab_key(host, key);
    let draft_encoded = draft_tab.encode();
    if LAST_EMPTY_UNDO.with(|c| c.borrow().as_ref().is_some_and(|e| e.window == window_id && e.key == key && e.tab_encoded == draft_encoded)) { return; }
    match host.storage_doc(&crate::undo::undo_document(window_id, &draft_tab)) {
        Lookup::Ready(None) => LAST_EMPTY_UNDO.with(|c| *c.borrow_mut() = Some(EmptyUndoKey { window: window_id.to_owned(), key: key.to_owned(), tab_encoded: draft_encoded })),
        Lookup::Ready(Some(_)) | Lookup::Pending => enqueue_work(PendingCopiesWork::PollUndo { window: window_id.to_owned(), tab_encoded, key: key.to_owned(), settle: None, trigger: true, touch_seq: next_undo_seq() }, true, now),
    }
}

pub(crate) fn forget_undo(host: &mut dyn RestoreHost, tab: &TabKey) {
    if let Some(h) = HOOKS.get() { (h.forget_undo)(host, tab); return; }
    let window_id = host.window_id().to_owned();
    let tab_encoded = tab.encode();
    let tab_id = match tab { TabKey::Draft(id) => id.as_str(), TabKey::Session { session_id, .. } => session_id.as_str() };
    if !window_id.is_empty() { host.storage_set_doc(&crate::undo::undo_document(&window_id, tab), None); }
    UNLOADED_UNDO.with(|c| { let mut s = c.borrow_mut(); if s.as_ref().is_some_and(|u| u.window == window_id && (u.tab_encoded == tab_encoded || u.key == tab_id)) { *s = None; } });
    LAST_EMPTY_UNDO.with(|c| { let mut s = c.borrow_mut(); if s.as_ref().is_some_and(|e| e.window == window_id && (e.tab_encoded == tab_encoded || e.key == tab_id)) { *s = None; } });
    remove_retry_key(RetryKeyRef::Undo { window: &window_id, tab_encoded: &tab_encoded });
    enqueue_work(PendingCopiesWork::ForgetUndo { window: window_id, tab: tab.clone(), tab_encoded }, false, 0.0);
}
