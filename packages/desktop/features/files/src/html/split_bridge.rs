//! Safe function-pointer hook table, `workspace_code` core back-edge, and load-state tracking
//! for the lazy `workspace_html` WebAssembly chunk (`dom_lite`, `entities`, `parse`, `style`,
//! rendering, Find slab scanning/reveal, and `estimated_bytes`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-files` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_core_for`] and [`install_for`] synchronously before Frame 0
//! on unsplit `wasm32` builds, and loads [`HtmlCoreOps`] (from `workspace_code`) plus
//! `WorkspaceHtmlHooks` (from `workspace_html`) concurrently on split builds.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::sync::Arc;

use opencode_code_view::CodeDocState;
use opencode_search::SlabMatch;
use opencode_ui::palette::Pal;
use rune::{El, TextHighlight, Tx, col};

use super::Page;
use crate::cache_budget::EvictedPreview;
use crate::markdown::ReadWidth;
use crate::{FilesHost, FilesPane, SessionFiles};

/// Load lifecycle mirrored from `opencode-desktop`'s `workspace_html` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed {
        stale: bool,
    },
}

/// `Copy` table of `workspace_code`-owned helpers invoked by `workspace_html` on settlement so the
/// lazy chunk never coerces `H` to `dyn FilesHost` or pulls `FilesPane` mutation into `shared.wasm`.
#[derive(Clone, Copy)]
pub struct HtmlCoreOps {
    reparse_open: fn(&mut dyn Any, &mut Tx) -> bool,
}

/// Heap-boxed Find highlight callback crossing the non-generic `view` split hook.
pub(super) type HtmlMarksBox = Box<dyn Fn(&Arc<Page>, usize) -> Vec<TextHighlight> + 'static>;

/// Packed arguments for the `view` split hook (keeps hook arity `1`).
pub(super) struct ViewCall<'a> {
    pub sid: &'a str,
    pub path: &'a str,
    pub p: &'a Pal,
    pub doc: &'a Arc<Page>,
    pub width: ReadWidth,
    pub has_pose: bool,
    pub marks: HtmlMarksBox,
}

#[derive(Clone, Copy)]
struct WorkspaceHtmlHooks {
    parse: fn(&str) -> Option<Arc<Page>>,
    view: fn(ViewCall<'_>) -> El,
    scan: fn(&Page, &str) -> Vec<SlabMatch>,
    reveal_hit: fn(&Page, &str, &str, &SlabMatch, &mut Tx),
    estimated_bytes: fn(&Page) -> usize,
}

thread_local! {
    static CORE_OPS: Cell<Option<HtmlCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<WorkspaceHtmlHooks>> = const { Cell::new(None) };
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED: Cell<bool> = const { Cell::new(false) };
}

/// Builds the `workspace_code`-owned helper table for host `H`.
#[inline(never)]
pub fn build_core_ops<H: FilesHost + 'static>() -> HtmlCoreOps {
    HtmlCoreOps { reparse_open: reparse_open_impl::<H> }
}

/// Registers an [`HtmlCoreOps`] table (idempotent) for the current UI thread.
#[inline(never)]
pub fn install_core_ops(ops: HtmlCoreOps) {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(ops));
    }
}

/// Builds and registers [`HtmlCoreOps`] (idempotent) synchronously before Frame 0 on unsplit web.
#[inline(never)]
pub fn install_core_for<H: FilesHost + 'static>() {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(build_core_ops::<H>()));
    }
}

/// Returns `true` once [`HtmlCoreOps`] has been registered on this thread.
#[inline]
pub fn has_core_ops() -> bool {
    CORE_OPS.get().is_some()
}

/// Re-parses resident unparsed HTML documents through the registered `workspace_code` table.
pub fn reparse_pending_host(host: &mut dyn Any, tx: &mut Tx) -> bool {
    let Some(core) = CORE_OPS.get() else { return false };
    (core.reparse_open)(host, tx)
}

/// Registers the host wake callback used to schedule `workspace_html` chunk loads.
pub fn register_host(wake: fn()) {
    HOST_WAKE.set(Some(wake));
}

/// Returns the current mirrored loader state.
#[inline]
pub fn load_state() -> LoadState {
    LOAD_STATE.get()
}

/// Updates the mirrored loader phase (ignoring redundant transitions or transitions out of `Ready`).
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next || cur == LoadState::Ready {
        return;
    }
    LOAD_STATE.set(next);
}

#[inline]
pub fn has_request() -> bool {
    LOAD_REQ.get() || RETRY_REQ.get()
}

pub fn take_requests() -> (bool, bool) {
    (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
}

#[inline]
pub fn has_deferred() -> bool {
    DEFERRED.get()
}

#[inline]
pub fn take_deferred() -> bool {
    DEFERRED.replace(false)
}

/// Clears deferred parse state when the window closes before the chunk settles.
pub fn reset_on_close() {
    DEFERRED.set(false);
    if !matches!(LOAD_STATE.get(), LoadState::Ready | LoadState::Failed { stale: true }) {
        LOAD_STATE.set(LoadState::Idle);
    }
}

/// Installs the live `WorkspaceHtmlHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    set_state(LoadState::Ready);
}

#[inline]
pub(super) fn is_loaded() -> bool {
    HOOKS.get().is_some()
}

