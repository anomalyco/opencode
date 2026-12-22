//! Safe function-pointer hook table, load-state tracking, and unloaded placeholders for the lazy
//! `workspace_markdown` WebAssembly chunk (`actions`, `blocks`, `cache`, `index`, `quote`,
//! `render`, `tables`, `virtualize`, and `crate::frontmatter::split`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-files` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_for`] synchronously before Frame 0 on unsplit `wasm32`
//! builds and exclusively from its `workspace_markdown` split loader on split builds.

#![forbid(unsafe_code)]

mod tall;

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::mem::replace;
use std::num::NonZeroU64;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use opencode_code_view::CodeDocState;
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::style::{UI, UI_MED};
use opencode_ui::virtual_key::with_stack_key_parts;
use rune::{El, Tracked, Tx, col, el, row, text};

pub use super::core_ops::{
    MarkdownCoreOps, build_core_ops, has_core_ops, install_core_for, install_core_ops,
    replay_pending_host,
};
pub use tall::{
    has_tall_request, install_tall, is_tall_settled, mark_tall_failed, mark_tall_loading,
    register_tall_wake, reset_tall_on_close, take_tall_request,
};
pub(in crate::markdown) use tall::{
    ConfigureSliceCall, FencePieceRenderCall, TablePieceCall, TrySplitFenceCall,
    TrySplitTableCall, drop_fence_cache, drop_table_cache, estimate_table_piece,
    fence_cache_band_state, fence_cache_bytes, fence_cache_has_pending, fence_cache_is_empty,
    fence_cache_step_pending, render_fence_piece, render_table_piece, subscribe_tall_if_pending,
    table_cache_bytes, table_cache_is_empty, tall_configure_slice, tall_enforce_budget,
    tall_fence_open, tall_is_fence_close, tall_math_gen_tracked, tall_wire_fence_copy,
    try_push_split_fence, try_push_split_table,
};
use super::{MdView, PreviewModeEvent, ReadWidth, is_markdown, is_prose, shows_rendered};
use crate::code_paths::CodePaths;
use crate::{FilesHost, FilesPane, SessionFiles, image};

const MAX_PENDING_HEADING_BYTES: usize = 8192;

/// Function pointer matching `rune_kit::markdown::find_with`, injected on `wasm32` from the `find`
/// split chunk (or eagerly before Frame 0 on unsplit web) so `workspace_markdown` keeps no static
/// reference to `rune_kit::markdown::find_with`.
pub type MarkdownFindFn =
    fn(&str, &str, rune_kit::markdown::Case, rune_kit::markdown::Dialect) -> Vec<Vec<Range<usize>>>;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FindState { #[default] Idle, Requested, Ready, Failed { stale: bool } }

/// Load lifecycle mirrored from `opencode-desktop`'s `workspace_markdown` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState { #[default] Idle, Loading, Ready, Failed { stale: bool } }

/// Packed arguments for the `rendered` split hook (keeps hook arity `<= 7`).
pub(super) struct RenderedCall<'a> {
    pub sid: &'a str,
    pub path: &'a str,
    pub doc: &'a CodeDocState,
    pub view: Option<&'a MdView>,
    pub paths: Option<&'a CodePaths>,
    pub page: bool,
}

/// Opaque, `Send` handle for a precomputed Markdown plan (`0` while deferred before chunk load).
///
/// Storing the inner plan behind a non-zero token keeps `drop_in_place` glue for `index` and
/// `frontmatter` types out of the eager `workspace_code` chunk without trait-object boxing or `unsafe`.
pub(crate) struct PrebuiltPlan(u64);

impl Drop for PrebuiltPlan {
    fn drop(&mut self) {
        let id = replace(&mut self.0, 0);
        if id != 0 && let Some(h) = HOOKS.try_with(Cell::get).ok().flatten() {
            (h.drop_prebuilt_plan)(id);
        }
    }
}

type SyncMarkdownFindFn = fn(&str, &str, (u64, u64), &str, &mut MdView, String, &mut Tx) -> bool;
type RevealMatchFn = fn(&str, &str, (u64, u64), &str, &[Vec<Range<usize>>], usize, &mut Tx);
type ScrollHeadingRenderedFn = fn(&str, &str, (u64, u64), &str, &str, &mut Tx);
type SourceHeadingLineFn = fn(&str, &str) -> Option<u32>;

