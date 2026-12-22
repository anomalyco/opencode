//! Safe `Copy` function-pointer hook table, load-state tracking, and unloaded placeholders for the
//! lazy `workspace_diff` WebAssembly split chunk (`DiffViewer`, `DiffRowRenderer`, `DiffOverview`,
//! `DiffSyntax`, and `DiffFind`).
//!
//! Compiled strictly under `target_arch = "wasm32"` (`opencode-code-view` has no `build.rs`
//! check-cfg for split web builds). Native builds bypass this module completely with direct calls.
//! `opencode-desktop` invokes [`install_eager`] synchronously before Frame 0 on unsplit `wasm32`
//! builds and invokes [`install_hooks`] exclusively inside its lazy `workspace_diff` chunk loader
//! on split builds, keeping `workspace_code.wasm` free of static edges into the split diff bodies.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tracked, Tx, col, el, row, text};
use rune_kit::diff::{DiffMode, FileDiff, LineKind, LineRef, Mark, Side};

use super::find::DiffFind;
use super::highlight::{
    ACTIVE_FULL_TEXT_BYTES, DiffSyntax, DiffSyntaxData, MAX_FULL_TEXT_BYTES, SharedLines,
    attach_pending_source, source_fingerprint,
};
use super::overview::DiffOverview;
use super::state::{DiffDocState, ExpandMode};
use super::view::{
    DiffRowRenderer, DiffViewer, prefixed_row_key, row_base_height_impl, row_count_impl,
    row_key_into_impl,
};
use crate::{HEADER_H, HighlightChunk, LINE_H, NOTE_H, drop_off_ui};

/// Load lifecycle mirrored from `opencode-desktop`'s `workspace_diff` split loader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorkspaceDiffLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type BuildDiffFn = fn(&mut dyn Any, &dyn Any, &Pal) -> El;
type NarrowRowFn = fn(&dyn Any, &dyn Any, usize) -> El;
type RowKeyIntoFn = for<'a, 'b> fn(&'a DiffDocState, usize, &'b mut [u8; 32]) -> Option<&'b str>;
type FindMarksFn = fn(&DiffDocState, usize, LineRef) -> Vec<(Range<usize>, Mark)>;
type AttachSharedTextFn = fn(&mut DiffDocState, usize, Arc<str>, Option<usize>) -> bool;
type DataSourceTextFn = fn(&DiffSyntaxData, usize) -> Option<&Arc<str>>;
type ExtractSourcesFn = fn(&mut DiffSyntaxData, &[FileDiff], Option<usize>, usize);
type DataPrewarmFn = fn(&mut DiffSyntaxData, &[FileDiff], Option<usize>);
type AttachedTextsFn = fn(&DiffSyntaxData) -> Vec<(usize, Arc<str>)>;
type AttachedMatchesFn = fn(&DiffSyntax, &DiffSyntaxData, Option<usize>, bool) -> bool;
type ChunkOfFn = fn(&DiffSyntax, usize, Side, u32) -> Option<Arc<HighlightChunk>>;

#[derive(Clone, Copy)]
struct WorkspaceDiffHooks {
    build_diff: BuildDiffFn,
    narrow_row: NarrowRowFn,
    row_count: fn(&DiffDocState) -> usize,
    row_key_into: RowKeyIntoFn,
    row_base_height: fn(&DiffDocState, usize) -> f32,
    overview_clear: fn(&mut DiffOverview),
    overview_estimated_bytes: fn(&DiffOverview) -> usize,
    find_estimated_bytes: fn(&DiffFind) -> usize,
    find_step: fn(&mut DiffDocState, bool, &mut Tx),
    find_marks: FindMarksFn,
    find_refind: fn(&mut DiffDocState),
    trim_inactive_full_texts: fn(&mut DiffDocState, usize) -> bool,
    show_only: fn(&mut DiffDocState, Option<usize>),
    attach_shared_text: AttachSharedTextFn,
    poll_highlights: fn(&mut DiffDocState) -> bool,
    data_source_text: DataSourceTextFn,
    data_attached_bytes: fn(&DiffSyntaxData) -> usize,
    data_extract_sources: ExtractSourcesFn,
    data_attach_prepared_single: fn(&mut DiffSyntaxData, Arc<str>),
    data_prewarm: DataPrewarmFn,
    data_attached_texts: AttachedTextsFn,
    syntax_materialize: fn(&DiffSyntax),
    syntax_has_pending: fn(&DiffSyntax) -> bool,
    syntax_adopt_attached: fn(&DiffSyntax, DiffSyntaxData),
    syntax_reset: fn(&DiffSyntax, usize),
    syntax_clear_attached: fn(&DiffSyntax),
    syntax_attached_matches: AttachedMatchesFn,
    syntax_chunk_of: ChunkOfFn,
    syntax_chunks_bytes: fn(&DiffSyntax) -> usize,
    syntax_fingerprints_bytes: fn(&DiffSyntax) -> usize,
}

