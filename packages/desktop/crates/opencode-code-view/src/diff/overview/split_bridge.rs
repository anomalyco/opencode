//! Safe `Copy` function-pointer hook table, `DiffOverviewCoreOps` back-edge table, load-state
//! tracking, and zero-shift `RAIL_W` spacer for the lazy `diff_overview` WebAssembly split chunk.
//!
//! Compiled strictly under `target_arch = "wasm32"` (`opencode-code-view` has no `build.rs`
//! check-cfg for split web builds). Native builds bypass this module completely with direct calls.
//! `opencode-desktop` calls [`install_eager`] synchronously before Frame 0 on unsplit `wasm32`,
//! fetches [`DiffOverviewCoreOps`] from `workspace_diff` via `diff_overview_core_ops`, and calls
//! [`install_hooks`] strictly inside its lazy `diff_overview` chunk loader on split builds.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tracked, Tx, col, el};
use rune_kit::diff::{DiffMode, DiffRowMeta, DiffState, FileDiff, LineRef, Side};

use super::index::{CommentedLines, SavedCommentsVersion};
use super::{
    DiffOverview, MIN_OVERVIEW_ROWS, MIN_VIEW_W, RAIL_W, RailEffects, RailEvent, RailMode,
    ViewportLive, jump_to_row_impl, painted_thumb_rect, scroll_viewport_rect, step_rail_impl, view,
};
use crate::HEADER_H;
use crate::diff::state::{DiffDocState, state_ops};
use crate::notes::LineNotes;

/// Load lifecycle mirrored from `opencode-desktop`'s `diff_overview` split loader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DiffOverviewLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type GetDiffMut<S> = Rc<dyn Fn(&mut S) -> &mut DiffDocState>;
type BuildRailFn = fn(
    &DiffDocState,
    &Pal,
    &str,
    bool,
    &dyn Any,
    Option<SavedCommentsVersion<'_>>,
    Option<CommentedLines<'_>>,
) -> Option<(El, Option<El>)>;
type ForEachFindHitFn = fn(&DiffDocState, &mut dyn FnMut(usize, Side, u32, bool));

/// `workspace_diff`-owned helper pointers passed into `diff_overview` so `diff_overview.wasm`
/// keeps zero direct static edges into `DiffState`/`state_ops`, `FileDiff::path`, `DiffFind`, or
/// eager `ViewportLive` thumb updates (avoiding hoisting them into `shared.wasm`).
#[derive(Clone, Copy)]
pub struct DiffOverviewCoreOps {
    row_count: fn(&DiffState) -> usize,
    visible_rows: fn(&DiffState) -> Range<usize>,
    files: fn(&DiffState) -> &[FileDiff],
    files_ptr: fn(&DiffState) -> usize,
    file_path: fn(&FileDiff) -> &str,
    keys_rev: fn(&DiffState) -> u64,
    mode: fn(&DiffState) -> DiffMode,
    only: fn(&DiffState) -> Option<usize>,
    collapsed: fn(&DiffState, usize) -> bool,
    row_meta: fn(&DiffState, usize) -> Option<DiffRowMeta>,
    row_of_line: fn(&DiffState, usize, Side, u32) -> Option<usize>,
    scroll_to_file: fn(&mut DiffState, usize, &mut Tx),
    scroll_to_line: fn(&mut DiffState, usize, LineRef, &mut Tx),
    find_rev: fn(&DiffDocState) -> u64,
    for_each_find_hit: ForEachFindHitFn,
    viewport_apply_scroll: fn(&ViewportLive, f32, f32, f32, bool),
    viewport_write_thumb: fn(&ViewportLive, [f32; 4], bool),
    viewport_snap_thumb: fn(&ViewportLive, [f32; 4]),
    viewport_thumb_h: fn(&ViewportLive) -> f32,
    viewport_scroll_rect: fn(f32, f32, f32, f32) -> [f32; 4],
    viewport_painted_rect: fn(f32, f32, f32) -> [f32; 4],
    viewport_clear: fn(&ViewportLive),
    path_split: fn(&str) -> (&str, &str),
    diff_label: fn() -> &'static str,
}

