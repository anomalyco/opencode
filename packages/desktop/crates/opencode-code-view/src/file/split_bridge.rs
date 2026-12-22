//! Safe `Copy` function-pointer hook table, load-state tracking, and unloaded placeholders for the
//! lazy `workspace_file` WebAssembly split chunk (`CodeViewer`, pose certification, pooled syntax
//! cache/polling, and in-file Find).
//!
//! Compiled strictly under `target_arch = "wasm32"` (`opencode-code-view` has no `build.rs`
//! check-cfg for split web builds). Native builds bypass this module completely with direct calls.
//! `opencode-desktop` invokes [`install_eager`] synchronously before Frame 0 on unsplit `wasm32`
//! builds and invokes [`install_hooks`] exclusively inside its lazy `workspace_file` chunk loader
//! on split builds, keeping `workspace_code.wasm` free of static edges into the split file bodies.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Align, El, TextStyle, Tracked, Tx, col, el, row, text};

use super::cache::OFF_UI_MIN_BYTES;
use super::state::{CodeDocState, Content, ContentEvent, digits_for};
use super::view::CodeViewer;
use crate::highlight::next_content_id;
use crate::prepared::{
    Prepared, PreparedFind, PreparedPrewarm, PrewarmChunks, prepare_find_impl,
    prewarm_prepared_impl,
};
use crate::{LINE_H, SourceLines, drop_off_ui};

/// Matches `CodeLook::label` (`look.rs`) without pulling `CodeLook::new` into eager code.
const LABEL: TextStyle = TextStyle::new(12.5, 450.0).lh(18.0).tracking(-0.04);