thread_local! {
    static HOOKS: Cell<Option<WorkspaceDiffHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<WorkspaceDiffLoadState> = const { Cell::new(WorkspaceDiffLoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static HOST_WIRE_RECOVERY: Cell<Option<fn(El, bool) -> El>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_FIND: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_NARROW: Cell<bool> = const { Cell::new(false) };
}

fn wire_recovery_for<S: 'static>(btn: El, stale: bool) -> El {
    btn.on_press(move |s: &mut S, tx: &mut Tx| {
        tx.instant();
        if stale {
            if let Some(reload) = HOST_RELOAD.get() { reload(s); }
            return;
        }
        request_retry();
    })
}

/// Registers host wake, stale-build reload, and recovery-button wiring callbacks for host `S`.
pub fn register_host<S: 'static>(wake: fn(), reload: fn(&mut dyn Any)) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
    HOST_WIRE_RECOVERY.set(Some(wire_recovery_for::<S>));
}

/// Updates the mirrored load phase and notifies subscribed diff regions on transitions.
pub fn set_load_state(next: WorkspaceDiffLoadState) {
    if LOAD_STATE.replace(next) != next {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

/// Returns `true` when an initial load or explicit retry request is pending.
pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
/// Drains and returns `(load_requested, retry_requested)` for the host split driver.
pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
/// Returns `true` when at least one unloaded diff placeholder rendered since the last install.
pub fn has_deferred_rendered() -> bool { DEFERRED_RENDERED.get() }
/// Clears transient per-window deferred-render tracking when the host window closes.
pub fn discard_on_close() { DEFERRED_RENDERED.set(false); }
/// Drains and returns whether any `DiffDocState` skipped a `refind()` while unloaded.
pub fn take_deferred_find() -> bool { DEFERRED_FIND.replace(false) }
/// Drains and returns whether any narrow-review row helper or placeholder ran while unloaded.
pub fn take_deferred_narrow() -> bool { DEFERRED_NARROW.replace(false) }

/// Hook-readiness marker (`0` while unloaded, `1` once `workspace_diff` hooks are installed)
/// mixed into narrow virtual-list key/estimate versions without mutating [`DiffDocState`].
#[inline]
pub fn ready_rev() -> u64 { u64::from(HOOKS.get().is_some()) }

/// Runs a deferred `refind()` on `doc` if one was skipped while `workspace_diff` was unloaded.
pub fn flush_deferred_find(doc: &mut DiffDocState) -> bool {
    if !doc.find.deferred_refind { return false; }
    doc.find.deferred_refind = false;
    if !doc.find_open() { return false; }
    find_refind(doc);
    true
}

/// Installs the live `workspace_diff` hook table for host `S` and returns whether any unloaded
/// diff placeholder had been rendered.
pub fn install_hooks<S: 'static>() -> bool {
    HOOKS.set(Some(WorkspaceDiffHooks {
        build_diff: build_diff_hook::<S>,
        narrow_row: narrow_row_hook::<S>,
        row_count: row_count_impl,
        row_key_into: row_key_into_impl,
        row_base_height: row_base_height_impl,
        overview_clear: DiffOverview::clear,
        overview_estimated_bytes: DiffOverview::estimated_bytes,
        find_estimated_bytes: DiffFind::estimated_bytes_impl,
        find_step: DiffDocState::step_find_impl,
        find_marks: DiffDocState::find_marks_impl,
        find_refind: DiffDocState::refind_impl,
        trim_inactive_full_texts: DiffDocState::trim_inactive_full_texts_impl,
        show_only: DiffDocState::show_only_impl,
        attach_shared_text: DiffDocState::attach_shared_text_impl,
        poll_highlights: DiffDocState::poll_highlights_impl,
        data_source_text: DiffSyntaxData::source_text_impl,
        data_attached_bytes: DiffSyntaxData::attached_bytes_impl,
        data_extract_sources: DiffSyntaxData::extract_sources_impl,
        data_attach_prepared_single: DiffSyntaxData::attach_prepared_single_impl,
        data_prewarm: DiffSyntaxData::prewarm_impl,
        data_attached_texts: attached_texts_impl,
        syntax_materialize: materialize_self_impl,
        syntax_has_pending: DiffSyntax::has_pending_impl,
        syntax_adopt_attached: adopt_attached_impl,
        syntax_reset: DiffSyntax::reset_impl,
        syntax_clear_attached: clear_attached_off_ui_impl,
        syntax_attached_matches: DiffSyntax::attached_matches_impl,
        syntax_chunk_of: DiffSyntax::chunk_of_impl,
        syntax_chunks_bytes: DiffSyntax::chunks_bytes_impl,
        syntax_fingerprints_bytes: DiffSyntax::source_fingerprints_bytes_impl,
    }));
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    DEFERRED_RENDERED.replace(false)
}

/// Synchronously installs `workspace_diff` hooks before Frame 0 on unsplit `wasm32` builds.
pub fn install_eager<S: 'static>() {
    let _deferred = install_hooks::<S>();
    set_load_state(WorkspaceDiffLoadState::Ready);
}

// --- Split-chunk-only hook targets (reachable strictly via `install_hooks` or `*_impl`) ---

fn build_diff_hook<S: 'static>(viewer: &mut dyn Any, s: &dyn Any, p: &Pal) -> El {
    let (Some(viewer), Some(s)) = (
        viewer.downcast_mut::<Option<DiffViewer<S>>>().and_then(Option::take),
        s.downcast_ref::<S>(),
    ) else { return col() };
    viewer.build_impl(s, p)
}

