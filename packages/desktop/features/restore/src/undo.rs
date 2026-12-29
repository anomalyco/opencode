//! The shown draft's undo history, kept past a quit, a crash or a kill, as its words already
//! are. Its own document per draft (`<window>:undo:<tab key>`), apart from the draft's, so a
//! keystroke still writes only the draft's words: changes to text or step counts (never pure
//! caret or selection moves) are debounced until editing holds still for [`SETTLE`], or flushed
//! immediately when switching away to another draft/tab. A kill mid-typing keeps the history as
//! it stood at its last write; the words typed after it come back with the draft, and the first
//! undo takes them back to where that history stood (`TextEdit::restore_history_json`).
//!
//! What's kept: the newest [`STEPS`] steps (and redo), at most [`BYTES`] of document between
//! them, for as long as the draft is kept. A draft that's sent, emptied or dropped takes its
//! history with it. A closed tab or window keeps its draft's words for reopening, and its
//! history only for the rest of the run.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::servers::{ServerKey, TabKey};
use opencode_storage::Lookup;
use rune::Tx;

use crate::RestoreHost;
use crate::places::{Settle, SettleEffect, SettleEvent};
#[cfg(not(target_arch = "wasm32"))] use self::undo_document as undo_doc_key;
#[cfg(not(target_arch = "wasm32"))] use crate::draft_tab_key;
#[cfg(not(target_arch = "wasm32"))] use crate::state::digest_str;
#[cfg(target_arch = "wasm32")] use crate::copies_bridge::{digest_str, draft_tab_key, undo_document as undo_doc_key};
use crate::state::Digest;
use crate::wake::{ArmedWake, RESTORE_UNDO_WAKE_KEY};

/// How many undo steps are kept per draft.
const STEPS: usize = 32;
/// How much document the kept steps may hold between them (each is the text before and after).
const BYTES: usize = 64 * 1024;
/// How long edits hold still before the history is written.
const SETTLE: f64 = 10.0;

type JsonFingerprint = (usize, u64, u64);
type DoneHistory = (String, u64, Option<(String, JsonFingerprint)>);

fn json_fingerprint(s: &str) -> JsonFingerprint {
    let mut h = DefaultHasher::new();
    s.as_bytes().hash(&mut h);
    let lo = h.finish();
    1u8.hash(&mut h);
    let hi = h.finish();
    (s.len(), lo, hi)
}

fn serialize_history(edit: &rune::TextEdit) -> Option<(String, JsonFingerprint)> {
    edit.history_json(STEPS, BYTES).map(|v| {
        let s = v.to_string();
        let fp = json_fingerprint(&s);
        (s, fp)
    })
}

fn store_history_sync(
    host: &mut dyn RestoreHost,
    key: String,
    doc: String,
    len: (usize, usize),
    print: u64,
    value: Option<(String, JsonFingerprint)>,
) {
    let payload = {
        let undo = &mut host.restore_mut().undo;
        undo.sent.remove(&doc);
        undo.drafts.insert(key, Draft::Written { len, print });
        undo.candidate.get_mut().clear();
        match value {
            Some((json, fp)) if undo.written_fp.get(&doc) != Some(&fp) => {
                undo.written_fp.insert(doc.clone(), fp);
                Some(Some(json))
            }
            None if undo.written_fp.remove(&doc).is_some() => Some(None),
            _ => None,
        }
    };
    if let Some(payload) = payload {
        host.storage_set_doc(&doc, payload);
    }
}

/// Per-draft undo-history load and persistence state.
/// Absence from [`Kept::drafts`] means the draft's stored history has not been asked of disk yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Draft {
    /// Disk load requested; waiting for storage to populate the document.
    Asked,
    /// Restored for this run with nothing written yet (equivalent to an empty history).
    Empty,
    /// Restored and synced with the last write's step counts and print id.
    Written { len: (usize, usize), print: u64 },
}