#[derive(Clone, Copy)]
struct DiffOverviewHooks {
    build_rail: BuildRailFn,
    clear: fn(&mut DiffOverview),
    estimated_bytes: fn(&DiffOverview) -> usize,
    step_rail: fn(&mut RailMode, RailEvent) -> RailEffects,
    jump_to_row: fn(&mut DiffDocState, usize, &mut Tx),
}

thread_local! {
    static CORE_OPS: Cell<Option<DiffOverviewCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<DiffOverviewHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<DiffOverviewLoadState> = const { Cell::new(DiffOverviewLoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static ACTIVE_MOUNTS: Cell<u32> = const { Cell::new(0) };
    static RETRY_ON_MOUNT: Cell<bool> = const { Cell::new(false) };
}

fn for_each_find_hit_impl(doc: &DiffDocState, f: &mut dyn FnMut(usize, Side, u32, bool)) {
    for (file, side, line, active) in doc.find_hit_lines() {
        f(file, side, line, active);
    }
}
fn viewport_snap_thumb_impl(vp: &ViewportLive, next: [f32; 4]) { vp.thumb_rect.snap(next); }
fn viewport_thumb_h_impl(vp: &ViewportLive) -> f32 { vp.thumb_rect.get()[3] }
fn diff_label_impl() -> &'static str { opencode_i18n::t!("rune.diff.label") }

/// Builds the `workspace_diff`-resident core helper table for `diff_overview`.
#[inline(never)]
pub fn build_core_ops() -> DiffOverviewCoreOps {
    DiffOverviewCoreOps {
        row_count: state_ops::row_count,
        visible_rows: state_ops::visible_rows,
        files: state_ops::files,
        files_ptr: DiffState::files_ptr,
        file_path: FileDiff::path,
        keys_rev: state_ops::keys_rev,
        mode: state_ops::mode,
        only: state_ops::only,
        collapsed: state_ops::collapsed,
        row_meta: state_ops::row_meta,
        row_of_line: state_ops::row_of_line,
        scroll_to_file: state_ops::scroll_to_file,
        scroll_to_line: state_ops::scroll_to_line,
        find_rev: DiffDocState::find_rev,
        for_each_find_hit: for_each_find_hit_impl,
        viewport_apply_scroll: ViewportLive::apply_scroll,
        viewport_write_thumb: ViewportLive::write_thumb,
        viewport_snap_thumb: viewport_snap_thumb_impl,
        viewport_thumb_h: viewport_thumb_h_impl,
        viewport_scroll_rect: scroll_viewport_rect,
        viewport_painted_rect: painted_thumb_rect,
        viewport_clear: ViewportLive::clear,
        path_split: opencode_kit::path::split,
        diff_label: diff_label_impl,
    }
}

/// Installs [`DiffOverviewCoreOps`] before `diff_overview` hooks execute (idempotent).
pub fn install_core_ops(ops: DiffOverviewCoreOps) {
    if CORE_OPS.get().is_none() { CORE_OPS.set(Some(ops)); }
}

/// Returns `true` once [`DiffOverviewCoreOps`] has been installed.
#[inline]
pub fn has_core_ops() -> bool { CORE_OPS.get().is_some() }

/// Registers the host wake callback invoked when an eligible overview rail requests a load/retry.
pub fn register_host(wake: fn()) { HOST_WAKE.set(Some(wake)); }

/// Returns the current mirrored load phase.
#[inline]
pub fn load_state() -> DiffOverviewLoadState { LOAD_STATE.get() }
/// Returns `true` when an initial load or next-mount retry request is pending.
#[inline]
pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
/// Drains and returns `(load_requested, retry_requested)` for the host split driver.
#[inline]
pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
/// Returns `true` when at least one unloaded overview spacer rendered since the last install.
#[inline]
pub fn has_deferred_rendered() -> bool { DEFERRED_RENDERED.get() }

/// Updates mirrored load state without regressing `Ready` or terminal `Failed { stale: true }`,
/// bumping `MEMO_GEN` and `READY_GEN` so subscribed diff regions repaint immediately on settle.
pub fn set_load_state(next: DiffOverviewLoadState) {
    let prev = LOAD_STATE.get();
    if prev == next
        || prev == DiffOverviewLoadState::Ready
        || (matches!(prev, DiffOverviewLoadState::Failed { stale: true }) && next != DiffOverviewLoadState::Ready)
    {
        return;
    }
    LOAD_STATE.set(next);
    if matches!(next, DiffOverviewLoadState::Failed { stale: false }) && ACTIVE_MOUNTS.get() == 0 {
        RETRY_ON_MOUNT.set(true);
    }
    MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
    READY_GEN.with(Tracked::touch);
}

/// Clears pending requests and transient per-window render tracking when the host closes
/// without regressing `LOAD_STATE` while the driver preserves its shared in-flight `SplitSlot`.
pub fn reset_on_close() {
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    DEFERRED_RENDERED.set(false);
    ACTIVE_MOUNTS.set(0);
    HOST_WAKE.set(None);
    if matches!(LOAD_STATE.get(), DiffOverviewLoadState::Failed { stale: false }) {
        RETRY_ON_MOUNT.set(true);
    }
}

fn build_rail_hook<S: 'static>(
    doc: &DiffDocState,
    p: &Pal,
    root_key: &str,
    sticky_cap: bool,
    get_mut: &dyn Any,
    saved_comments_version: Option<SavedCommentsVersion<'_>>,
    commented_lines: Option<CommentedLines<'_>>,
) -> Option<(El, Option<El>)> {
    let get_mut = get_mut.downcast_ref::<GetDiffMut<S>>()?;
    view::build_rail_erased(doc, p, root_key, sticky_cap, get_mut, saved_comments_version, commented_lines)
}

/// Installs the live `diff_overview` hook table for host `S` and returns whether any unloaded
/// spacer had rendered.
#[inline(never)]
pub fn install_hooks<S: 'static>() -> bool {
    HOOKS.set(Some(DiffOverviewHooks {
        build_rail: build_rail_hook::<S>,
        clear: DiffOverview::clear_impl,
        estimated_bytes: DiffOverview::estimated_bytes_impl,
        step_rail: step_rail_impl,
        jump_to_row: jump_to_row_impl,
    }));
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    RETRY_ON_MOUNT.set(false);
    ACTIVE_MOUNTS.set(0);
    DEFERRED_RENDERED.replace(false)
}