fn narrow_row_hook<S: 'static>(renderer: &dyn Any, s: &dyn Any, i: usize) -> El {
    let (Some(r), Some(s)) = (renderer.downcast_ref::<DiffRowRenderer<S>>(), s.downcast_ref::<S>()) else { return el() };
    r.row_impl(s, i)
}

fn attached_texts_impl(d: &DiffSyntaxData) -> Vec<(usize, Arc<str>)> {
    d.attached.iter().map(|(f, s)| (*f, Arc::clone(&s.text))).collect()
}

fn record_fingerprint(d: &mut DiffSyntaxData, f: usize, src: &str) -> usize {
    let (hash, len) = source_fingerprint(src);
    match d.source_fingerprints.binary_search_by_key(&f, |&(k, _, _)| k) {
        Ok(pos) => d.source_fingerprints[pos] = (f, hash, len),
        Err(pos) => d.source_fingerprints.insert(pos, (f, hash, len)),
    }
    len
}

pub(super) fn materialize_pending_impl(d: &mut DiffSyntaxData) {
    if d.pending_texts.is_empty() && d.pending_deferred.is_empty() { return; }
    let (mut evicted_attached, mut evicted_deferred) = (Vec::new(), Vec::new());
    for (f, src) in std::mem::take(&mut d.pending_texts) {
        let _len = record_fingerprint(d, f, &src);
        let lines = SharedLines::new(src);
        attach_pending_source(d, f, lines, &mut evicted_attached, &mut evicted_deferred);
    }
    for (f, src) in std::mem::take(&mut d.pending_deferred) {
        let len = record_fingerprint(d, f, &src);
        if d.attached.contains(f) {
            evicted_deferred.push(src);
            continue;
        }
        if let Some(old) = d.deferred.remove(f) { evicted_deferred.push(old); }
        let total = d.attached.bytes().saturating_add(d.deferred.bytes());
        if total.saturating_add(len) > MAX_FULL_TEXT_BYTES {
            evicted_deferred.push(src);
            continue;
        }
        if let Some(old) = d.deferred.insert(f, src, len) { evicted_deferred.push(old); }
    }
    d.deferred.shrink_if_empty();
    d.source_fingerprints.shrink_to_fit();
    if !evicted_attached.is_empty() || !evicted_deferred.is_empty() {
        drop_off_ui((evicted_attached, evicted_deferred));
    }
}

pub(super) fn materialize_self_impl(syntax: &DiffSyntax) {
    if let Ok(mut g) = syntax.0.try_borrow_mut() { materialize_pending_impl(&mut g.1); }
}

fn adopt_attached_impl(syntax: &DiffSyntax, mut extracted: DiffSyntaxData) {
    materialize_pending_impl(&mut extracted);
    let old = {
        let d = &mut syntax.0.borrow_mut().1;
        d.pending_texts.clear();
        d.pending_deferred.clear();
        std::mem::replace(&mut d.attached, extracted.attached)
    };
    if !old.is_empty() { drop_off_ui(old); }
}

fn clear_attached_off_ui_impl(syntax: &DiffSyntax) {
    let (out, def) = {
        let d = &mut syntax.0.borrow_mut().1;
        let mut def = std::mem::take(&mut d.deferred).into_values();
        def.extend(std::mem::take(&mut d.pending_texts).into_iter().map(|(_, t)| t));
        def.extend(std::mem::take(&mut d.pending_deferred).into_iter().map(|(_, t)| t));
        d.source_fingerprints.clear();
        d.source_fingerprints.shrink_to_fit();
        (std::mem::take(&mut d.attached).into_values(), def)
    };
    if !out.is_empty() || !def.is_empty() { drop_off_ui((out, def)); }
}