#[derive(Clone, Copy)]
struct WorkspaceMarkdownHooks {
    rendered: fn(&dyn Any, &Pal, RenderedCall<'_>) -> El,
    sync_markdown_find: SyncMarkdownFindFn,
    reveal_rendered_match: RevealMatchFn,
    scroll_to_heading_rendered: ScrollHeadingRenderedFn,
    source_heading_line: SourceHeadingLineFn,
    has_pending_fence_syntax: fn() -> bool,
    step_pending_fence_syntax: fn() -> (bool, bool),
    evict_doc: fn(&str, &str),
    evict_session: fn(&str),
    evict_slot_id: fn(NonZeroU64),
    has_trimmable_cache: fn() -> bool,
    rest_trim_cache: fn(),
    tls_estimated_bytes: fn() -> usize,
    doc_has_math: fn(&str, &str, u64, u64, &str) -> bool,
    precompute_plan: fn(&str, &str, &str) -> u64,
    install_prebuilt_plan: fn(&str, &str, u64, u64, u64),
    drop_prebuilt_plan: fn(u64),
}

thread_local! {
    static HOOKS: Cell<Option<WorkspaceMarkdownHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static PENDING_HEADING: RefCell<Option<(String, String, String)>> = const { RefCell::new(None) };
    static MARKDOWN_FIND: Cell<Option<MarkdownFindFn>> = const { Cell::new(None) };
    static FIND_STATE: Cell<FindState> = const { Cell::new(FindState::Idle) };
    static FIND_WAITING: Cell<bool> = const { Cell::new(false) };
    static FIND_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LAST_FIND_ATTEMPT: RefCell<Option<(String, String, String)>> = const { RefCell::new(None) };
}

/// Returns `true` once `rune_kit::markdown::find_with` has been installed on this thread.
#[inline]
pub fn has_markdown_find() -> bool { MARKDOWN_FIND.get().is_some() }

/// Returns `true` while rendered-Markdown find is awaiting a pending `find` chunk preload.
#[inline]
pub fn has_find_request() -> bool {
    FIND_STATE.get() == FindState::Requested && MARKDOWN_FIND.get().is_none()
}

/// Registers the host wake callback used to preload `find` for rendered-Markdown find.
pub fn register_find_wake(wake: fn()) {
    if MARKDOWN_FIND.get().is_none() { FIND_WAKE.set(Some(wake)); }
}

/// Installs `rune_kit::markdown::find_with` (idempotent) and returns whether a rendered-Markdown
/// find query was waiting for it.
pub fn install_markdown_find(find_md: MarkdownFindFn) -> bool {
    MARKDOWN_FIND.set(Some(find_md));
    FIND_STATE.set(FindState::Ready);
    FIND_WAKE.set(None);
    LAST_FIND_ATTEMPT.with(|cell| *cell.borrow_mut() = None);
    FIND_WAITING.replace(false)
}

/// Marks the `find` preload failed so repeated polls for the same query do not re-trigger
/// requests; transient failures (`stale == false`) retry on a fresh query or explicit reopen/step,
/// and a later successful [`install_markdown_find`] still promotes state to `Ready`.
pub fn mark_find_failed(stale: bool) {
    if MARKDOWN_FIND.get().is_none() { FIND_STATE.set(FindState::Failed { stale }); }
}

/// Clears a transient (`stale == false`) failed Markdown-find attempt so the next explicit search
/// retries `find` preload without triggering a background wake by itself.
pub(crate) fn clear_failed_find_attempt() {
    if matches!(FIND_STATE.get(), FindState::Failed { stale: false }) {
        FIND_STATE.set(FindState::Idle);
        FIND_WAITING.set(false);
        LAST_FIND_ATTEMPT.with(|cell| *cell.borrow_mut() = None);
    }
}

/// Clears deferred rendered-Markdown find wake state when the window closes.
pub fn reset_find_on_close() {
    FIND_WAKE.set(None);
    FIND_WAITING.set(false);
    LAST_FIND_ATTEMPT.with(|cell| *cell.borrow_mut() = None);
    if !matches!(FIND_STATE.get(), FindState::Ready | FindState::Failed { stale: true }) {
        FIND_STATE.set(FindState::Idle);
    }
}

/// Returns the currently shown `(session_id, path)` file tab from `pane`, if any.
#[inline]
pub fn shown_file(pane: &FilesPane) -> Option<(String, String)> { pane.shown.clone() }

pub(super) fn markdown_find_or_request(sid: &str, path: &str, query: &str) -> Option<MarkdownFindFn> {
    if let Some(find_md) = MARKDOWN_FIND.get() { return Some(find_md); }
    FIND_WAITING.set(true);
    let state = FIND_STATE.get();
    if matches!(state, FindState::Failed { stale: true }) { return None; }
    let same = LAST_FIND_ATTEMPT.with(|cell| {
        cell.borrow().as_ref().is_some_and(|(s, p, q)| s == sid && p == path && q == query)
    });
    if !same {
        LAST_FIND_ATTEMPT.with(|cell| {
            *cell.borrow_mut() = Some((sid.to_owned(), path.to_owned(), query.to_owned()));
        });
    }
    if state == FindState::Idle || (matches!(state, FindState::Failed { stale: false }) && !same) {
        FIND_STATE.set(FindState::Requested);
        if let Some(wake) = FIND_WAKE.get() { wake(); }
    }
    None
}

/// Registers host callbacks used to schedule chunk loads or reload after a stale-build failure.
pub fn register_host(wake: fn(), reload: fn(&mut dyn Any)) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
}