/// Synchronously installs `DiffOverviewCoreOps` and hooks before Frame 0 on unsplit `wasm32`.
pub fn install_eager<S: 'static>() {
    install_core_ops(build_core_ops());
    let _deferred = install_hooks::<S>();
    set_load_state(DiffOverviewLoadState::Ready);
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn wake_host() {
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn request_load() {
    if LOAD_STATE.get() == DiffOverviewLoadState::Idle && !LOAD_REQ.replace(true) {
        wake_host();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), DiffOverviewLoadState::Failed { stale: false }) {
        return;
    }
    let prev_retry = RETRY_REQ.replace(true);
    let prev_load = LOAD_REQ.replace(true);
    if !prev_retry || !prev_load {
        wake_host();
    }
}

pub(super) fn on_eligible_ready() {
    if HOOKS.get().is_some() { return; }
    match LOAD_STATE.get() {
        DiffOverviewLoadState::Idle => { DEFERRED_RENDERED.set(true); request_load(); }
        DiffOverviewLoadState::Loading => DEFERRED_RENDERED.set(true),
        DiffOverviewLoadState::Failed { stale: false } if RETRY_ON_MOUNT.replace(false) => {
            DEFERRED_RENDERED.set(true);
            request_retry();
        }
        DiffOverviewLoadState::Failed { .. } | DiffOverviewLoadState::Ready => {}
    }
}

fn on_spacer_mount(eligible_now: bool) {
    if HOOKS.get().is_some() { return; }
    ACTIVE_MOUNTS.set(ACTIVE_MOUNTS.get().saturating_add(1));
    if eligible_now
        && matches!(LOAD_STATE.get(), DiffOverviewLoadState::Failed { stale: false })
        && RETRY_ON_MOUNT.replace(false)
    {
        DEFERRED_RENDERED.set(true);
        request_retry();
    }
}