// --- Eager dispatchers and unloaded fallbacks (no static edges into split bodies) ---

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if LOAD_STATE.get() == WorkspaceDiffLoadState::Idle && !LOAD_REQ.replace(true) && let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), WorkspaceDiffLoadState::Failed { stale: false }) { return; }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(WorkspaceDiffLoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn defer_load() { subscribe_ready(); DEFERRED_RENDERED.set(true); request_load(); }

pub(super) fn overview_clear(o: &mut DiffOverview) { if let Some(h) = HOOKS.get() { (h.overview_clear)(o); } }
pub(super) fn overview_estimated_bytes(o: &DiffOverview) -> usize { HOOKS.get().map_or(0, |h| (h.overview_estimated_bytes)(o)) }
pub(super) fn find_estimated_bytes(f: &DiffFind) -> usize { HOOKS.get().map_or_else(|| f.input.text.capacity(), |h| (h.find_estimated_bytes)(f)) }
pub(super) fn find_step(doc: &mut DiffDocState, forward: bool, tx: &mut Tx) { if let Some(h) = HOOKS.get() { (h.find_step)(doc, forward, tx); } }
pub(super) fn find_marks(doc: &DiffDocState, f: usize, at: LineRef) -> Vec<(Range<usize>, Mark)> { HOOKS.get().map_or_else(Vec::new, |h| (h.find_marks)(doc, f, at)) }
pub(super) fn trim_inactive_full_texts(doc: &mut DiffDocState, max_bytes: usize) -> bool {
    if let Some(h) = HOOKS.get() { return (h.trim_inactive_full_texts)(doc, max_bytes); }
    trim_inactive_deferred(doc, max_bytes)
}
pub(super) fn poll_highlights(doc: &mut DiffDocState) -> bool { HOOKS.get().is_some_and(|h| (h.poll_highlights)(doc)) }
pub(super) fn syntax_materialize(s: &DiffSyntax) { if let Some(h) = HOOKS.get() { (h.syntax_materialize)(s); } }
pub(super) fn syntax_has_pending(s: &DiffSyntax) -> bool { HOOKS.get().is_some_and(|h| (h.syntax_has_pending)(s)) }
pub(super) fn syntax_reset(s: &DiffSyntax, floor: usize) { if let Some(h) = HOOKS.get() { (h.syntax_reset)(s, floor); } }
pub(super) fn syntax_chunk_of(s: &DiffSyntax, f: usize, side: Side, n: u32) -> Option<Arc<HighlightChunk>> { HOOKS.get().and_then(|h| (h.syntax_chunk_of)(s, f, side, n)) }
pub(super) fn syntax_chunks_bytes(s: &DiffSyntax) -> usize { HOOKS.get().map_or(0, |h| (h.syntax_chunks_bytes)(s)) }
pub(super) fn syntax_fingerprints_bytes(s: &DiffSyntax) -> usize { HOOKS.get().map_or(0, |h| (h.syntax_fingerprints_bytes)(s)) }
pub(super) fn data_prewarm(d: &mut DiffSyntaxData, files: &[FileDiff], only: Option<usize>) { if let Some(h) = HOOKS.get() { (h.data_prewarm)(d, files, only); } }

pub(super) fn find_refind(doc: &mut DiffDocState) {
    if let Some(h) = HOOKS.get() { doc.find.deferred_refind = false; (h.find_refind)(doc); return; }
    let want = doc.find_open() && !doc.find.query_str().is_empty();
    doc.find.deferred_refind = want;
    if want { DEFERRED_FIND.set(true); request_load(); }
}

pub(super) fn show_only(doc: &mut DiffDocState, file: Option<usize>) {
    if let Some(h) = HOOKS.get() { (h.show_only)(doc, file); return; }
    let prev = doc.state.only();
    doc.state.show_only(file);
    let mut attached = false;
    match doc.state.only() {
        Some(f) => {
            if !doc.can_reload_working_tree {
                trim_inactive_deferred(doc, MAX_FULL_TEXT_BYTES);
            }
            if !touch_pending_text(&doc.syntax, f) {
                let lazy = take_pending_deferred(&doc.syntax, f)
                    .or_else(|| doc.state.files().get(f).and_then(|fd| fd.text(Side::New)).map(Arc::<str>::from));
                if let Some(shared) = lazy { attached = attach_shared_text_deferred(doc, f, shared, Some(f)); }
            }
            if doc.can_reload_working_tree {
                trim_inactive_deferred(doc, ACTIVE_FULL_TEXT_BYTES);
            }
        }
        None => {
            let deferred = std::mem::take(&mut doc.syntax.0.borrow_mut().1.pending_deferred);
            for (f, shared) in deferred {
                if !touch_pending_text(&doc.syntax, f) { attached |= attach_shared_text_deferred(doc, f, shared, None); }
            }
            for f in 0..doc.state.files().len() {
                if !touch_pending_text(&doc.syntax, f)
                    && let Some(shared) = doc.state.files().get(f).and_then(|fd| fd.text(Side::New)).map(Arc::<str>::from)
                { attached |= attach_shared_text_deferred(doc, f, shared, None); }
            }
        }
    }
    if !doc.find_open() { doc.find.clear_slab(); } else if doc.state.only() != prev || attached { find_refind(doc); }
}

pub(super) fn attach_shared_text(doc: &mut DiffDocState, f: usize, shared: Arc<str>, active: Option<usize>) -> bool {
    if let Some(h) = HOOKS.get() { return (h.attach_shared_text)(doc, f, shared, active); }
    attach_shared_text_deferred(doc, f, shared, active)
}

/// Matches `rune_kit::diff::DiffState`'s `AttachedText` line-start count.
fn text_line_count(src: &str) -> usize {
    let bytes = src.as_bytes();
    if bytes.is_empty() { 0 } else { 1 + bytes[..bytes.len() - 1].iter().filter(|&&b| b == b'\n').count() }
}

/// Matches `SharedLines::bytes()` (1x `Arc<str>` + 2x `u32` line-start tables) without pulling
/// `SharedLines::new` into eager code.
fn indexed_text_bytes(src: &str) -> usize {
    src.len().saturating_add(text_line_count(src).saturating_mul(size_of::<u32>() * 2))
}

fn pending_bytes(d: &DiffSyntaxData) -> usize {
    let attached = d.pending_texts.iter().fold(0usize, |acc, (_, t)| acc.saturating_add(indexed_text_bytes(t)));
    d.pending_deferred.iter().fold(attached, |acc, (_, t)| acc.saturating_add(t.len()))
}

fn take_pending(list: &mut Vec<(usize, Arc<str>)>, f: usize) -> Option<Arc<str>> {
    list.iter().position(|(i, _)| *i == f).map(|pos| list.remove(pos).1)
}

fn touch_pending_text(syntax: &DiffSyntax, f: usize) -> bool {
    let list = &mut syntax.0.borrow_mut().1.pending_texts;
    let Some(pos) = list.iter().position(|(i, _)| *i == f) else { return false };
    if pos + 1 < list.len() {
        let entry = list.remove(pos);
        list.push(entry);
    }
    true
}

fn take_pending_deferred(syntax: &DiffSyntax, f: usize) -> Option<Arc<str>> {
    take_pending(&mut syntax.0.borrow_mut().1.pending_deferred, f)
}

fn push_demoted(deferred: &mut Vec<(usize, Arc<str>)>, f: usize, src: Arc<str>, dropped: &mut Vec<Arc<str>>) -> usize {
    if deferred.iter().any(|(i, _)| *i == f) {
        dropped.push(src);
        return 0;
    }
    let len = src.len();
    deferred.push((f, src));
    len
}

fn evict_pending_over_budget(
    d: &mut DiffSyntaxData,
    skip: (usize, Option<usize>),
    budget: usize,
    reloadable: bool,
    total: &mut usize,
) -> (Vec<usize>, Vec<Arc<str>>) {
    let (mut detached_ids, mut dropped) = (Vec::new(), Vec::new());
    let can_evict = |(i, _): &(usize, Arc<str>)| *i != skip.0 && skip.1 != Some(*i);
    while *total > budget {
        if !reloadable && let Some(pos) = d.pending_texts.iter().position(can_evict) {
            let (ev, src) = d.pending_texts.remove(pos);
            *total = total.saturating_sub(indexed_text_bytes(&src))
                .saturating_add(push_demoted(&mut d.pending_deferred, ev, src, &mut dropped));
            detached_ids.push(ev);
        } else if let Some(pos) = d.pending_deferred.iter().position(can_evict) {
            let src = d.pending_deferred.remove(pos).1;
            *total = total.saturating_sub(src.len());
            dropped.push(src);
        } else if let Some(pos) = d.pending_texts.iter().position(can_evict) {
            let (ev, src) = d.pending_texts.remove(pos);
            *total = total.saturating_sub(indexed_text_bytes(&src));
            detached_ids.push(ev);
            dropped.push(src);
        } else {
            break;
        }
    }
    (detached_ids, dropped)
}

fn trim_inactive_deferred(doc: &mut DiffDocState, max_bytes: usize) -> bool {
    let Some(active) = doc.state.only() else { return false };
    let reloadable = doc.can_reload_working_tree;
    let (detached_ids, mut dropped) = {
        let d = &mut doc.syntax.0.borrow_mut().1;
        if reloadable {
            let mut total = pending_bytes(d);
            evict_pending_over_budget(d, (active, None), max_bytes, true, &mut total)
        } else if d.pending_texts.len() > 1 || (d.pending_texts.len() == 1 && d.pending_texts[0].0 != active) {
            let (mut keep, mut detached_ids, mut dropped) = (Vec::new(), Vec::new(), Vec::new());
            for (f, src) in std::mem::take(&mut d.pending_texts) {
                if f == active {
                    keep.push((f, src));
                } else {
                    let _kept = push_demoted(&mut d.pending_deferred, f, src, &mut dropped);
                    detached_ids.push(f);
                }
            }
            d.pending_texts = keep;
            (detached_ids, dropped)
        } else {
            (Vec::new(), Vec::new())
        }
    };
    for &ev in &detached_ids {
        if ev != active && let Some(arc) = doc.state.detach_file_text(ev) { dropped.push(arc); }
    }
    let trimmed = !detached_ids.is_empty() || !dropped.is_empty();
    if !dropped.is_empty() { drop_off_ui(dropped); }
    trimmed
}

fn attach_shared_text_deferred(doc: &mut DiffDocState, f: usize, shared: Arc<str>, active: Option<usize>) -> bool {
    let (budget, new_bytes, reloadable) = (doc.active_full_text_budget(), indexed_text_bytes(&shared), doc.can_reload_working_tree);
    let (evicted_ids, mut dropped) = {
        let d = &mut doc.syntax.0.borrow_mut().1;
        if let Some(act) = active.filter(|&a| a != f)
            && d.pending_texts.iter().find(|(i, _)| *i == act).map_or(0, |(_, t)| indexed_text_bytes(t)).saturating_add(new_bytes) > budget
        { return false; }
        let (mut dropped, mut total) = (Vec::new(), pending_bytes(d));
        if let Some(old) = take_pending(&mut d.pending_deferred, f) { total = total.saturating_sub(old.len()); dropped.push(old); }
        if let Some(old) = take_pending(&mut d.pending_texts, f) { total = total.saturating_sub(indexed_text_bytes(&old)); dropped.push(old); }
        d.pending_texts.push((f, Arc::clone(&shared)));
        total = total.saturating_add(new_bytes);
        let (evicted_ids, extra_dropped) = evict_pending_over_budget(d, (f, active), budget, reloadable, &mut total);
        dropped.extend(extra_dropped);
        (evicted_ids, dropped)
    };
    for ev in evicted_ids {
        if ev != f && let Some(arc) = doc.state.detach_file_text(ev) { dropped.push(arc); }
    }
    doc.state.attach_file_text(f, shared);
    if !dropped.is_empty() { drop_off_ui(dropped); }
    if doc.expand_mode == ExpandMode::Expand { doc.state.set_gaps_expanded(true); }
    true
}

pub(super) fn data_source_text(d: &DiffSyntaxData, f: usize) -> Option<&Arc<str>> {
    d.pending_texts.iter().chain(d.pending_deferred.iter()).find(|(i, _)| *i == f).map(|(_, t)| t)
        .or_else(|| HOOKS.get().and_then(|h| (h.data_source_text)(d, f)))
}

pub(super) fn data_attached_bytes(d: &DiffSyntaxData) -> usize {
    let pending = pending_bytes(d);
    HOOKS.get().map_or(pending, |h| (h.data_attached_bytes)(d).saturating_add(pending))
}

pub(super) fn data_extract_sources(d: &mut DiffSyntaxData, files: &[FileDiff], only: Option<usize>, deferred_cap: usize) {
    if let Some(h) = HOOKS.get() { (h.data_extract_sources)(d, files, only, deferred_cap); return; }
    d.pending_texts.clear();
    d.pending_deferred.clear();
    let (mut attached_b, mut def_b) = (0usize, 0usize);
    for f in only.into_iter().chain((0..files.len()).filter(|&f| Some(f) != only)) {
        let Some(src) = files[f].text(Side::New) else { continue };
        let (len, total) = (src.len(), attached_b.saturating_add(def_b));
        if only.is_none() || only == Some(f) {
            let bytes = indexed_text_bytes(src);
            if !d.pending_texts.is_empty() && total.saturating_add(bytes) > MAX_FULL_TEXT_BYTES { continue; }
            attached_b = attached_b.saturating_add(bytes);
            d.pending_texts.push((f, Arc::from(src)));
        } else if def_b.saturating_add(len) <= deferred_cap && total.saturating_add(len) <= MAX_FULL_TEXT_BYTES {
            def_b = def_b.saturating_add(len);
            d.pending_deferred.push((f, Arc::from(src)));
        }
    }
}

pub(super) fn data_attach_prepared_single(d: &mut DiffSyntaxData, src: Arc<str>) {
    if let Some(h) = HOOKS.get() { (h.data_attach_prepared_single)(d, src); return; }
    d.pending_texts.clear();
    d.pending_deferred.clear();
    d.pending_texts.push((0, src));
}

pub(super) fn data_attached_texts(d: &DiffSyntaxData) -> Vec<(usize, Arc<str>)> {
    if !d.pending_texts.is_empty() { return d.pending_texts.iter().map(|(f, t)| (*f, Arc::clone(t))).collect(); }
    HOOKS.get().map_or_else(Vec::new, |h| (h.data_attached_texts)(d))
}

pub(super) fn syntax_adopt_attached(syntax: &DiffSyntax, extracted: DiffSyntaxData) {
    if let Some(h) = HOOKS.get() { (h.syntax_adopt_attached)(syntax, extracted); return; }
    let old = std::mem::replace(&mut syntax.0.borrow_mut().1.pending_texts, extracted.pending_texts);
    if !old.is_empty() { drop_off_ui(old); }
}

pub(super) fn syntax_clear_attached(syntax: &DiffSyntax) {
    if let Some(h) = HOOKS.get() { (h.syntax_clear_attached)(syntax); return; }
    let (texts, deferred) = {
        let d = &mut syntax.0.borrow_mut().1;
        (std::mem::take(&mut d.pending_texts), std::mem::take(&mut d.pending_deferred))
    };
    if !texts.is_empty() || !deferred.is_empty() { drop_off_ui((texts, deferred)); }
}

pub(super) fn syntax_attached_matches(syntax: &DiffSyntax, other: &DiffSyntaxData, only: Option<usize>, reloadable: bool) -> bool {
    if let Some(h) = HOOKS.get() { return (h.syntax_attached_matches)(syntax, other, only, reloadable); }
    let d = &syntax.0.borrow().1;
    let same = |a: &[(usize, Arc<str>)], b: &[(usize, Arc<str>)]| a.len() == b.len() && a.iter().all(|(fa, ta)| b.iter().any(|(fb, tb)| fb == fa && tb == ta));
    same(&d.pending_texts, &other.pending_texts) && same(&d.pending_deferred, &other.pending_deferred)
}

fn unloaded_flat_offset(doc: &DiffDocState) -> usize {
    usize::from(doc.hide_file_headers && doc.row_count() > 0)
}

fn unloaded_row_count(doc: &DiffDocState) -> usize {
    doc.row_count().saturating_sub(unloaded_flat_offset(doc))
}

fn unloaded_gap_rows(doc: &DiffDocState, file: usize, gap: usize, len: Option<u32>) -> usize {
    let hidden = doc.state.hidden(file, gap);
    match len {
        Some(n) => { let h = hidden.unwrap_or(n).min(n); (n - h) as usize + usize::from(h > 0) }
        // Without stored or attached source text (`can_expand == false`), Rune keeps folds at
        // `(0, 0)` (`Folded`/`Pending`), so any retained non-zero gap emits one `Row::Gap`.
        None => usize::from(hidden.is_some_and(|h| h > 0)),
    }
}

fn unloaded_file_rows(doc: &DiffDocState, f: usize, file: &FileDiff, mode: DiffMode) -> usize {
    if doc.state.collapsed(f) { return 1; }
    if file.hunks.is_empty() { return 2; }
    let (max_end, attached) = (file.old_len().map(|n| u64::from(n) + 1), doc.state.attached_text(f));
    let unbacked = max_end.is_none() && attached.is_none();
    let clamp = |v: u64| v.min(u64::from(u32::MAX)) as u32;
    let (mut rows, mut old, mut new) = (1usize, 1u64, 1u64);
    for (gap, h) in file.hunks.iter().enumerate() {
        let gap_len = (!unbacked).then(|| {
            let first = h.first_u64(Side::Old);
            clamp(max_end.map_or(first, |limit| first.min(limit)).saturating_sub(old))
        });
        rows += unloaded_gap_rows(doc, f, gap, gap_len);
        rows += match mode {
            DiffMode::Unified => h.lines.len(),
            DiffMode::Split => {
                let len = h.lines.len();
                h.lines.iter().filter(|l| !matches!((l.kind, l.pair), (LineKind::Added, Some(del)) if del < len)).count()
            }
        };
        old = h.end_u64(Side::Old);
        new = h.end_u64(Side::New);
    }
    let tail = max_end.map(|limit| clamp(limit.saturating_sub(old))).or_else(|| {
        attached.map(|t| clamp((u64::from(text_line_count(t).min(u32::MAX as usize) as u32) + 1).saturating_sub(new)))
    });
    rows + unloaded_gap_rows(doc, f, file.hunks.len(), tail)
}

fn unloaded_row_base_height(doc: &DiffDocState, i: usize) -> f32 {
    let total = doc.row_count();
    let state_idx = i.saturating_add(unloaded_flat_offset(doc));
    if state_idx >= total { return LINE_H; }
    let (files, only, editing, mode) = (doc.files(), doc.state.only(), doc.state.editing(), doc.state.mode());
    if let Some(f) = only {
        let Some(file) = files.get(f) else { return LINE_H };
        if state_idx == 0 { return HEADER_H; }
        return if state_idx == 1 && !doc.state.collapsed(f) && editing != Some(f) && file.hunks.is_empty() { NOTE_H } else { LINE_H };
    }
    let mut cursor = 0usize;
    for (f, file) in files.iter().enumerate() {
        if state_idx == cursor { return HEADER_H; }
        let (collapsed, is_edit) = (doc.state.collapsed(f), editing == Some(f));
        if !collapsed && !is_edit && file.hunks.is_empty() && state_idx == cursor + 1 { return NOTE_H; }
        if f + 1 == files.len() { return LINE_H; }
        let len = if is_edit && !collapsed {
            let others: usize = files.iter().enumerate()
                .filter(|&(j, _)| j != f)
                .map(|(j, other)| unloaded_file_rows(doc, j, other, mode))
                .sum();
            total.saturating_sub(others)
        } else {
            unloaded_file_rows(doc, f, file, mode)
        };
        cursor = cursor.saturating_add(len);
        if state_idx < cursor { return LINE_H; }
    }
    LINE_H
}

fn unloaded_rows_height(doc: &DiffDocState) -> f32 {
    let total = doc.row_count();
    if total == 0 { return 0.0; }
    let (files, only, editing) = (doc.files(), doc.state.only(), doc.state.editing());
    let (mut headers, mut notes) = (0usize, 0usize);
    for (f, file) in files.iter().enumerate() {
        if only.is_some_and(|o| o != f) { continue; }
        headers += 1;
        if !doc.state.collapsed(f) && editing != Some(f) && file.hunks.is_empty() { notes += 1; }
    }
    let body = total.saturating_sub(headers.saturating_add(notes));
    let header_h = if doc.hide_file_headers { 0.0 } else { headers as f32 * HEADER_H };
    header_h + notes as f32 * NOTE_H + body as f32 * LINE_H
}

fn unloaded_row_key_into<'a>(doc: &DiffDocState, mut i: usize, buf: &'a mut [u8; 32]) -> Option<&'a str> {
    if i >= unloaded_row_count(doc) { return None; }
    const PREFIX: &[u8] = b"df-p";
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (i % 10) as u8;
        i /= 10;
        if i == 0 { break; }
    }
    let digits = buf.len() - pos;
    buf[..PREFIX.len()].copy_from_slice(PREFIX);
    buf.copy_within(pos.., PREFIX.len());
    std::str::from_utf8(&buf[..PREFIX.len() + digits]).ok()
}