fn request_load() {
    if LOAD_STATE.get() == LoadState::Idle
        && !LOAD_REQ.replace(true)
        && let Some(wake) = HOST_WAKE.get()
    {
        wake();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) {
        return;
    }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_state(LoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

pub(super) fn parse_loaded(source: &str) -> Option<Arc<Page>> {
    HOOKS.get().and_then(|h| (h.parse)(source))
}

pub(crate) fn parse_if_loaded(path: &str, source: &str) -> Option<Arc<Page>> {
    super::is_deferrable(path, source).then(|| parse_loaded(source)).flatten()
}

pub(super) fn parse(path: &str, source: &str) -> Option<Arc<Page>> {
    if !super::is_deferrable(path, source) {
        return None;
    }
    if let Some(h) = HOOKS.get() {
        return (h.parse)(source);
    }
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: true }) {
        DEFERRED.set(true);
    }
    request_load();
    None
}

pub(crate) fn retry_if_failed(path: &str) {
    if HOOKS.get().is_some() || !super::is_html_path(path) {
        return;
    }
    if matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) {
        DEFERRED.set(true);
        request_retry();
    }
}

pub(crate) fn on_open_preview(ws: &mut SessionFiles, path: &str) {
    if !super::is_html_path(path) {
        return;
    }
    if ws.evicted_previews.get(path) == Some(&EvictedPreview::Html) {
        let _restored = ws.restore_evicted_preview(path);
    }
    if HOOKS.get().is_some() || ws.html.contains_key(path) {
        return;
    }
    match LOAD_STATE.get() {
        LoadState::Idle => {
            if ws.docs.get(path).is_some_and(|d| d.content().is_text() && super::is_deferrable(path, d.text())) {
                DEFERRED.set(true);
                request_load();
            }
        }
        LoadState::Failed { stale: false } => {
            let oversized = ws.docs.get(path).is_some_and(|d| d.content().is_text() && !super::is_deferrable(path, d.text()));
            if !oversized {
                DEFERRED.set(true);
                request_retry();
            }
        }
        LoadState::Loading | LoadState::Ready | LoadState::Failed { stale: true } => {}
    }
}

pub(super) fn view(call: ViewCall<'_>) -> El {
    if let Some(h) = HOOKS.get() {
        return (h.view)(call);
    }
    DEFERRED.set(true);
    request_load();
    col()
}

pub(super) fn scan(page: &Page, query: &str) -> Vec<SlabMatch> {
    HOOKS.get().map_or_else(Vec::new, |h| (h.scan)(page, query))
}

pub(super) fn reveal_hit(page: &Page, sid: &str, path: &str, hit: &SlabMatch, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() {
        (h.reveal_hit)(page, sid, path, hit, tx);
    }
}

pub(super) fn estimated_bytes(page: &Page) -> usize {
    HOOKS.get().map_or(0, |h| (h.estimated_bytes)(page))
}

fn is_reparse_candidate(ws: &SessionFiles, path: &str, doc: &CodeDocState) -> bool {
    !ws.html.contains_key(path)
        && !ws.evicted_previews.contains_key(path)
        && doc.content().is_text()
        && super::is_deferrable(path, doc.text())
}

fn reparse_open_impl<H: FilesHost + 'static>(host: &mut dyn Any, tx: &mut Tx) -> bool {
    let Some(s) = host.downcast_mut::<H>() else { return false };
    let has_candidate = s
        .files_untracked()
        .sessions
        .values()
        .any(|ws| ws.docs.iter().any(|(path, doc)| is_reparse_candidate(ws, path, doc)));
    if !has_candidate {
        return false;
    }
    reparse_open_pane(s.files_mut(), tx)
}

fn reparse_open_pane(pane: &mut FilesPane, tx: &mut Tx) -> bool {
    let FilesPane { shown, sessions, .. } = pane;
    let mut reparsed = false;
    for (sid, ws) in sessions {
        let pending: Vec<String> = ws
            .docs
            .iter()
            .filter(|(path, doc)| is_reparse_candidate(ws, path, doc))
            .map(|(path, _)| path.clone())
            .collect();
        for path in pending {
            let Some(page) = ws.docs.get(&path).and_then(|d| parse_loaded(d.text())) else {
                continue;
            };
            let is_shown = shown.as_ref().is_some_and(|(s, p)| s == sid && p == &path);
            let find_query = if is_shown && !ws.is_forced_source(&path) {
                ws.docs
                    .get(&path)
                    .filter(|d| d.find_open() && !d.find_input.text.is_empty())
                    .map(|d| d.find_input.text.clone())
            } else {
                None
            };
            ws.html.insert(path.clone(), Arc::clone(&page));
            ws.docs_rev = ws.docs_rev.wrapping_add(1);
            if let Some(query) = find_query
                && ws.html_find.sync(&page, &query)
            {
                ws.html_find.reveal(sid, &path, tx);
            }
            reparsed = true;
        }
    }
    reparsed
}

/// Cold HTML preview bindings reachable exclusively through [`install_for`].
mod cold {
    use rune::El;

    use super::{ViewCall, WorkspaceHtmlHooks};
    use crate::html::{self, Page};

    fn view_hook<H: 'static>(call: ViewCall<'_>) -> El {
        html::view_impl::<H>(call.sid, call.path, call.p, call.doc, call.width, call.has_pose, call.marks)
    }

    pub(super) fn build<H: 'static>() -> WorkspaceHtmlHooks {
        WorkspaceHtmlHooks {
            parse: Page::parse_impl,
            view: view_hook::<H>,
            scan: Page::scan_impl,
            reveal_hit: Page::reveal_hit_impl,
            estimated_bytes: Page::estimated_bytes_impl,
        }
    }
}