#[inline]
fn bump_ready_gen() {
    MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
    READY_GEN.with(Tracked::touch);
}

/// Updates the mirrored loader phase and invalidates subscribed Markdown regions on transitions.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next || cur == LoadState::Ready { return; }
    if matches!(next, LoadState::Failed { .. }) { clear_pending(); }
    LOAD_STATE.set(next);
    bump_ready_gen();
}

#[inline] pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
#[inline] pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
#[inline] pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }

/// Drops any buffered heading navigation target.
pub fn clear_pending() { PENDING_HEADING.with(|cell| *cell.borrow_mut() = None); }

/// Clears deferred render/navigation state when the window closes before the chunk settles.
pub fn reset_on_close() {
    DEFERRED_RENDERED.set(false);
    clear_pending();
    if !matches!(LOAD_STATE.get(), LoadState::Ready | LoadState::Failed { stale: true }) {
        LOAD_STATE.set(LoadState::Idle);
    }
}

/// Installs the live `WorkspaceMarkdownHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() { HOOKS.set(Some(cold::build::<H>())); }
    tall::install_host_ops(cold::build_tall_host_ops::<H>());
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    set_state(LoadState::Ready);
}

/// Replays the single buffered heading navigation target if its session is active and its tab is
/// still visible on screen; otherwise discards it.
pub fn replay_pending(host: &mut dyn FilesHost, tx: &mut Tx) {
    let Some((sid, path, anchor)) = PENDING_HEADING.with(|cell| cell.borrow_mut().take()) else { return };
    if host.checked_out_active_session_id() != Some(sid.as_str()) { return; }
    if !host.visible_file_tabs().iter().any(|(s, p)| s == &sid && p == &path) { return; }
    let has_doc = host.files_untracked().sessions.get(&sid).is_some_and(|ws| ws.docs.contains_key(&path));
    if has_doc && HOOKS.get().is_some() { scroll_to_heading(host, &sid, &path, &anchor, tx); }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) && let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) { return; }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_state(LoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn defer_load() {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
}

fn clear_pending_heading_for(sid: &str, path: Option<&str>) {
    PENDING_HEADING.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|(s, p, _)| s == sid && path.is_none_or(|want| p == want)) {
            *slot = None;
        }
    });
}

pub(crate) fn precompute_plan(sid: &str, path: &str, raw_text: &str) -> PrebuiltPlan {
    PrebuiltPlan(HOOKS.get().map_or(0, |h| (h.precompute_plan)(sid, path, raw_text)))
}

pub(crate) fn install_prebuilt_plan(sid: &str, path: &str, keys_rev: u64, doc_rev: u64, mut plan: PrebuiltPlan) {
    let id = replace(&mut plan.0, 0);
    if id != 0 && let Some(h) = HOOKS.get() { (h.install_prebuilt_plan)(sid, path, keys_rev, doc_rev, id); }
}