/// Debounced pending undo snapshot waiting for edits to hold still for [`SETTLE`].
#[derive(Default)]
struct UndoCandidate {
    /// The shown draft's change waiting to hold still, and since when.
    settle: Settle<(String, u64)>,
    /// Exact undo document key captured while `settle`'s draft was shown, so cross-server
    /// or child-session tab switches flush to the right document key.
    doc: Option<String>,
    /// Composer `Tracked` version whose full-text digest was deferred by [`arm_undo_settle`].
    deferred_version: Option<u64>,
}

impl UndoCandidate {
    fn clear(&mut self) {
        self.settle.step(SettleEvent::Matched);
        self.doc = None;
        self.deferred_version = None;
    }
}

/// What each draft's history was last written as, and the change waiting to hold still.
#[derive(Default)]
pub struct Kept {
    /// Per draft: load/restore status and the last written step counts and print.
    drafts: HashMap<String, Draft>,
    /// Pending undo settle state and captured document key; interior-mutable so sliding the
    /// 10 s settle deadline on keystrokes reads `host.restore()` and never bumps `RESTORE`
    /// until an undo snapshot actually saves.
    candidate: RefCell<UndoCandidate>,
    /// Per undo document: content fingerprint of the last non-empty JSON loaded or written,
    /// skipping redundant `storage_set_doc` calls when serialized history is unchanged.
    written_fp: HashMap<String, JsonFingerprint>,
    /// What the shown draft's print was last taken from (`print`); interior-mutable so
    /// keystrokes and caret moves never bump the `RESTORE` tracked slot until an undo save fires.
    print: RefCell<Option<Print>>,
    print_seq: Cell<u64>,
    /// Histories a worker turned into JSON, waiting to be stored: each with the write it was
    /// (`sent`), so one a draft dropped since isn't stored after all.
    done: Arc<Mutex<Vec<DoneHistory>>>,
    /// Lock-free flag set after pushing into `done`.
    has_done: Arc<AtomicBool>,
    /// Per undo document: the newest write sent to a worker and not stored yet.
    sent: HashMap<String, u64>,
    writes: u64,
    /// Per-window keyed wake shadows (inline on `Restore.undo`: zero `RESTORE` bumps or TLS).
    pub(crate) wake: ArmedWake,
    pub(crate) persist_wake: ArmedWake,
    pub(crate) route_draft_wake: ArmedWake,
}

impl Kept {
    /// Approximate heap bytes retained by draft undo tracking and pending worker output.
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .drafts
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<Draft>() + 1)
            .saturating_add(
                self.written_fp
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<JsonFingerprint>() + 1),
            )
            .saturating_add(
                self.sent
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<u64>() + 1),
            );
        if let Ok(cand) = self.candidate.try_borrow() {
            total = total.saturating_add(cand.doc.as_ref().map_or(0, String::capacity));
            if let Settle::Waiting { value: (k, _), .. } = &cand.settle {
                total = total.saturating_add(k.capacity());
            }
        }
        for k in self.drafts.keys() {
            total = total.saturating_add(k.capacity());
        }
        for k in self.written_fp.keys() {
            total = total.saturating_add(k.capacity());
        }
        for k in self.sent.keys() {
            total = total.saturating_add(k.capacity());
        }
        let print = self.print.try_borrow();
        if let Ok(p) = print
            && let Some(pr) = p.as_ref()
        {
            total = total.saturating_add(pr.key.capacity());
        }
        let done = self.done.try_lock();
        if let Ok(done) = done {
            total = total.saturating_add(done.capacity().saturating_mul(size_of::<DoneHistory>()));
            for (doc, _, val) in done.iter() {
                total = total
                    .saturating_add(doc.capacity())
                    .saturating_add(val.as_ref().map_or(0, |(s, _)| s.capacity()));
            }
        }
        total
    }

    pub(crate) fn has_slack(&self) -> bool {
        crate::state::map_has_slack(&self.drafts)
            || crate::state::map_has_slack(&self.written_fp)
            || crate::state::map_has_slack(&self.sent)
    }

    pub(crate) fn shrink_slack(&mut self) -> bool {
        crate::state::shrink_map_2x(&mut self.drafts)
            | crate::state::shrink_map_2x(&mut self.written_fp)
            | crate::state::shrink_map_2x(&mut self.sent)
    }
}