fn on_spacer_unmount() {
    if HOOKS.get().is_some() { return; }
    let next = ACTIVE_MOUNTS.get().saturating_sub(1);
    ACTIVE_MOUNTS.set(next);
    if next == 0 && matches!(LOAD_STATE.get(), DiffOverviewLoadState::Failed { stale: false }) {
        RETRY_ON_MOUNT.set(true);
    }
}

fn build_spacer(p: &Pal, root_key: &str, sticky_cap: bool, collapsed: bool) -> El {
    let rail = with_prefixed_key(root_key, "-overview", |k| col().key(k));
    if collapsed { return rail.w(0.0).h(0.0); }
    let cap = sticky_cap.then(|| {
        el().key("header-cap").w(RAIL_W).h(HEADER_H).fill(p.bg_base)
            .border_sides([0.0, 0.0, 1.0, 0.5], p.border).border_layout()
    });
    let track = with_prefixed_key(root_key, "-overview-track", |k| col().key(k))
        .w(RAIL_W).grow(1.0).min_h(0.0).fill(p.code_bg)
        .border_sides([0.0, 0.0, 0.0, 0.5], p.border_muted);
    rail.w(RAIL_W).h_full().children(cap).child(track)
}

// One-shot host-width seed when a fresh `DiffOverview` attaches to an already-mounted host key
// (e.g. `std::mem::replace` on Review refresh, where unchanged geometry suppresses `on_layout_tx`).
fn seed_host_width(doc: &DiffDocState, root_key: &str) -> f32 {
    let view_w = doc.overview.view_w.get();
    if view_w > 0.0 { return view_w; }
    if let Some(w) = with_prefixed_key(root_key, "-overview-host", |hk| rune::memo::layout_with(hk, |r| r[2]))
        && w.is_finite()
        && w > 0.0
    {
        doc.overview.view_w.set(w);
        return w;
    }
    view_w
}

#[inline(never)]
fn build_unloaded_rail(doc: &DiffDocState, p: &Pal, root_key: &str, sticky_cap: bool) -> Option<(El, bool)> {
    let total = state_ops::row_count(&doc.state);
    if total < MIN_OVERVIEW_ROWS {
        doc.overview.viewport.clear_gate();
        return None;
    }
    let vis = state_ops::visible_rows(&doc.state);
    let overflow_confirmed = if vis.is_empty() {
        // `DiffState::show_only` and fresh documents reset `visible_rows` to `0..0`; wait for
        // `on_visible_rows_changed` / `on_scroll` to confirm overflow before fetching.
        doc.overview.overflowing.set(None);
        false
    } else if vis.start == 0 && vis.end >= total {
        doc.overview.overflowing.set(Some(false));
        doc.overview.viewport.clear_gate();
        return None;
    } else {
        doc.overview.overflowing.set(Some(true));
        true
    };
    let view_w = seed_host_width(doc, root_key);
    if view_w > 0.0 && view_w < MIN_VIEW_W {
        doc.overview.viewport.clear_gate();
        return None;
    }
    let state = LOAD_STATE.get();
    if matches!(state, DiffOverviewLoadState::Ready | DiffOverviewLoadState::Failed { stale: true }) {
        doc.overview.viewport.clear_gate();
        return None;
    }
    let wide = view_w >= MIN_VIEW_W;
    let eligible_now = wide && overflow_confirmed;
    if eligible_now {
        doc.overview.viewport.clear_gate();
    } else {
        doc.overview.viewport.arm_gate(wide, overflow_confirmed);
    }
    subscribe_ready();
    DEFERRED_RENDERED.set(true);
    let collapsed = match state {
        DiffOverviewLoadState::Idle => { if eligible_now { request_load(); } false }
        DiffOverviewLoadState::Loading => false,
        DiffOverviewLoadState::Failed { stale: false } => {
            let retrying = RETRY_REQ.get()
                || (eligible_now && RETRY_ON_MOUNT.replace(false))
                || (!eligible_now && RETRY_ON_MOUNT.get());
            if retrying && eligible_now { request_retry(); }
            !retrying
        }
        DiffOverviewLoadState::Failed { stale: true } | DiffOverviewLoadState::Ready => true,
    };
    Some((build_spacer(p, root_key, sticky_cap, collapsed), eligible_now))
}