pub(super) fn row_count(doc: &DiffDocState) -> usize {
    if let Some(h) = HOOKS.get() { return (h.row_count)(doc); }
    let count = unloaded_row_count(doc);
    if count > 0 { DEFERRED_NARROW.set(true); subscribe_ready(); }
    count
}

pub(super) fn row_key_into<'a>(doc: &DiffDocState, i: usize, buf: &'a mut [u8; 32]) -> Option<&'a str> {
    if let Some(h) = HOOKS.get() { return (h.row_key_into)(doc, i, buf); }
    DEFERRED_NARROW.set(true);
    unloaded_row_key_into(doc, i, buf)
}

pub(super) fn row_base_height(doc: &DiffDocState, i: usize) -> f32 {
    if let Some(h) = HOOKS.get() { return (h.row_base_height)(doc, i); }
    DEFERRED_NARROW.set(true);
    unloaded_row_base_height(doc, i)
}

pub(super) fn build_diff<S: 'static>(viewer: DiffViewer<S>, s: &S, p: &Pal) -> El {
    if let Some(h) = HOOKS.get() {
        let mut slot = Some(viewer);
        return (h.build_diff)(&mut slot, s, p);
    }
    let whole = viewer.whole;
    let min_h = if whole { unloaded_rows_height((viewer.get)(s)).clamp(96.0, 480.0) } else { 0.0 };
    let key = viewer.key;
    defer_load();
    unloaded_diff_surface(p, &key, whole, min_h)
}