/// Load lifecycle mirrored from `opencode-desktop`'s `workspace_file` split loader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorkspaceFileLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type BuildViewerFn = fn(&mut dyn Any, &dyn Any, &Pal) -> El;
type StepMatchFn = fn(&mut CodeDocState, &str, bool, &mut Tx);
type PrewarmPreparedFn = fn(&PreparedPrewarm<'_>) -> PrewarmChunks;
type PrepareFindFn = fn(&SourceLines, String) -> PreparedFind;
type ReloadFn = fn(&mut dyn Any);
type WireRecoveryFn = fn(El, bool) -> El;

#[derive(Clone, Copy)]
struct WorkspaceFileHooks {
    build_viewer: BuildViewerFn,
    pose_scroll_candidate: fn(&CodeDocState) -> bool,
    pose_scroll_key: fn(&CodeDocState) -> u64,
    has_cached_highlights: fn(&CodeDocState) -> bool,
    highlight_bytes: fn(&CodeDocState) -> usize,
    clear_highlights_off_ui: fn(&mut CodeDocState) -> bool,
    drop_find_slab_off_ui: fn(&mut CodeDocState) -> bool,
    release_buffers_off_ui: fn(&mut CodeDocState),
    reset_syntax_state: fn(&mut CodeDocState, usize),
    has_pending_highlights: fn(&CodeDocState) -> bool,
    needs_highlight_poll: fn(&CodeDocState) -> bool,
    poll_highlights: fn(&mut CodeDocState) -> bool,
    refresh: fn(&mut CodeDocState, Prepared),
    find_recompute: fn(&mut CodeDocState),
    find_step: StepMatchFn,
    prewarm_prepared: PrewarmPreparedFn,
    prepare_find: PrepareFindFn,
}

thread_local! {
    static HOOKS: Cell<Option<WorkspaceFileHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<WorkspaceFileLoadState> = const { Cell::new(WorkspaceFileLoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadFn>> = const { Cell::new(None) };
    static HOST_WIRE_RECOVERY: Cell<Option<WireRecoveryFn>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_FIND: Cell<bool> = const { Cell::new(false) };
}

fn wire_recovery_for<S: 'static>(btn: El, stale: bool) -> El {
    btn.on_press(move |s: &mut S, tx: &mut Tx| {
        tx.instant();
        if stale {
            if let Some(reload) = HOST_RELOAD.get() {
                reload(s);
            }
            return;
        }
        request_retry();
    })
}

/// Registers host wake, stale-build reload, and recovery-button wiring callbacks for host `S`.
pub fn register_host<S: 'static>(wake: fn(), reload: ReloadFn) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
    HOST_WIRE_RECOVERY.set(Some(wire_recovery_for::<S>));
}

/// Returns the current mirrored load phase for host close and driver reset coordination.
#[inline]
pub fn load_state() -> WorkspaceFileLoadState {
    LOAD_STATE.get()
}

/// Updates the mirrored load phase and notifies subscribed file regions on transitions.
pub fn set_load_state(next: WorkspaceFileLoadState) {
    let cur = LOAD_STATE.get();
    if cur == next || cur == WorkspaceFileLoadState::Ready {
        return;
    }
    LOAD_STATE.set(next);
    MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
    READY_GEN.with(Tracked::touch);
}

/// Returns `true` when an initial load or explicit retry request is pending.
pub fn has_request() -> bool {
    LOAD_REQ.get() || RETRY_REQ.get()
}

/// Drains and returns `(load_requested, retry_requested)` for the host split driver.
pub fn take_requests() -> (bool, bool) {
    (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
}

/// Returns `true` when at least one unloaded file placeholder rendered since the last install.
pub fn has_deferred_rendered() -> bool {
    DEFERRED_RENDERED.get()
}

/// Clears transient per-window deferred-render tracking and resets an in-flight `Loading` phase
/// back to `Idle` when the host window closes (preserving `Ready` and `Failed` phases).
pub fn discard_on_close() {
    DEFERRED_RENDERED.set(false);
    if LOAD_STATE.get() == WorkspaceFileLoadState::Loading {
        set_load_state(WorkspaceFileLoadState::Idle);
    }
}

/// Drains and returns whether any `CodeDocState` skipped `recompute_matches()` while unloaded.
pub fn take_deferred_find() -> bool {
    DEFERRED_FIND.replace(false)
}

/// Runs a deferred `recompute_matches()` on `doc` if one was skipped while `workspace_file` was unloaded.
pub fn flush_deferred_find(doc: &mut CodeDocState) -> bool {
    if !doc.deferred_refind {
        return false;
    }
    doc.deferred_refind = false;
    if !doc.find_open() {
        return false;
    }
    find_recompute(doc);
    doc.pose_epoch = doc.pose_epoch.wrapping_add(1);
    true
}

/// Installs the live `workspace_file` hook table for host `S` and returns whether any unloaded
/// file placeholder had been rendered.
pub fn install_hooks<S: 'static>() -> bool {
    HOOKS.set(Some(WorkspaceFileHooks {
        build_viewer: build_viewer_hook::<S>,
        pose_scroll_candidate: CodeDocState::pose_scroll_candidate_impl,
        pose_scroll_key: CodeDocState::pose_scroll_key_impl,
        has_cached_highlights: CodeDocState::has_cached_highlights_impl,
        highlight_bytes: CodeDocState::highlight_bytes_impl,
        clear_highlights_off_ui: CodeDocState::clear_highlights_off_ui_impl,
        drop_find_slab_off_ui: CodeDocState::drop_find_slab_off_ui_impl,
        release_buffers_off_ui: CodeDocState::release_buffers_off_ui_impl,
        reset_syntax_state: CodeDocState::reset_syntax_state_impl,
        has_pending_highlights: CodeDocState::has_pending_highlights_impl,
        needs_highlight_poll: CodeDocState::needs_highlight_poll_impl,
        poll_highlights: CodeDocState::poll_highlights_impl,
        refresh: CodeDocState::refresh_impl,
        find_recompute: CodeDocState::recompute_matches_impl,
        find_step: CodeDocState::step_match_impl,
        prewarm_prepared: prewarm_prepared_impl,
        prepare_find: prepare_find_impl,
    }));
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    DEFERRED_RENDERED.replace(false)
}

/// Synchronously installs `workspace_file` hooks before Frame 0 on unsplit `wasm32` builds.
pub fn install_eager<S: 'static>() {
    let _deferred = install_hooks::<S>();
    set_load_state(WorkspaceFileLoadState::Ready);
}

// --- Split-chunk-only hook targets (reachable strictly via `install_hooks` or `*_impl`) ---

fn build_viewer_hook<S: 'static>(viewer: &mut dyn Any, s: &dyn Any, p: &Pal) -> El {
    let (Some(viewer), Some(s)) = (
        viewer.downcast_mut::<Option<CodeViewer<S>>>().and_then(Option::take),
        s.downcast_ref::<S>(),
    ) else {
        return col();
    };
    viewer.build_impl(s, p)
}

// --- Eager dispatchers and unloaded fallbacks (no static edges into split bodies) ---

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if LOAD_STATE.get() == WorkspaceFileLoadState::Idle
        && !LOAD_REQ.replace(true)
        && let Some(wake) = HOST_WAKE.get()
    {
        wake();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), WorkspaceFileLoadState::Failed { stale: false }) {
        return;
    }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(WorkspaceFileLoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn defer_load() {
    subscribe_ready();
    DEFERRED_RENDERED.set(true);
    request_load();
}

pub(super) fn pose_scroll_candidate(doc: &CodeDocState) -> bool {
    HOOKS.get().is_some_and(|h| (h.pose_scroll_candidate)(doc))
}

pub(super) fn pose_scroll_key(doc: &CodeDocState) -> u64 {
    HOOKS.get().map_or(0, |h| (h.pose_scroll_key)(doc))
}

pub(super) fn has_cached_highlights(doc: &CodeDocState) -> bool {
    HOOKS.get().is_some_and(|h| (h.has_cached_highlights)(doc))
}

pub(super) fn highlight_bytes(doc: &CodeDocState) -> usize {
    HOOKS.get().map_or(0, |h| (h.highlight_bytes)(doc))
}

pub(super) fn clear_highlights_off_ui(doc: &mut CodeDocState) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.clear_highlights_off_ui)(doc);
    }
    doc.last_web_gen.set(rune_kit::syntax::web_ready_generation());
    false
}