fn wire_spacer_lifecycle<S: 'static>(rail: El, eligible_now: bool) -> El {
    let rail = if eligible_now {
        rail.on_mount(|_: &mut S, tx: &mut Tx| { tx.live_only(); on_spacer_mount(true); })
    } else {
        rail.on_mount(|_: &mut S, tx: &mut Tx| { tx.live_only(); on_spacer_mount(false); })
    };
    rail.on_unmount(|_: &mut S, tx: &mut Tx| { tx.live_only(); on_spacer_unmount(); })
}

#[allow(clippy::type_complexity)]
pub(crate) fn build_rail<S: 'static>(
    s: &S,
    p: &Pal,
    root_key: &str,
    sticky_cap: bool,
    get: &Rc<dyn Fn(&S) -> &DiffDocState>,
    get_mut: &GetDiffMut<S>,
    notes: Option<&dyn LineNotes<S>>,
) -> Option<(El, Option<El>)> {
    let doc = (get)(s);
    if let Some(h) = HOOKS.get() {
        if let Some(n) = notes {
            let mut version = |path: &str| n.saved_comments_version(s, path);
            let mut lines = |path: &str| n.commented_lines(s, path);
            let version: SavedCommentsVersion<'_> = &mut version;
            let lines: CommentedLines<'_> = &mut lines;
            return (h.build_rail)(doc, p, root_key, sticky_cap, get_mut, Some(version), Some(lines));
        }
        return (h.build_rail)(doc, p, root_key, sticky_cap, get_mut, None, None);
    }
    build_unloaded_rail(doc, p, root_key, sticky_cap)
        .map(|(rail, measured)| (wire_spacer_lifecycle::<S>(rail, measured), None))
}

pub(in crate::diff) fn clear(o: &mut DiffOverview) {
    if let Some(h) = HOOKS.get() { (h.clear)(o); } else { o.clear_unloaded(); }
}

pub(in crate::diff) fn estimated_bytes(o: &DiffOverview) -> usize {
    HOOKS.get().map_or(0, |h| (h.estimated_bytes)(o))
}

pub(super) fn step_rail(mode: &mut RailMode, ev: RailEvent) -> RailEffects {
    HOOKS.get().map_or_else(RailEffects::default, |h| (h.step_rail)(mode, ev))
}

pub(super) fn jump_to_row(doc: &mut DiffDocState, row: usize, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() { (h.jump_to_row)(doc, row, tx); }
}

/// Inline accessors used strictly by `diff_overview`-resident code (`mod.rs`, `view.rs`, `index.rs`).
pub(super) mod ops {
    use std::ops::Range;

    use rune::Tx;
    use rune_kit::diff::{DiffMode, DiffRowMeta, DiffState, FileDiff, LineRef, Side};

    use super::{CORE_OPS, DiffDocState, ViewportLive};