pub(super) fn narrow_row<S: 'static>(renderer: &DiffRowRenderer<S>, s: &S, i: usize) -> El {
    if let Some(h) = HOOKS.get() { return (h.narrow_row)(renderer, s, i); }
    let (doc, p, state) = ((renderer.get)(s), &renderer.pal, LOAD_STATE.get());
    let (height, mut raw_buf, mut key_buf) = (unloaded_row_base_height(doc, i), [0u8; 32], [0u8; 96]);
    let raw = unloaded_row_key_into(doc, i, &mut raw_buf).unwrap_or("df-stale");
    let key = prefixed_row_key(renderer.key_prefix.as_deref(), raw, &mut key_buf);
    let key_str: &str = &key;
    DEFERRED_NARROW.set(true);
    defer_load();
    if i > 0 {
        let inner = if matches!(state, WorkspaceDiffLoadState::Failed { .. }) || i >= 6 {
            el().w_full().h(height).fill(p.code_bg)
        } else {
            const WIDTHS: [f32; 5] = [140.0, 220.0, 168.0, 252.0, 184.0];
            let bar = p.text.alpha(if p.dark { 0.058 } else { 0.065 });
            row().w_full().h(height).px(16.0).center_y().fill(p.code_bg)
                .child(el().w(WIDTHS[(i - 1) % WIDTHS.len()]).shrink().min_w(0.0).h(10.0).radius(4.0).fill(bar))
        };
        return col().key(key_str).w_full().child(inner);
    }
    let inputs = (p.theme, p.generation, p.dark, opencode_i18n::locale().id(), opencode_i18n::direction() as u8, height.to_bits(), state);
    let inner = with_prefixed_key("wd-nr-", key_str, |rkey| {
        rune::region_with(rkey, inputs, || { subscribe_ready(); unloaded_status_bar(p, height.max(LINE_H), false, state) })
    });
    col().key(key_str).w_full().child(inner)
}