pub(crate) fn has_pending_fence_syntax() -> bool { HOOKS.get().is_some_and(|h| (h.has_pending_fence_syntax)()) }
pub(crate) fn step_pending_fence_syntax() -> (bool, bool) { HOOKS.get().map_or((false, false), |h| (h.step_pending_fence_syntax)()) }

pub fn evict_doc(sid: &str, path: &str) {
    tall::clear_deferred_for(sid, Some(path));
    if let Some(h) = HOOKS.get() { (h.evict_doc)(sid, path); return; }
    clear_pending_heading_for(sid, Some(path));
}

pub fn evict_session(sid: &str) {
    tall::clear_deferred_for(sid, None);
    if let Some(h) = HOOKS.get() { (h.evict_session)(sid); return; }
    clear_pending_heading_for(sid, None);
}

pub(super) fn evict_slot_id(id: NonZeroU64) {
    if let Some(h) = HOOKS.try_with(Cell::get).ok().flatten() { (h.evict_slot_id)(id); }
}

pub fn has_trimmable_cache() -> bool { HOOKS.get().is_some_and(|h| (h.has_trimmable_cache)()) }
pub fn rest_trim_cache() { if let Some(h) = HOOKS.get() { (h.rest_trim_cache)(); } }
pub(super) fn tls_estimated_bytes() -> usize { HOOKS.get().map_or(0, |h| (h.tls_estimated_bytes)()) }

pub(super) fn doc_has_math(sid: &str, path: &str, keys_rev: u64, doc_rev: u64, text: &str) -> bool {
    let Some(h) = HOOKS.get() else { subscribe_ready(); return false; };
    (h.doc_has_math)(sid, path, keys_rev, doc_rev, text)
}

/// Switches `path` between rendered and source (runs eagerly while unloaded so SVG, HTML,
/// table, diagram, and Markdown "View source" toggles never stall on the split chunk).
pub fn toggle_rendered(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    tx.instant();
    let Some(ws) = host.files_mut().sessions.get_mut(sid) else { return };
    let currently_preview = shows_rendered(ws, path);
    if let Some(doc) = ws.docs.get_mut(path) { doc.set_find_open(false); }
    if is_markdown(path) { clear_failed_find_attempt(); }
    if let Some(table) = ws.tables.get(path) { ws.table_find.forget(table); }
    if let Some(page) = ws.html.get(path) { ws.html_find.forget(page); }
    if let Some(drawing) = ws.shown_diagram(path) { ws.diagram_find.forget(&drawing); }
    let next = ws.md.entry(path.to_owned()).or_default().mode.step(PreviewModeEvent::Toggle { currently_preview });
    if next {
        ws.restore_evicted_preview(path);
        if let Some(d) = ws.docs.get_mut(path) { d.set_selection(None); }
    } else {
        evict_doc(sid, path);
    }
    if image::is_svg(path) { toggle_svg_image(host, sid, path, next); }
}

fn toggle_svg_image(host: &mut dyn FilesHost, sid: &str, path: &str, next: bool) {
    let pane = host.files_mut();
    let Some(ws) = pane.sessions.get_mut(sid) else { return };
    if next {
        let need_bytes = (!ws.images.contains_key(path))
            .then(|| ws.docs.get(path).filter(|d| d.content().is_text()))
            .flatten()
            .map(|d| Arc::<[u8]>::from(d.text().as_bytes()));
        if let Some(bytes) = need_bytes {
            let (len, cache, seq) = (bytes.len() as u64, pane.image_cache(), pane.next_image_seq());
            let img = image::FileImage::from_handle(cache.load(bytes), len, true, seq);
            if let Some(ws) = pane.sessions.get_mut(sid) { ws.install_image(path.to_owned(), img); }
        }
        return;
    }
    if ws.images.get(path).is_some_and(|i| !i.has_error() && (i.is_pending() || i.decoded_bytes() > image::BG_IMAGE_PIXEL_BUDGET)) {
        ws.evict_image(path);
        pane.maybe_drop_image_cache();
    }
}