pub(super) fn drop_find_slab_off_ui(doc: &mut CodeDocState) -> bool {
    HOOKS.get().is_some_and(|h| (h.drop_find_slab_off_ui)(doc))
}

pub(super) fn release_buffers_off_ui(doc: &mut CodeDocState) {
    if let Some(h) = HOOKS.get() {
        (h.release_buffers_off_ui)(doc);
        return;
    }
    doc.deferred_refind = false;
    let large = doc.source.text().len() >= OFF_UI_MIN_BYTES || doc.source.len() > 512;
    let old_source = std::mem::take(&mut doc.source);
    let old_ids = std::mem::take(&mut doc.line_ids);
    doc.replaced_bands = 0..0;
    let old_matches = std::mem::take(&mut doc.matches);
    doc.heights.clear();
    doc.content = Content::Loading;
    if large {
        drop_off_ui((old_source, old_ids, old_matches));
    }
}

pub(super) fn reset_syntax_state(doc: &mut CodeDocState, floor: usize) {
    if let Some(h) = HOOKS.get() {
        (h.reset_syntax_state)(doc, floor);
        return;
    }
    doc.last_web_gen.set(rune_kit::syntax::web_ready_generation());
    doc.content_id = next_content_id();
}

pub(super) fn has_pending_highlights(doc: &CodeDocState) -> bool {
    HOOKS.get().is_some_and(|h| (h.has_pending_highlights)(doc))
}

pub(super) fn needs_highlight_poll(doc: &CodeDocState) -> bool {
    HOOKS.get().is_some_and(|h| (h.needs_highlight_poll)(doc))
}

pub(super) fn poll_highlights(doc: &mut CodeDocState) -> bool {
    HOOKS.get().is_some_and(|h| (h.poll_highlights)(doc))
}

pub(super) fn refresh(doc: &mut CodeDocState, prepared: Prepared) {
    if let Some(h) = HOOKS.get() {
        (h.refresh)(doc, prepared);
        return;
    }
    let _effect = doc.content.step(ContentEvent::LoadedText { size: prepared.source.text().len() });
    doc.trailing = prepared.trailing;
    doc.content_id = prepared.content_id;
    doc.heights.retain_prefix(prepared.prefix_rows);
    let large = doc.source.len() > 512;
    let old_source = std::mem::replace(&mut doc.source, prepared.source);
    let old_ids = std::mem::replace(&mut doc.line_ids, prepared.line_ids);
    doc.replaced_bands = prepared.replaced_bands;
    let old_matches = std::mem::take(&mut doc.matches);
    if large {
        drop_off_ui((old_source, old_ids, old_matches));
    }
    doc.digits = digits_for(doc.line_count());
    doc.cursor = doc.cursor.min(doc.lines().max(1));
    if doc.hovered_line.is_some_and(|n| n as usize > doc.line_count()) {
        doc.hovered_line = None;
    }
    doc.scroll.clear_deferred_hover();
    doc.restart_find();
    find_recompute(doc);
    doc.bump_keys_impl();
}

pub(super) fn find_recompute(doc: &mut CodeDocState) {
    if let Some(h) = HOOKS.get() {
        doc.deferred_refind = false;
        (h.find_recompute)(doc);
        return;
    }
    let want = doc.find_open() && !doc.find_query_str().is_empty() && !doc.source.is_empty();
    doc.deferred_refind = want;
    if want {
        DEFERRED_FIND.set(true);
    }
    if !doc.matches.is_empty() {
        doc.matches.clear();
    }
    if !doc.find_open() && doc.matches.capacity() > 0 {
        doc.matches.shrink_to_fit();
    }
}

pub(super) fn find_step(doc: &mut CodeDocState, scroll_key: &str, forward: bool, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() {
        (h.find_step)(doc, scroll_key, forward, tx);
    }
}

pub(crate) fn prewarm_prepared(req: &PreparedPrewarm<'_>) -> PrewarmChunks {
    HOOKS.get().map_or_else(|| (Vec::new(), None), |h| (h.prewarm_prepared)(req))
}

pub(crate) fn prepare_find(source: &SourceLines, query: String) -> Option<PreparedFind> {
    HOOKS.get().map(|h| (h.prepare_find)(source, query))
}