fn recovery_button(p: &Pal, stale: bool) -> El {
    let label = if stale { opencode_i18n::t!("rune.plugins.reload") } else { opencode_i18n::t!("common.retry") };
    let btn = row().role("button").label_static(label).h(20.0).px(6.0).center().radius(4.0)
        .hover(p.hover).press(p.pressed).focus_default(p).child(text(label).font(UI).color(p.text));
    match HOST_WIRE_RECOVERY.get() { Some(wire) => wire(btn, stale), None => btn }
}

fn unloaded_status_bar(p: &Pal, height: f32, header_chrome: bool, state: WorkspaceDiffLoadState) -> El {
    let mut bar = row().key("status-bar").w_full().h(height).px(16.0).gap(8.0).center_y()
        .fill(if header_chrome { p.bg_base } else { p.code_bg });
    if header_chrome { bar = bar.border_sides([0.0, 0.0, 1.0, 0.0], p.border).border_layout(); }
    match state {
        WorkspaceDiffLoadState::Failed { stale } => bar
            .child(text(opencode_i18n::t!("ui.sessionTurn.diffs.failed")).key("status").font(UI).color(p.muted).truncate().shrink().min_w(0.0))
            .child(rune::spacer())
            .child(recovery_button(p, stale).key("action")),
        WorkspaceDiffLoadState::Idle | WorkspaceDiffLoadState::Loading | WorkspaceDiffLoadState::Ready => {
            bar.child(text(opencode_i18n::t!("common.loading")).key("status").font(UI).color(p.faint))
        }
    }
}