/// Turns wrap on or off for `path` and every file of its kind (runs eagerly for code/text files).
pub fn set_file_wrap(host: &mut dyn FilesHost, sid: &str, path: &str, wrap: bool) {
    let prose = is_prose(path);
    let prefs = {
        let pane = host.files_mut();
        if prose { pane.wrap.prose = Some(wrap); } else { pane.wrap.code = Some(wrap); }
        for ws in pane.sessions.values_mut() {
            for (p, d) in &mut ws.docs {
                if is_prose(p) == prose { d.set_wrap(wrap); }
            }
        }
        if let Some(d) = pane.sessions.get_mut(sid).and_then(|w| w.docs.get_mut(path)) { d.set_wrap(wrap); }
        pane.wrap
    };
    if host.persists() { prefs.save(host); }
}

/// Switches rendered Markdown and HTML files between the reading column and full width.
pub fn toggle_read_width(host: &mut dyn FilesHost, tx: &mut Tx) {
    tx.instant();
    let pane = host.files_mut();
    pane.read_width = pane.read_width.toggled();
    let width = pane.read_width;
    if host.persists() { width.save(host); }
}

fn sync_non_md_find(ws: &mut SessionFiles, sid: &str, path: &str, query: &str, tx: &mut Tx) -> Option<bool> {
    if let Some(page) = ws.html.get(path) {
        if !ws.html_find.sync(page, query) { return Some(false); }
        ws.html_find.reveal(sid, path, tx);
        return Some(true);
    }
    if let Some(drawing) = ws.shown_diagram(path) {
        if !ws.diagram_find.sync(&drawing, query) { return Some(false); }
        ws.diagram_find.reveal(sid, path, tx);
        return Some(true);
    }
    if let Some(table) = ws.tables.get(path) {
        if !ws.table_find.sync(table, query) { return Some(false); }
        ws.table_find.reveal(sid, path, tx);
        return Some(true);
    }
    ws.evicted_previews.contains_key(path).then_some(false)
}

/// Finds the find bar's query in the rendered text of `path` (HTML, diagram, and table previews
/// sync eagerly; rendered Markdown defers until the split chunk loads).
pub fn sync_rendered_find(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) -> bool {
    let eligible = host.files().sessions.get(sid).is_some_and(|ws| {
        shows_rendered(ws, path) && ws.docs.get(path).is_some_and(|d| d.find_open())
    });
    if !eligible { return false; }
    let Some(ws) = host.files_mut().sessions.get_mut(sid) else { return false };
    let Some(query) = ws.docs.get(path).filter(|d| d.find_open()).map(|d| d.find_input.text.clone()) else {
        return false;
    };
    if let Some(changed) = sync_non_md_find(ws, sid, path, &query, tx) { return changed; }
    if query.is_empty() {
        clear_failed_find_attempt();
        if FIND_STATE.get() == FindState::Requested {
            FIND_WAITING.set(false);
            LAST_FIND_ATTEMPT.with(|cell| *cell.borrow_mut() = None);
        }
    }
    if let Some(h) = HOOKS.get() {
        let Some(doc) = ws.docs.get(path) else { return false };
        let view = ws.md.entry(path.to_owned()).or_default();
        return (h.sync_markdown_find)(sid, path, (doc.keys_rev, doc.rev), doc.text(), view, query, tx);
    }
    if is_markdown(path) {
        DEFERRED_RENDERED.set(true);
        request_load();
    }
    false
}

/// Steps to the next or previous find match (source, HTML, diagram, and table views step eagerly).
pub fn file_find_step(host: &mut dyn FilesHost, sid: &str, path: &str, forward: bool, tx: &mut Tx) {
    let Some(ws) = host.files_mut().sessions.get_mut(sid) else { return };
    if !shows_rendered(ws, path) {
        if let Some(d) = ws.docs.get_mut(path) {
            d.sync_find_query();
            d.step_match(&format!("file-code-{sid}-{path}-scroll"), forward, tx);
        }
        return;
    }
    if is_markdown(path) { clear_failed_find_attempt(); }
    sync_rendered_find(host, sid, path, tx);
    let Some(ws) = host.files_mut().sessions.get_mut(sid) else { return };
    if ws.shown_html(path).is_some() { ws.html_find.step(forward); ws.html_find.reveal(sid, path, tx); return; }
    if ws.shown_diagram(path).is_some() { ws.diagram_find.step(forward); ws.diagram_find.reveal(sid, path, tx); return; }
    if ws.shown_table(path).is_some() { ws.table_find.step(forward); ws.table_find.reveal(sid, path, tx); return; }
    if let Some(h) = HOOKS.get() {
        let (Some(doc), Some(v)) = (ws.docs.get(path), ws.md.get_mut(path)) else { return };
        let n = v.matches.len();
        if n == 0 { return; }
        v.active = if forward { (v.active + 1) % n } else { (v.active + n - 1) % n };
        (h.reveal_rendered_match)(sid, path, (doc.keys_rev, doc.rev), doc.text(), &v.matches, v.active, tx);
        return;
    }
    if is_markdown(path) {
        DEFERRED_RENDERED.set(true);
        request_load();
    }
}