    #[inline] pub(in super::super) fn row_count(st: &DiffState) -> usize { CORE_OPS.get().map_or(0, |o| (o.row_count)(st)) }
    #[inline] pub(in super::super) fn visible_rows(st: &DiffState) -> Range<usize> { CORE_OPS.get().map_or(0..0, |o| (o.visible_rows)(st)) }
    #[inline] pub(in super::super) fn files(st: &DiffState) -> &[FileDiff] { CORE_OPS.get().map_or(&[], |o| (o.files)(st)) }
    #[inline] pub(in super::super) fn files_ptr(st: &DiffState) -> usize { CORE_OPS.get().map_or(0, |o| (o.files_ptr)(st)) }
    #[inline] pub(in super::super) fn file_path(f: &FileDiff) -> &str { CORE_OPS.get().map_or("", |o| (o.file_path)(f)) }
    #[inline] pub(in super::super) fn keys_rev(st: &DiffState) -> u64 { CORE_OPS.get().map_or(0, |o| (o.keys_rev)(st)) }
    #[inline] pub(in super::super) fn mode(st: &DiffState) -> DiffMode { CORE_OPS.get().map_or(DiffMode::Unified, |o| (o.mode)(st)) }
    #[inline] pub(in super::super) fn only(st: &DiffState) -> Option<usize> { CORE_OPS.get().and_then(|o| (o.only)(st)) }
    #[inline] pub(in super::super) fn collapsed(st: &DiffState, f: usize) -> bool { CORE_OPS.get().is_some_and(|o| (o.collapsed)(st, f)) }
    #[inline] pub(in super::super) fn row_meta(st: &DiffState, i: usize) -> Option<DiffRowMeta> { CORE_OPS.get().and_then(|o| (o.row_meta)(st, i)) }
    #[inline] pub(in super::super) fn row_of_line(st: &DiffState, f: usize, side: Side, line: u32) -> Option<usize> { CORE_OPS.get().and_then(|o| (o.row_of_line)(st, f, side, line)) }
    #[inline] pub(in super::super) fn scroll_to_file(st: &mut DiffState, f: usize, tx: &mut Tx) { if let Some(o) = CORE_OPS.get() { (o.scroll_to_file)(st, f, tx); } }
    #[inline] pub(in super::super) fn scroll_to_line(st: &mut DiffState, f: usize, lr: LineRef, tx: &mut Tx) { if let Some(o) = CORE_OPS.get() { (o.scroll_to_line)(st, f, lr, tx); } }
    #[inline] pub(in super::super) fn find_rev(doc: &DiffDocState) -> u64 { CORE_OPS.get().map_or(0, |o| (o.find_rev)(doc)) }
    #[inline] pub(in super::super) fn for_each_find_hit(doc: &DiffDocState, mut f: impl FnMut(usize, Side, u32, bool)) {
        if let Some(o) = CORE_OPS.get() { (o.for_each_find_hit)(doc, &mut f); }
    }
    #[inline] pub(in super::super) fn viewport_apply_scroll(vp: &ViewportLive, off_y: f32, max_y: f32, view_y: f32, snap: bool) { if let Some(o) = CORE_OPS.get() { (o.viewport_apply_scroll)(vp, off_y, max_y, view_y, snap); } }
    #[inline] pub(in super::super) fn viewport_write_thumb(vp: &ViewportLive, next: [f32; 4], snap: bool) { if let Some(o) = CORE_OPS.get() { (o.viewport_write_thumb)(vp, next, snap); } }
    #[inline] pub(in super::super) fn viewport_snap_thumb(vp: &ViewportLive, next: [f32; 4]) { if let Some(o) = CORE_OPS.get() { (o.viewport_snap_thumb)(vp, next); } }
    #[inline] pub(in super::super) fn viewport_thumb_h(vp: &ViewportLive) -> f32 { CORE_OPS.get().map_or(0.0, |o| (o.viewport_thumb_h)(vp)) }
    #[inline] pub(in super::super) fn viewport_scroll_rect(off_y: f32, max_y: f32, view_y: f32, rail_h: f32) -> [f32; 4] { CORE_OPS.get().map_or([0.0; 4], |o| (o.viewport_scroll_rect)(off_y, max_y, view_y, rail_h)) }
    #[inline] pub(in super::super) fn viewport_painted_rect(ratio: f32, frac: f32, rail_h: f32) -> [f32; 4] { CORE_OPS.get().map_or([0.0; 4], |o| (o.viewport_painted_rect)(ratio, frac, rail_h)) }
    #[inline] pub(in super::super) fn viewport_clear(vp: &ViewportLive) { if let Some(o) = CORE_OPS.get() { (o.viewport_clear)(vp); } }
    #[inline] pub(in super::super) fn path_split(path: &str) -> (&str, &str) { CORE_OPS.get().map_or(("", path), |o| (o.path_split)(path)) }
    #[inline] pub(in super::super) fn diff_label() -> &'static str { CORE_OPS.get().map_or("", |o| (o.diff_label)()) }
}