fn unloaded_diff_surface(p: &Pal, viewer_key: &str, whole: bool, min_h: f32) -> El {
    let state = LOAD_STATE.get();
    let inputs = (p.theme, p.generation, p.dark, opencode_i18n::locale().id(), opencode_i18n::direction() as u8, whole, min_h.to_bits(), state);
    let inner = with_prefixed_key("wd-view-", viewer_key, |rkey| {
        rune::region_with(rkey, inputs, || {
            subscribe_ready();
            let mut body = col().w_full().fill(p.code_bg).child(unloaded_status_bar(p, HEADER_H, true, state));
            if !matches!(state, WorkspaceDiffLoadState::Failed { .. }) {
                const BARS: [(&str, f32); 5] = [("sk-0", 190.0), ("sk-1", 260.0), ("sk-2", 145.0), ("sk-3", 230.0), ("sk-4", 175.0)];
                let bar = p.text.alpha(if p.dark { 0.058 } else { 0.065 });
                for &(sk, w) in &BARS {
                    body = body.child(row().key(sk).w_full().h(LINE_H).px(16.0).center_y()
                        .child(el().w(w).shrink().min_w(0.0).h(10.0).radius(4.0).fill(bar)));
                }
            }
            if whole { body.min_h(min_h) } else { body.h_full().grow(1.0).min_h(0.0) }
        })
    });
    if whole { col().key(viewer_key).w_full().min_h(min_h).child(inner) }
    else { col().key(viewer_key).w_full().h_full().grow(1.0).shrink().min_h(0.0).child(inner) }
}