/// Scrolls `path` to heading `anchor`, buffering at most one target while unloaded.
pub fn scroll_to_heading(host: &mut dyn FilesHost, sid: &str, path: &str, anchor: &str, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() {
        let want = crate::links::slug(anchor);
        let is_rendered = host.files().sessions.get(sid).is_some_and(|ws| shows_rendered(ws, path));
        if is_rendered {
            if let Some(doc) = host.files().sessions.get(sid).and_then(|ws| ws.docs.get(path)) {
                (h.scroll_to_heading_rendered)(sid, path, (doc.keys_rev, doc.rev), doc.text(), &want, tx);
            }
            return;
        }
        let line = host.files().sessions.get(sid)
            .and_then(|ws| ws.docs.get(path))
            .and_then(|d| (h.source_heading_line)(d.text(), &want));
        if let Some(line) = line
            && let Some(d) = host.files_mut().sessions.get_mut(sid).and_then(|ws| ws.docs.get_mut(path))
        {
            d.scroll_to_line(&format!("file-code-{sid}-{path}-scroll"), line, false, tx);
        }
        return;
    }
    let state = LOAD_STATE.get();
    if !matches!(state, LoadState::Failed { stale: true })
        && sid.len().saturating_add(path.len()).saturating_add(anchor.len()) <= MAX_PENDING_HEADING_BYTES
    {
        PENDING_HEADING.with(|cell| *cell.borrow_mut() = Some((sid.to_owned(), path.to_owned(), anchor.to_owned())));
    }
    if matches!(state, LoadState::Failed { stale: false }) { request_retry(); return; }
    request_load();
}

pub(super) fn rendered<H: FilesHost + 'static>(s: &H, p: &Pal, args: RenderedCall<'_>) -> El {
    if let Some(h) = HOOKS.get() { return (h.rendered)(s, p, args); }
    defer_load();
    let (state, width, page) = (LOAD_STATE.get(), s.files().read_width, args.page);
    let inputs = (
        p.theme, p.generation, p.dark,
        opencode_i18n::locale().id(), opencode_i18n::direction() as u8,
        width, page, state,
    );
    with_stack_key_parts(&["md-split-", args.sid, ":", args.path], |key| {
        rune::region_with(key, inputs, || {
            subscribe_ready();
            unloaded_face::<H>(p, width, page, state)
        })
    })
}

fn fill_col() -> El { col().w_full().grow(1.0).shrink().min_w(0.0).min_h(0.0) }

fn unloaded_face<H: FilesHost + 'static>(p: &Pal, width: ReadWidth, page: bool, state: LoadState) -> El {
    let inner = match state {
        LoadState::Failed { stale } => failed_card::<H>(p, stale),
        LoadState::Idle | LoadState::Loading | LoadState::Ready => loading_body(p, width, page),
    };
    let surface = fill_col().fill(p.bg_base).child(inner);
    if !page { return surface; }
    fill_col().px(20.0).pt(1.0).pb(20.0).fill(p.layer1).child(surface.radius(8.0).elevate(p.raised))
}

fn loading_body(p: &Pal, width: ReadWidth, page: bool) -> El {
    let bar = |w: f32, h: f32, alpha: f32| el().w_full().max_w(w).h(h).radius(4.0).fill(p.border_muted.alpha(alpha));
    let loading = t!("rune.file.loading");
    let prose = col().w_full().gap(10.0).role("status").label_static(loading)
        .child(bar(220.0, 14.0, 0.72))
        .child(bar(420.0, 10.0, 0.45))
        .child(bar(360.0, 10.0, 0.35))
        .child(bar(400.0, 10.0, 0.28))
        .child(row().pt(4.0).child(text(loading).font(UI).color(p.faint)));
    fill_col().items_center().px(28.0).pt(if page { 48.0 } else { 20.0 }).pb(28.0).child(width.cap(prose))
}