/// The shown draft as its print was last taken: a new print only when its step counts or words
/// differ (caret/selection moves are ignored). The field's `Tracked` version says when to look
/// at all, so a frame that wrote nothing to it compares nothing, and one that did compares its
/// 128-bit digest (`Digest`) without cloning `composer.text` on every keystroke.
struct Print {
    key: String,
    version: u64,
    len: (usize, usize),
    text_digest: Digest,
    id: u64,
}

/// Seeds an idle undo settle candidate from the pre-load `copies_bridge` timestamp so the first
/// undo write persists after the original 10 s settle (or remaining delta) instead of waiting a
/// second 10 s once `restore_copies` finishes loading.
#[cfg(target_arch = "wasm32")]
pub(crate) fn seed_candidate(host: &dyn RestoreHost, key: &str, version: u64, since: f64) {
    if !since.is_finite() { return; }
    let mut cand = host.restore().undo.candidate.borrow_mut();
    if cand.settle.is_idle() {
        cand.settle = Settle::Waiting { value: (key.to_owned(), 0), since };
        cand.doc = None;
        cand.deferred_version = Some(version);
    }
}

/// Each poll: the shown draft's stored history is taken back once, a previously shown draft's
/// pending undo write is flushed immediately after switching tabs, and active edits write once
/// they hold still for [`SETTLE`].
pub fn poll_undo(host: &mut dyn RestoreHost, now: f64, tx: &mut Tx) {
    store_done_histories(host);
    if !host.persists() || host.window_id().is_empty() {
        host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        return;
    }
    flush_parked_candidate(host);
    // Borrowed O(1) fast path shared with `arm_undo_settle` before cloning `shown` or hashing text.
    match check_undo_fast(host.restore(), host.window_id(), host.composer(), host.composer_version(), now, false) {
        UndoFast::Skip => { host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
        UndoFast::Clear => { let u = &host.restore().undo; u.candidate.borrow_mut().clear(); u.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
        UndoFast::WakeAt(at) => { host.restore().undo.wake.arm_at(tx, RESTORE_UNDO_WAKE_KEY, at); return; }
        UndoFast::NeedsPoll | UndoFast::Changed => {}
    }
    let Some(key) = host.restore().shown.clone() else {
        host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        return;
    };
    let restored = matches!(host.restore().undo.drafts.get(&key), Some(Draft::Empty | Draft::Written { .. }));
    if !restored {
        let doc = undo_doc_key(host.window_id(), &draft_tab_key(host, &key));
        if !take_back_history(host, &key, &doc) {
            host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
            return;
        }
    }
    let len = host.composer().history_len();
    let mut p = print(host, &key);
    let mut unchanged = match host.restore().undo.drafts.get(&key).copied() {
        Some(Draft::Written { len: written_len, print: written_print }) => {
            written_print == p || (len == (0, 0) && written_len == (0, 0))
        }
        // A draft with nothing stored has written an empty history.
        Some(Draft::Empty | Draft::Asked) | None => len == (0, 0),
    };
    if unchanged && is_deferred_for(host, &key) && len != (0, 0) {
        let doc = undo_doc_key(host.window_id(), &draft_tab_key(host, &key));
        let undo = &host.restore().undo;
        let same_fp = !undo.sent.contains_key(&doc)
            && serialize_history(host.composer()).map(|(_, fp)| fp) == undo.written_fp.get(&doc).copied();
        if !same_fp {
            p = bump_print_id(host, &key);
            unchanged = false;
        }
    }
    if unchanged {
        // Written only when it holds one: interior-mutable so clearing never bumps `RESTORE`.
        let undo = &host.restore().undo;
        let mut cand = undo.candidate.borrow_mut();
        if !cand.settle.is_idle() {
            cand.clear();
        }
        undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY);
        return;
    }
    // Debounce all undo mutations (including step closes such as backspace/paste/undo/redo)
    // through `SETTLE`; switching away from the tab flushes the parked editor immediately.
    if let Some(at) = host.restore().undo.candidate.borrow().settle.wake_if(|(k, pr)| *k == key && *pr == p, now, SETTLE) {
        host.restore().undo.wake.arm_at(tx, RESTORE_UNDO_WAKE_KEY, at);
        return;
    }
    let version = host.composer_version();
    let (effect, need_doc) = {
        let mut cand = host.restore().undo.candidate.borrow_mut();
        let cand = &mut *cand;
        if cand.deferred_version.take() == Some(version)
            && let Settle::Waiting { value: (k, pr), .. } = &mut cand.settle
            && *k == key
        {
            *pr = p;
        }
        let same_key = matches!(&cand.settle, Settle::Waiting { value: (k, _), .. } if *k == key);
        let effect = cand.settle.step(SettleEvent::Changed { value: (key.clone(), p), now, delay: SETTLE });
        (effect, !same_key || cand.doc.is_none())
    };
    match effect {
        SettleEffect::Ready(_) => host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY),
        SettleEffect::WakeAt(at) => {
            if need_doc {
                let doc = undo_doc_key(host.window_id(), &draft_tab_key(host, &key));
                host.restore().undo.candidate.borrow_mut().doc = Some(doc);
            }
            host.restore().undo.wake.arm_at(tx, RESTORE_UNDO_WAKE_KEY, at);
            return;
        }
        SettleEffect::None => { host.restore().undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
    }
    let doc = undo_doc_key(host.window_id(), &draft_tab_key(host, &key));
    let edit = host.composer().clone();
    queue_write(host, key, doc, len, p, edit);
}

/// Takes a pending debounced undo snapshot after `show_draft` parks that draft on tab/route
/// switch, using the document key captured while the draft was shown.
fn take_parked_candidate(host: &dyn RestoreHost) -> Option<(String, u64, String, rune::TextEdit)> {
    let r = host.restore();
    let (prev_key, prev_print, doc) = {
        let mut cand = r.undo.candidate.borrow_mut();
        let parked = matches!(
            &cand.settle,
            Settle::Waiting { value: (prev_key, _), .. }
                if r.shown.as_deref() != Some(prev_key.as_str())
        );
        if !parked {
            return None;
        }
        let Settle::Waiting { value: (prev_key, prev_print), .. } = std::mem::take(&mut cand.settle) else {
            return None;
        };
        cand.deferred_version = None;
        (prev_key, prev_print, cand.doc.take())
    };
    let state = r.undo.drafts.get(&prev_key).copied();
    let (doc, edit) = doc
        .zip(r.edits.get(&prev_key).filter(|e| !e.is_secure()).cloned())
        .filter(|(_, edit)| match state {
            Some(Draft::Empty) => edit.history_len() != (0, 0),
            Some(Draft::Written { len: wl, .. }) => edit.history_len() != (0, 0) || wl != (0, 0),
            Some(Draft::Asked) | None => false,
        })?;
    Some((prev_key, prev_print, doc, edit))
}

fn flush_parked_candidate(host: &mut dyn RestoreHost) {
    if let Some((prev_key, prev_print, doc, edit)) = take_parked_candidate(host) {
        let len = edit.history_len();
        queue_write(host, prev_key, doc, len, prev_print, edit);
    }
}

/// Synchronously drains completed undo workers and persists any pending or in-flight undo
/// snapshot for window close and app quit (no-op when unchanged).
pub fn flush_undo(host: &mut dyn RestoreHost) {
    store_done_histories(host);
    if !host.persists() || host.window_id().is_empty() {
        return;
    }
    if let Some((prev_key, prev_print, doc, edit)) = take_parked_candidate(host) {
        let len = edit.history_len();
        let value = serialize_history(&edit);
        store_history_sync(host, prev_key, doc, len, prev_print, value);
    }
    if host.composer().is_secure() {
        return;
    }
    let Some(key) = host.restore().shown.clone() else { return };
    let state = host.restore().undo.drafts.get(&key).copied();
    if !matches!(state, Some(Draft::Empty | Draft::Written { .. })) {
        return;
    }
    let len = host.composer().history_len();
    let p = print(host, &key);
    let unchanged = !is_deferred_for(host, &key)
        && match state {
            Some(Draft::Written { len: wl, print: wp }) => wp == p || (len == (0, 0) && wl == (0, 0)),
            Some(Draft::Empty) => len == (0, 0),
            _ => true,
        };
    if unchanged && host.restore().undo.sent.is_empty() {
        let mut cand = host.restore().undo.candidate.borrow_mut();
        if !cand.settle.is_idle() {
            cand.clear();
        }
        return;
    }
    let doc = undo_doc_key(host.window_id(), &draft_tab_key(host, &key));
    if unchanged && !host.restore().undo.sent.contains_key(&doc) {
        let mut cand = host.restore().undo.candidate.borrow_mut();
        if !cand.settle.is_idle() {
            cand.clear();
        }
        return;
    }
    let value = serialize_history(host.composer());
    store_history_sync(host, key, doc, len, p, value);
}

/// Serializes `edit`'s bounded undo history off the UI thread and tracks it as in-flight.
fn queue_write(host: &mut dyn RestoreHost, key: String, doc: String, len: (usize, usize), print: u64, edit: rune::TextEdit) {
    // The JSON (the document, and the newest step however large) is made on a worker: a
    // 1.7 MB paste's history took 2-3 ms of the frame that closed its step. The field's copy
    // shares its steps, so only its words are copied here.
    let waker = host.waker();
    let (write, done, has_done) = {
        let kept = &mut host.restore_mut().undo;
        kept.writes += 1;
        let write = kept.writes;
        kept.sent.insert(doc.clone(), write);
        kept.drafts.insert(key, Draft::Written { len, print });
        kept.candidate.get_mut().clear();
        (write, kept.done.clone(), kept.has_done.clone())
    };
    host.run_background(Box::new(move || {
        let value = serialize_history(&edit);
        if let Ok(mut d) = done.lock() {
            d.push((doc, write, value));
        }
        has_done.store(true, Ordering::Release);
        if let Some(w) = waker {
            w();
        }
    }));
}

/// Stores the histories workers finished, each unless its draft was dropped, written again
/// since it was sent, or produced the exact same serialized JSON fingerprint already stored.
fn store_done_histories(host: &mut dyn RestoreHost) {
    let has_done = &host.restore().undo.has_done;
    if !has_done.load(Ordering::Acquire) || !has_done.swap(false, Ordering::AcqRel) {
        return;
    }
    let done = std::mem::take(&mut *host.restore().undo.done.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    if done.is_empty() {
        return;
    }
    for (doc, write, value) in done {
        let to_store = if host.restore().undo.sent.get(&doc) == Some(&write) {
            let undo = &mut host.restore_mut().undo;
            undo.sent.remove(&doc);
            match value {
                Some((json, fp)) if undo.written_fp.get(&doc) != Some(&fp) => {
                    undo.written_fp.insert(doc.clone(), fp);
                    Some(Some(json))
                }
                None if undo.written_fp.remove(&doc).is_some() => Some(None),
                _ => None,
            }
        } else {
            None
        };
        if let Some(payload) = to_store {
            host.storage_set_doc(&doc, payload);
        }
    }
}

fn is_deferred_for(host: &dyn RestoreHost, key: &str) -> bool {
    let cand = host.restore().undo.candidate.borrow();
    cand.deferred_version.is_some()
        && matches!(&cand.settle, Settle::Waiting { value: (k, _), .. } if k.as_str() == key)
}

fn bump_print_id(host: &dyn RestoreHost, key: &str) -> u64 {
    let kept = &host.restore().undo;
    let id = kept.print_seq.get() + 1;
    kept.print_seq.set(id);
    if let Some(p) = kept.print.borrow_mut().as_mut().filter(|p| p.key == key) {
        p.id = id;
    }
    id
}

fn shown_tab_key(r: &crate::Restore, key: &str, server: &ServerKey) -> TabKey {
    if key.starts_with("draft_") {
        TabKey::draft(key)
    } else {
        TabKey::session(r.shown_server.clone().unwrap_or_else(|| server.clone()), key)
    }
}

/// Outcome of the O(1) zero-hashing check shared by [`poll_undo`] and [`arm_undo_settle`].
enum UndoFast { Skip, Clear, WakeAt(f64), NeedsPoll, Changed }

fn check_undo_fast(
    r: &crate::Restore,
    window_id: &str,
    composer: &rune::TextEdit,
    version: u64,
    now: f64,
    skip_asked: bool,
) -> UndoFast {
    if window_id.is_empty() || composer.is_secure() {
        return UndoFast::Skip;
    }
    let Some(key) = r.shown.as_deref() else { return UndoFast::Skip };
    let cand = r.undo.candidate.borrow();
    if matches!(&cand.settle, Settle::Waiting { value: (prev, _), .. } if prev.as_str() != key) {
        return UndoFast::NeedsPoll;
    }
    let state = r.undo.drafts.get(key).copied();
    match state {
        Some(Draft::Asked) if skip_asked => return UndoFast::Skip,
        None | Some(Draft::Asked) => return UndoFast::NeedsPoll,
        Some(Draft::Empty | Draft::Written { .. }) => {}
    }
    if composer.history_len() == (0, 0)
        && matches!(state, Some(Draft::Empty | Draft::Written { len: (0, 0), .. }))
    {
        return if cand.settle.is_idle() { UndoFast::Skip } else { UndoFast::Clear };
    }
    if cand.deferred_version == Some(version) {
        return cand.settle.wake_if(|(k, _)| k.as_str() == key, now, SETTLE)
            .map_or(UndoFast::NeedsPoll, UndoFast::WakeAt);
    }
    if cand.deferred_version.is_none()
        && let Some(pid) = r.undo.print.borrow().as_ref().filter(|p| p.key == key && p.version == version).map(|p| p.id)
    {
        if matches!(state, Some(Draft::Written { print: wp, .. }) if wp == pid) && cand.settle.is_idle() {
            return UndoFast::Skip;
        }
        return cand.settle.wake_if(|(k, pr)| k.as_str() == key && *pr == pid, now, SETTLE)
            .map_or(UndoFast::NeedsPoll, UndoFast::WakeAt);
    }
    UndoFast::Changed
}

/// Arms or slides the [`SETTLE`] undo-history deadline in O(1) from `composer_version` without
/// hashing `composer.text`, reading `Tracked` cells, or requesting a same-frame poll.
/// Full-text digesting runs lazily in [`poll_undo`] / [`flush_undo`] when settling or switching.
pub fn arm_undo_settle(
    r: &crate::Restore,
    window_id: &str,
    server: &ServerKey,
    composer: &rune::TextEdit,
    composer_version: u64,
    now: f64,
    tx: &mut Tx,
) {
    match check_undo_fast(r, window_id, composer, composer_version, now, true) {
        UndoFast::Skip => { if r.undo.candidate.borrow().settle.is_idle() { r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); } return; }
        UndoFast::WakeAt(at) => { r.undo.wake.arm_at(tx, RESTORE_UNDO_WAKE_KEY, at); return; }
        UndoFast::Clear => { r.undo.candidate.borrow_mut().clear(); r.undo.wake.cancel(tx, RESTORE_UNDO_WAKE_KEY); return; }
        UndoFast::NeedsPoll => { r.undo.wake.arm_immediate(tx, RESTORE_UNDO_WAKE_KEY); return; }
        UndoFast::Changed => {}
    }
    if !now.is_finite() { r.undo.wake.arm_immediate(tx, RESTORE_UNDO_WAKE_KEY); return; }
    let Some(key) = r.shown.as_deref() else { return };
    {
        let mut cand = r.undo.candidate.borrow_mut();
        let cand = &mut *cand;
        match &mut cand.settle {
            Settle::Waiting { value: (k, pr), since } if k.as_str() == key => {
                *pr = 0;
                *since = now;
                if cand.doc.is_none() {
                    cand.doc = Some(undo_doc_key(window_id, &shown_tab_key(r, key, server)));
                }
            }
            _ => {
                cand.settle = Settle::Waiting { value: (key.to_owned(), 0), since: now };
                cand.doc = Some(undo_doc_key(window_id, &shown_tab_key(r, key, server)));
            }
        }
        cand.deferred_version = Some(composer_version);
    }
    r.undo.wake.arm_at(tx, RESTORE_UNDO_WAKE_KEY, now + SETTLE);
}

/// The shown draft's print: the same while its step counts and words are.
fn print(host: &dyn RestoreHost, key: &str) -> u64 {
    let version = host.composer_version();
    let composer = host.composer();
    let len = composer.history_len();
    let kept = &host.restore().undo;
    let mut slot = kept.print.borrow_mut();
    if let Some(p) = slot.as_mut()
        && p.key == key
        && p.version == version
    {
        return p.id;
    }
    let text_digest = digest_str(&composer.text);
    if let Some(p) = slot.as_mut()
        && p.key == key
        && p.len == len
        && p.text_digest == text_digest
    {
        p.version = version;
        return p.id;
    }
    let id = kept.print_seq.get() + 1;
    kept.print_seq.set(id);
    if let Some(p) = slot.as_mut() {
        if p.key != key {
            p.key.clear();
            p.key.push_str(key);
        }
        p.version = version;
        p.len = len;
        p.text_digest = text_digest;
        p.id = id;
    } else {
        *slot = Some(Print { key: key.to_owned(), version, len, text_digest, id });
    }
    id
}

/// The shown draft's stored history, into its field once it's read; false while it's still
/// on its way from the disk.
fn take_back_history(host: &mut dyn RestoreHost, key: &str, doc: &str) -> bool {
    let stored = match host.storage_doc(doc) {
        Lookup::Ready(text) => text,
        Lookup::Pending => {
            // Asked of the disk once the storage is open (before, a load goes nowhere).
            if host.storage_is_ready()
                && !matches!(host.restore().undo.drafts.get(key), Some(Draft::Asked))
                && let Some(w) = host.waker()
            {
                host.restore_mut().undo.drafts.insert(key.to_owned(), Draft::Asked);
                host.storage_load_docs(&[doc], Box::new(move || w()));
            }
            return false;
        }
    };
    // Only into a field that has no history of its own yet this run.
    if let Some(v) = stored.as_deref().and_then(|t| rune::rune_json::parse_owned(t).ok())
        && host.composer().history_len() == (0, 0)
    {
        host.composer_mut().restore_history_json(&v);
    }
    let fp = stored.as_deref().map(json_fingerprint);
    let state = if stored.is_some() {
        let p = print(host, key);
        let len = host.composer().history_len();
        Draft::Written { len, print: p }
    } else {
        Draft::Empty
    };
    let undo = &mut host.restore_mut().undo;
    match fp {
        Some(fp) => {
            undo.written_fp.insert(doc.to_owned(), fp);
        }
        None => {
            undo.written_fp.remove(doc);
        }
    }
    undo.drafts.insert(key.to_owned(), state);
    true
}

/// Draft `tab`'s history goes with it.
pub(crate) fn forget_undo(host: &mut dyn RestoreHost, tab: &TabKey) {
    let window_id = host.window_id();
    if !window_id.is_empty() {
        let doc = undo_doc_key(window_id, tab);
        // A write a worker still holds isn't stored after this.
        let undo = &mut host.restore_mut().undo;
        undo.sent.remove(&doc);
        undo.written_fp.remove(&doc);
        let cand = undo.candidate.get_mut();
        if cand.doc.as_deref() == Some(doc.as_str()) {
            cand.clear();
        }
        host.storage_set_doc(&doc, None);
    }
    let encoded = tab.encode();
    let keys: Vec<String> = host.restore().undo.drafts.keys().cloned().collect();
    let gone: Vec<String> = keys.into_iter().filter(|k| draft_tab_key(host, k).encode() == encoded).collect();
    if !gone.is_empty() {
        let undo = &mut host.restore_mut().undo;
        for k in &gone {
            undo.drafts.remove(k);
        }
        let cand = undo.candidate.get_mut();
        if matches!(&cand.settle, Settle::Waiting { value: (ck, _), .. } if gone.iter().any(|k| k == ck)) {
            cand.clear();
        }
    }
}

/// The document window `window`'s draft for `tab` keeps its undo history in.
pub fn undo_document(window: &str, tab: &TabKey) -> String {
    format!("{}:undo:{}", opencode_storage::window_namespace(window), tab.encode())
}