pub(super) fn build_viewer<S: 'static>(viewer: CodeViewer<S>, s: &S, p: &Pal) -> El {
    if let Some(h) = HOOKS.get() {
        let mut slot = Some(viewer);
        return (h.build_viewer)(&mut slot, s, p);
    }
    if let Some(view) = unloaded_non_text_view((viewer.get)(s), p, &viewer.key) {
        return view;
    }
    let key = viewer.key;
    defer_load();
    unloaded_file_surface(p, &key)
}

fn unloaded_non_text_view(st: &CodeDocState, p: &Pal, root_key: &str) -> Option<El> {
    let base = || col().key(root_key.to_owned()).w_full().grow(1.0).min_h(0.0).fill(p.bg_base).center();
    match st.content() {
        Content::Loading => Some(
            base().child(text(opencode_i18n::t!("rune.file.loading")).font(LABEL).color(p.muted)),
        ),
        Content::Failed { what, why } => Some(
            base()
                .gap(4.0)
                .px(24.0)
                .child(text(what.clone()).key("file-read-failed").font(LABEL).color(p.text))
                .child(text(why.clone()).font(LABEL).color(p.muted).wrap().max_w(448.0).align(Align::Center)),
        ),
        Content::Missing => {
            let name = opencode_kit::path::basename(st.path());
            Some(base().child(
                text(opencode_i18n::t!("plugin.file.tab.notFound", name = name)).font(LABEL).color(p.muted),
            ))
        }
        Content::Binary { size } => Some(base().child(
            text(opencode_i18n::t!("rune.file.binary", size = *size)).font(LABEL).color(p.muted),
        )),
        Content::Text { .. } => None,
    }
}

fn recovery_button(p: &Pal, stale: bool) -> El {
    let label = if stale {
        opencode_i18n::t!("rune.plugins.reload")
    } else {
        opencode_i18n::t!("common.retry")
    };
    let btn = row()
        .role("button")
        .label_static(label)
        .h(24.0)
        .px(10.0)
        .center()
        .radius(4.0)
        .fill(p.layer2)
        .border(0.5, p.border)
        .hover(p.hover)
        .press(p.pressed)
        .focusable(true)
        .focus_default(p)
        .child(text(label).font(UI).color(p.text));
    match HOST_WIRE_RECOVERY.get() {
        Some(wire) => wire(btn, stale),
        None => btn,
    }
}

fn unloaded_file_surface(p: &Pal, viewer_key: &str) -> El {
    let state = LOAD_STATE.get();
    let inputs = (
        p.theme,
        p.generation,
        p.dark,
        opencode_i18n::locale().id(),
        opencode_i18n::direction() as u8,
        state,
    );
    let inner = with_prefixed_key("wf-view-", viewer_key, |rkey| {
        rune::region_with(rkey, inputs, || {
            subscribe_ready();
            match state {
                WorkspaceFileLoadState::Failed { stale } => col()
                    .w_full()
                    .h_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .fill(p.bg_base)
                    .center()
                    .gap(8.0)
                    .px(24.0)
                    .child(
                        text(opencode_i18n::t!("plugin.file.view.loadFailed"))
                            .key("status")
                            .font(UI)
                            .color(p.muted)
                            .wrap()
                            .align(Align::Center),
                    )
                    .child(recovery_button(p, stale).key("action")),
                WorkspaceFileLoadState::Idle
                | WorkspaceFileLoadState::Loading
                | WorkspaceFileLoadState::Ready => {
                    const BARS: [(&str, f32); 6] = [
                        ("sk-0", 210.0),
                        ("sk-1", 320.0),
                        ("sk-2", 164.0),
                        ("sk-3", 280.0),
                        ("sk-4", 240.0),
                        ("sk-5", 136.0),
                    ];
                    let loading = opencode_i18n::t!("rune.file.loading");
                    let bar = p.text.alpha(if p.dark { 0.058 } else { 0.065 });
                    let mut body = col()
                        .w_full()
                        .h_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .pt(8.0)
                        .fill(p.bg_base)
                        .role("status")
                        .label_static(loading)
                        .child(
                            row()
                                .key("status-bar")
                                .w_full()
                                .h(LINE_H)
                                .px(16.0)
                                .center_y()
                                .child(text(loading).key("status").font(UI).color(p.faint)),
                        );
                    for &(sk, w) in &BARS {
                        body = body.child(
                            row()
                                .key(sk)
                                .w_full()
                                .h(LINE_H)
                                .px(16.0)
                                .center_y()
                                .child(el().w(w).shrink().min_w(0.0).h(10.0).radius(4.0).fill(bar)),
                        );
                    }
                    body
                }
            }
        })
    });
    col().key(viewer_key).w_full().h_full().grow(1.0).shrink().min_h(0.0).child(inner)
}