fn failed_card<H: FilesHost + 'static>(p: &Pal, stale: bool) -> El {
    let title = if stale { "A new version is available" } else { "Couldn't load Markdown preview" };
    let detail = if stale {
        "Reload the page to open Markdown preview with the latest build."
    } else {
        "Check your connection and try again, or switch to source view."
    };
    let label = if stale { t!("rune.plugins.reload") } else { t!("common.retry") };
    let action = row().key("md-split-action").role("button").label_static(label)
        .h(24.0).px(10.0).center().radius(4.0)
        .fill(p.layer2).border(0.5, p.border).hover(p.hover).press(p.pressed)
        .focusable(true).focus_inset(p)
        .on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            if stale { if let Some(reload) = HOST_RELOAD.get() { reload(s); } return; }
            request_retry();
        })
        .child(text(label).font(UI).color(p.text));
    fill_col().center().padding(16.0).child(
        col().w_full().max_w(360.0).padding(18.0).gap(10.0).radius(10.0)
            .fill(p.layer1).border(0.5, p.border_muted)
            .child(text(title).font(UI_MED).color(p.text).wrap().w_full())
            .child(text(detail).font(UI).color(p.muted).wrap().w_full())
            .child(row().gap(8.0).pt(4.0).child(action)),
    )
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use std::any::Any;
    use std::cell::{Cell, RefCell};
    use std::ops::Range;
    use std::rc::Rc;

    use opencode_ui::palette::Pal;
    use rune::{El, Tx, col};
    use rune_kit::Markdown;

    use super::tall::{self, ConfigureSliceCall, TallHostOps};
    use super::{RenderedCall, WorkspaceMarkdownHooks};
    use crate::markdown::{
        MdView, actions, blocks, cache, configure_markdown_slice, core_ops, index,
        math_gen_tracked, render, rendered_impl, virtualize,
    };

    thread_local! {
        static NEXT_PLAN_ID: Cell<u64> = const { Cell::new(0) };
        static PENDING_PLANS: RefCell<Vec<(u64, index::PrebuiltPlan, bool)>> = const { RefCell::new(Vec::new()) };
    }

    #[inline]
    fn track_tall_defer<R>(sid: &str, path: &str, f: impl FnOnce() -> R) -> R {
        if tall::is_tall_settled() { return f(); }
        let before = tall::defer_tick();
        let scope = tall::enter_defer_scope(before);
        let out = f();
        drop(scope);
        if tall::defer_tick() != before { tall::record_deferred_doc(sid, path); }
        out
    }

    fn take_prebuilt_plan(id: u64) -> Option<(index::PrebuiltPlan, bool)> {
        PENDING_PLANS
            .try_with(|cell| {
                let mut list = cell.try_borrow_mut().ok()?;
                let pos = list.iter().position(|(k, _, _)| *k == id)?;
                let (_, plan, deferred) = list.swap_remove(pos);
                Some((plan, deferred))
            })
            .ok()
            .flatten()
    }

    fn rendered_hook<H: 'static>(host: &dyn Any, p: &Pal, args: RenderedCall<'_>) -> El {
        let Some(s) = core_ops::as_host(host) else { return col() };
        let (sid, path) = (args.sid, args.path);
        track_tall_defer(sid, path, || rendered_impl::<H>(s, p, render::RenderedArgs {
            sid, path, doc: args.doc, view: args.view, paths: args.paths, page: args.page,
        }))
    }

    fn sync_markdown_find_hook(
        sid: &str, path: &str, rev: (u64, u64), raw: &str, view: &mut MdView, q: String, tx: &mut Tx,
    ) -> bool {
        track_tall_defer(sid, path, || actions::sync_markdown_find(sid, path, rev, raw, view, q, tx))
    }

    fn reveal_rendered_match_hook(
        sid: &str, path: &str, rev: (u64, u64), raw: &str, matches: &[Vec<Range<usize>>], active: usize, tx: &mut Tx,
    ) {
        track_tall_defer(sid, path, || virtualize::reveal_rendered_match(sid, path, rev, raw, matches, active, tx));
    }

    fn scroll_to_heading_rendered_hook(
        sid: &str, path: &str, rev: (u64, u64), raw: &str, want: &str, tx: &mut Tx,
    ) {
        track_tall_defer(sid, path, || actions::scroll_to_heading_rendered(sid, path, rev, raw, want, tx));
    }

    fn doc_has_math_hook(sid: &str, path: &str, keys_rev: u64, doc_rev: u64, text: &str) -> bool {
        cache::peek_math(sid, path, keys_rev, doc_rev, text.len())
            .unwrap_or_else(|| rune_kit::math::may_have_math(text))
    }

    fn precompute_plan_hook(sid: &str, path: &str, raw_text: &str) -> u64 {
        let before = tall::defer_tick();
        let plan = index::precompute_plan(sid, path, raw_text);
        let tall_deferred = !tall::is_ready() && tall::defer_tick() != before;
        PENDING_PLANS.with(|cell| {
            let mut list = cell.borrow_mut();
            let mut id = NEXT_PLAN_ID.get().wrapping_add(1);
            while id == 0 || list.iter().any(|(k, _, _)| *k == id) {
                id = id.wrapping_add(1);
            }
            NEXT_PLAN_ID.set(id);
            list.push((id, plan, tall_deferred));
            id
        })
    }

    fn install_prebuilt_plan_hook(sid: &str, path: &str, keys_rev: u64, doc_rev: u64, id: u64) {
        if let Some((plan, tall_deferred)) = take_prebuilt_plan(id) {
            if tall_deferred {
                if tall::is_ready() { return; }
                tall::record_deferred_doc(sid, path);
            }
            cache::install_prebuilt_plan(sid, path, keys_rev, doc_rev, plan);
        }
    }

    fn drop_prebuilt_plan_hook(id: u64) { let _dropped = take_prebuilt_plan(id); }

    fn configure_slice_hook<H: 'static>(md: Markdown, a: ConfigureSliceCall<'_>) -> Markdown {
        configure_markdown_slice::<H>(
            md, a.p, a.read_w, a.sid, a.path, a.base, a.found,
            a.highlights, Vec::new(), a.inherited_dir, false,
        )
    }

    fn wire_fence_copy_hook<H: 'static>(
        btn: El, sid: &str, path: &str, vdoc: &Rc<index::VirtualDoc>, body_range: Range<usize>,
    ) -> El {
        let (sid_c, path_c, vdoc_c) = (sid.to_owned(), path.to_owned(), Rc::clone(vdoc));
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            if let Some(h) = core_ops::as_host_mut(s) {
                index::fences::copy_fence_code(h, &sid_c, &path_c, &vdoc_c, body_range.clone(), tx);
            }
        })
    }

    pub(super) fn build_tall_host_ops<H: 'static>() -> TallHostOps {
        TallHostOps {
            configure_slice: configure_slice_hook::<H>,
            enforce_budget: cache::enforce_budget_after_growth,
            evict_all: cache::evict_all,
            math_gen_tracked,
            fence_open: blocks::fence_open,
            is_fence_close: blocks::is_fence_close,
            wire_fence_copy: wire_fence_copy_hook::<H>,
        }
    }

    pub(super) fn build<H: 'static>() -> WorkspaceMarkdownHooks {
        WorkspaceMarkdownHooks {
            rendered: rendered_hook::<H>,
            sync_markdown_find: sync_markdown_find_hook,
            reveal_rendered_match: reveal_rendered_match_hook,
            scroll_to_heading_rendered: scroll_to_heading_rendered_hook,
            source_heading_line: actions::source_heading_line,
            has_pending_fence_syntax: cache::has_pending_fence_syntax,
            step_pending_fence_syntax: cache::step_pending_fence_syntax,
            evict_doc: cache::evict_doc,
            evict_session: cache::evict_session,
            evict_slot_id: cache::evict_slot_id,
            has_trimmable_cache: cache::has_trimmable_cache,
            rest_trim_cache: cache::rest_trim_cache,
            tls_estimated_bytes: cache::tls_estimated_bytes,
            doc_has_math: doc_has_math_hook,
            precompute_plan: precompute_plan_hook,
            install_prebuilt_plan: install_prebuilt_plan_hook,
            drop_prebuilt_plan: drop_prebuilt_plan_hook,
        }
    }
}
