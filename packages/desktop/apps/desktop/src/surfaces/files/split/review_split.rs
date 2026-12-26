//! Lazy WebAssembly code-splitting boundary (`#[rune::split("workspace_review")]`) for
//! `opencode-feature-review`, `surfaces::review`, `plugin_host::native::diff`, and the Review
//! tree/filter/line-comment paths, decoupled from `workspace_code.wasm`.
//!
//! Per-window state lives inside [`WORKSPACE_CODE_SPLIT`] (`0` new `App` fields, `0` new
//! `StateSlots`, `0` explicitly declared `WakeKey`s; `SplitSlot::new_with` mints its wake key
//! internally). `REVIEW` insertion is deferred until this chunk initializes on split `wasm32`.
//! Helpers owned by `workspace_code` (`tree_scroll`, `tree_icons`, `panel_chrome`, syntax waker,
//! and `CodeViewCoreOps`) cross `#[rune::split("workspace_code", symbol = "workspace_review_core_ops")]`
//! so `rune-cli/src/split/graph.rs` halts traversal and avoids spilling them into `shared.wasm`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::cell::Cell;
use std::collections::HashSet;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::collections::VecDeque;
use std::sync::OnceLock;

use opencode_code_view::ExpandMode;
use opencode_feature_review::{self as review_feat, Anchor, ChangeMode, ReviewPane};
use opencode_kit::servers::ServerKey;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::el;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use rune::icon;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::lazy::{LazyState, LazyView};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::split::{SplitSlot, slot};
use rune::{El, KeyEvent, Tx, Waker};
use rune_kit::diff::{DiffMode, FileStatus};
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use rune_theme_opencode::tree_icons;
use serde_json::Value;
use session_view::palette::Pal;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::pending::{PendingReviewAction, replay_review};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::{WORKSPACE_CODE_SPLIT, drain_with_opt_tx, ensure_code_requested};
use super::{DiffViewArgs, FileTreeArgs, ReviewFixtureSummary};
use crate::App;
use crate::line_comments::{Range as CommentRange, Spot as CommentSpot, Surface as CommentSurface};
use crate::plugin_host::native::{diff, tree as ptree};
use crate::plugin_host::ui::nodes as pnodes;
use crate::shell::memory_reclaim::{SweepMode, trim};
use crate::surfaces::review::{self, REVIEW};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::surfaces::split::{
    LoadPhase, failed_pane, loading_pane, push_bounded, slot_failed_stale, toast_load_failure,
    wake_app,
};

/// `Copy` vtable of plain function pointers returned across `#[rune::split("workspace_review")]`.
#[derive(Clone, Copy)]
pub(crate) struct WorkspaceReviewModule {
    pub(crate) init_state: fn(&mut App, Option<Waker>, Option<DiffMode>, Option<ExpandMode>),
    pub(crate) poll_review: fn(&mut App, &mut Tx) -> bool,
    pub(crate) key_diff: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) find_focused: fn(&App) -> bool,
    pub(crate) show_review: fn(&mut App, &str, &mut Tx),
    pub(crate) open_review: fn(&mut App, &str),
    pub(crate) prepare_route: fn(&mut App, &str),
    pub(crate) ensure_session_review: fn(&mut App, &str),
    pub(crate) prefetch_review_vcs: fn(&mut App, &str),
    pub(crate) refresh_review_on_open: fn(&mut App, &str),
    pub(crate) note_review_event: fn(&mut App, &str, &Value) -> bool,
    pub(crate) note_review_branch_updated: fn(&mut App, &str, Option<String>),
    pub(crate) set_review_change_mode: fn(&mut App, ChangeMode),
    pub(crate) set_session_change_mode: fn(&mut App, &str, ChangeMode, bool),
    pub(crate) set_review_diff_mode: fn(&mut App, DiffMode),
    pub(crate) set_review_expand_mode: fn(&mut App, ExpandMode),
    pub(crate) diff_mode: fn(&App) -> DiffMode,
    pub(crate) set_review_pane_width: fn(&mut App, &str, f32) -> bool,
    pub(crate) seed_review_pane_width: fn(&mut App, &str, f32) -> bool,
    pub(crate) clear_deferred_review_pane_widths: fn(&App),
    pub(crate) sync_settled_review_pane_widths: fn(&mut App) -> bool,
    pub(crate) request_review_file_text: fn(&mut App, usize),
    pub(crate) open_review_for_session: fn(&mut App, &str, Option<ChangeMode>, Option<DiffMode>, Option<&str>, Option<u32>, &mut Tx),
    pub(crate) focus_review_change: fn(&mut App, &str, &str, Option<&Anchor>, &mut Tx) -> bool,
    pub(crate) open_change: fn(&mut App, &str, &str, Option<&Anchor>, &mut Tx) -> String,
    pub(crate) expand_review_dir: fn(&mut App, &str, &str, bool),
    pub(crate) sync_narrow_review_wrap: fn(&mut App),
    pub(crate) review_fixture_summary: fn(&App, &str) -> ReviewFixtureSummary,
    pub(crate) review_file_status: fn(&App, &str, &str) -> Option<FileStatus>,
    pub(crate) diff_has_read_scope: fn(&App, &str, ChangeMode, bool) -> bool,
    pub(crate) diff_totals: fn(&App, &str) -> (usize, u32, u32),
    pub(crate) diff_files: fn(&App, &str) -> Vec<opencode_plugin_spec::DiffFile>,
    pub(crate) diff_source: fn(&App, &str) -> ChangeMode,
    pub(crate) diff_sources: fn(&App, &str) -> &'static [ChangeMode],
    pub(crate) diff_status: fn(&App, &str) -> &'static str,
    pub(crate) diff_error: fn(&App, &str) -> Option<String>,
    pub(crate) diff_stamp: fn(&App, &str) -> u64,
    pub(crate) diff_active: fn(&App, &str) -> Option<String>,
    pub(crate) diff_has_session: fn(&App, &str) -> bool,
    pub(crate) diff_focus: fn(&mut App, &str, &str, &mut Tx),
    pub(crate) diff_retry: fn(&mut App, &str),
    pub(crate) diff_filtered_paths: fn(&App, &str, &str) -> Vec<String>,
    pub(crate) diff_totals_version: fn(&App, &str) -> (usize, u32, u32),
    pub(crate) diff_meta_version: fn(&App, &str) -> u64,
    pub(crate) diff_tree_version: fn(&App, &str) -> u64,
    pub(crate) diff_version: fn(&App, &str) -> diff::DiffVersion,
    pub(crate) diff_view_version: fn(&App, &str) -> u64,
    pub(crate) diff_narrow_version: fn(&App, &str) -> u64,
    pub(crate) diff_view: fn(&App, &Pal, DiffViewArgs) -> El,
    pub(crate) tree_reveal_review: fn(&mut App, &str, &str, &mut Tx),
    pub(crate) tree_view_review: fn(&App, &Pal, FileTreeArgs) -> El,
    pub(crate) filter_candidates: fn(&App, &str, &str) -> (Vec<String>, Option<String>),
    pub(crate) filter_open_review: fn(&mut App, &str, &str, &mut Tx),
    pub(crate) filter_set_highlight: fn(&mut App, &str, Option<String>, Option<&mut Tx>),
    pub(crate) lc_other_file: fn(&App, &CommentSpot) -> bool,
    pub(crate) lc_view_selection: fn(&App, &CommentSpot) -> Option<CommentRange>,
    pub(crate) lc_set_view_selection: fn(&mut App, &CommentSpot, Option<CommentRange>),
    pub(crate) lc_line_preview: fn(&App, &CommentSpot, CommentRange) -> Option<String>,
    pub(crate) lc_showing_review: fn(&App, &str, &str) -> Option<CommentSurface>,
    pub(crate) lc_scroll_to_lines: fn(&mut App, &CommentSpot, CommentRange, &mut Tx),
    pub(crate) mr_forget_closed_session: fn(&mut App, &str),
    pub(crate) mr_review_sweep_plan: fn(&mut App, SweepMode) -> trim::ReviewSweepPlan,
    pub(crate) mr_note_review_visibility: fn(&mut App, bool),
    pub(crate) mr_release_closed_review: fn(&mut App, &str) -> bool,
    pub(crate) mr_prune_review: fn(&mut App, &[String], &HashSet<String>, &HashSet<String>, SweepMode, trim::ReviewSweepPlan),
    #[cfg(feature = "perf-monitor")]
    pub(crate) perf_bytes: fn(&App) -> usize,
}

fn build() -> WorkspaceReviewModule {
    WorkspaceReviewModule {
        init_state: init_state_impl,
        poll_review: review::poll_system_impl,
        key_diff: diff::key_impl,
        find_focused: find_focused_impl,
        show_review: |s, sid, tx| review_feat::show(s, sid, tx),
        open_review: diff::open_review_impl,
        prepare_route: diff::prepare_route_impl,
        ensure_session_review: |s, sid| {
            if s.review_surface_visible() { review_feat::ensure_session(s, sid); } else { review_feat::ensure_session_summary(s, sid); }
        },
        prefetch_review_vcs: |s, dir| review_feat::prefetch_vcs(s, dir),
        refresh_review_on_open: |s, sid| review_feat::refresh_on_open(s, sid),
        note_review_event: |s, ty, d| review_feat::note_event(s, ty, d),
        note_review_branch_updated: |s, dir, br| review_feat::note_branch_updated(s, dir, br),
        set_review_change_mode: |s, m| review_feat::set_mode(s, m),
        set_session_change_mode: |s, sid, m, wait| {
            if wait { s.kernel.slots.get_mut(&REVIEW).wait_for_listing(sid); }
            review_feat::set_session_mode(s, sid, m);
        },
        set_review_diff_mode: |s, m| review_feat::set_diff_mode(s, m),
        set_review_expand_mode: |s, m| review_feat::set_expand_mode(s, m),
        diff_mode: |s| s.kernel.slots.get(&REVIEW).diff_mode,
        set_review_pane_width: review::set_review_pane_width_impl,
        seed_review_pane_width: review::seed_review_pane_width_impl,
        clear_deferred_review_pane_widths: review::clear_deferred_review_pane_widths_impl,
        sync_settled_review_pane_widths: review::sync_settled_review_pane_widths_impl,
        request_review_file_text: |s, f| review_feat::request_file_text(s, f),
        open_review_for_session: |s, sid, m, v, p, l, tx| review_feat::open_for_session(s, sid, m, v, p, l, tx),
        focus_review_change: |s, sid, p, a, tx| review_feat::focus_change(s, sid, p, a, tx),
        open_change: crate::tool_open::open_change_impl,
        expand_review_dir: |s, sid, p, o| review_feat::expand_folder(s, sid, p, o),
        sync_narrow_review_wrap: sync_narrow_review_wrap_impl,
        review_fixture_summary: review_fixture_summary_impl,
        review_file_status: review_file_status_impl,
        diff_has_read_scope: diff::has_read_scope_impl,
        diff_totals: diff::totals_impl,
        diff_files: diff::files_impl,
        diff_source: diff::source_impl,
        diff_sources: diff::sources_impl,
        diff_status: diff::status_impl,
        diff_error: diff::error_impl,
        diff_stamp: diff::stamp_impl,
        diff_active: diff::active_impl,
        diff_has_session: diff::has_session_impl,
        diff_focus: diff::focus_impl,
        diff_retry: diff::retry_impl,
        diff_filtered_paths: diff::filtered_paths_impl,
        diff_totals_version: diff::totals_version_impl,
        diff_meta_version: diff::meta_version_impl,
        diff_tree_version: diff::tree_version_impl,
        diff_version: diff::version_impl,
        diff_view_version: diff::view_version_impl,
        diff_narrow_version: diff::narrow_version_impl,
        diff_view: diff::view_impl,
        tree_reveal_review: ptree::reveal_review_impl,
        tree_view_review: ptree::view_review_impl,
        filter_candidates: pnodes::filter_review_candidates_impl,
        filter_open_review: pnodes::filter_open_review_impl,
        filter_set_highlight: pnodes::filter_review_set_highlight_impl,
        lc_other_file: crate::line_comments::other_file_impl,
        lc_view_selection: crate::line_comments::review_view_selection_impl,
        lc_set_view_selection: crate::line_comments::review_set_view_selection_impl,
        lc_line_preview: crate::line_comments::review_line_preview_impl,
        lc_showing_review: crate::line_comments::showing_review_impl,
        lc_scroll_to_lines: crate::line_comments::review_scroll_to_lines_impl,
        mr_forget_closed_session: |s, sid| s.kernel.slots.get_mut(&REVIEW).remove_session(sid),
        mr_review_sweep_plan: trim::review_sweep_plan_impl,
        mr_note_review_visibility: trim::note_review_visibility_impl,
        mr_release_closed_review: trim::release_closed_review_session_impl,
        mr_prune_review: trim::prune_review_impl,
        #[cfg(feature = "perf-monitor")]
        perf_bytes: |s| s.kernel.slots.try_untracked(&REVIEW).map_or(0, ReviewPane::estimated_bytes),
    }
}

fn init_state_impl(s: &mut App, waker: Option<Waker>, diff_mode: Option<DiffMode>, expand_mode: Option<ExpandMode>) {
    if s.kernel.slots.try_untracked(&REVIEW).is_none() {
        s.kernel.slots.insert(&REVIEW, ReviewPane::default());
    }
    if let Some(w) = waker {
        register_syntax_waker(w.clone());
        s.kernel.slots.get_mut(&REVIEW).set_waker(w);
    }
    if let Some(mode) = diff_mode { s.kernel.slots.get_mut(&REVIEW).diff_mode = mode; }
    if let Some(expand) = expand_mode { s.kernel.slots.get_mut(&REVIEW).expand_mode = expand; }
}

fn find_focused_impl(s: &App) -> bool {
    let review = s.kernel.slots.get(&REVIEW);
    (review.empty_diffs.find_open() && review.empty_diffs.find.input.focused)
        || review.sessions.values().any(|sr| sr.diffs.find_open() && sr.diffs.find.input.focused)
}

fn sync_narrow_review_wrap_impl(s: &mut App) {
    let wrap = s.settings.mobile_diff_wrap;
    if s.kernel.slots.get(&REVIEW).sessions.values().any(|sr| sr.narrow.wraps_otherwise(wrap)) {
        for sr in s.kernel.slots.get_mut(&REVIEW).sessions.values_mut() { sr.narrow.set_wrap(wrap); }
    }
}

fn review_fixture_summary_impl(s: &App, sid: &str) -> ReviewFixtureSummary {
    match s.kernel.slots.get(&REVIEW).sessions.get(sid) {
        Some(r) if r.load.ready() && r.meta.is_empty() => ReviewFixtureSummary::Empty,
        Some(r) if r.load.ready() => {
            let (added, removed) = r.totals();
            ReviewFixtureSummary::Ready { count: r.meta.len(), added, removed }
        }
        _ => ReviewFixtureSummary::Loading,
    }
}

fn review_file_status_impl(s: &App, sid: &str, path: &str) -> Option<FileStatus> {
    let live_base = s.live_server_ref().map(|srv| srv.base.as_str());
    s.kernel.slots.get(&REVIEW).session_for(sid, live_base).and_then(|sr| match sr.tree.get(path) {
        Some(n) if !n.dir => n.data.as_ref().map(|m| m.status),
        Some(_) => sr.meta.iter().find(|m| m.path == path).map(|m| m.status),
        None => None,
    })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[derive(Clone, Copy)]
struct WorkspaceReviewCoreOps {
    attach_tree_width: fn(&str, &str, u64, El) -> El,
    tree_scroll: fn(&Pal, &str, &str, El) -> El,
    page_tree: fn(&mut Tx, &str, &str, i32),
    tree_width_bits: fn(&str, &str) -> u32,
    tree_row: fn(&Pal, &str, u32, Option<bool>, bool) -> El,
    tree_file_icon: fn(&Pal, &str, bool) -> El,
    change_letter: fn(&Pal, FileStatus) -> El,
    status_label: fn(FileStatus) -> &'static str,
    register_syntax_waker: fn(Waker),
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
static REVIEW_CORE_OPS: OnceLock<WorkspaceReviewCoreOps> = OnceLock::new();

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[allow(unused_braces)]
mod core_ops_loader {
    use rune::icon;
    use rune_theme_opencode::tree_icons;

    use super::WorkspaceReviewCoreOps;
    use crate::App;
    use crate::surfaces::review::chrome;

    #[rune::split("workspace_code", symbol = "workspace_review_core_ops")]
    pub(super) async fn load_workspace_review_core_ops() -> WorkspaceReviewCoreOps {
        opencode_code_view::core_ops::install_core_ops();
        WorkspaceReviewCoreOps {
            attach_tree_width: crate::files::view::attach_tree_width::<App>,
            tree_scroll: crate::files::view::tree_scroll::<App>,
            page_tree: crate::files::view::page_tree,
            tree_width_bits: crate::files::view::tree_width_bits,
            tree_row: |p, name, depth, expanded, selected| {
                let glyph = expanded.is_none().then(|| tree_icons::file(name));
                chrome::tree_row_in(p, name, depth, expanded, glyph, selected, chrome::PIERRE)
            },
            tree_file_icon: |p, name, selected| {
                let t = tree_icons::file(name);
                icon(t.icon(), 16.0).color(if selected { t.color(p.dark) } else { p.icon_muted })
            },
            change_letter: chrome::change_letter,
            status_label: chrome::status_label,
            register_syntax_waker: opencode_code_view::register_syntax_waker,
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[allow(unused_braces)]
mod loader {
    use super::{WorkspaceReviewModule, build};

    #[rune::split("workspace_review")]
    pub(super) async fn load_workspace_review_module() -> WorkspaceReviewModule {
        build()
    }
}

fn register_syntax_waker(w: Waker) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(ops) = REVIEW_CORE_OPS.get() { (ops.register_syntax_waker)(w); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    opencode_code_view::register_syntax_waker(w);
}

#[inline]
pub(crate) fn review_attach_tree_width(key: &str, sid: &str, version: u64, list: El) -> El {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { if let Some(o) = REVIEW_CORE_OPS.get() { (o.attach_tree_width)(key, sid, version, list) } else { list } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    crate::files::view::attach_tree_width::<App>(key, sid, version, list)
}

#[inline]
pub(crate) fn review_tree_scroll(p: &Pal, key: &str, sid: &str, rows: El) -> El {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { if let Some(o) = REVIEW_CORE_OPS.get() { (o.tree_scroll)(p, key, sid, rows) } else { rows } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    crate::files::view::tree_scroll::<App>(p, key, sid, rows)
}

#[inline]
pub(crate) fn review_page_tree(tx: &mut Tx, key: &str, sid: &str, pages: i32) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(o) = REVIEW_CORE_OPS.get() { (o.page_tree)(tx, key, sid, pages); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    crate::files::view::page_tree(tx, key, sid, pages);
}

#[inline]
pub(crate) fn review_tree_width_bits(key: &str, sid: &str) -> u32 {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { REVIEW_CORE_OPS.get().map_or(0, |o| (o.tree_width_bits)(key, sid)) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    crate::files::view::tree_width_bits(key, sid)
}

#[inline]
pub(crate) fn review_tree_row(p: &Pal, name: &str, depth: u32, expanded: Option<bool>, selected: bool) -> El {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { if let Some(o) = REVIEW_CORE_OPS.get() { (o.tree_row)(p, name, depth, expanded, selected) } else { el().h(review::chrome::ROW_H) } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    review::chrome::tree_row_in(p, name, depth, expanded, expanded.is_none().then(|| tree_icons::file(name)), selected, review::chrome::PIERRE)
}

#[inline]
pub(crate) fn review_tree_file_icon(p: &Pal, name: &str, selected: bool) -> El {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { if let Some(o) = REVIEW_CORE_OPS.get() { (o.tree_file_icon)(p, name, selected) } else { el().size(16.0, 16.0) } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let t = tree_icons::file(name); icon(t.icon(), 16.0).color(if selected { t.color(p.dark) } else { p.icon_muted }) }
}

#[inline]
pub(crate) fn review_change_letter(p: &Pal, status: FileStatus) -> El {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { REVIEW_CORE_OPS.get().map_or_else(el, |o| (o.change_letter)(p, status)) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    review::chrome::change_letter(p, status)
}

#[inline]
pub(crate) fn review_status_label(status: FileStatus) -> &'static str {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { REVIEW_CORE_OPS.get().map_or("", |o| (o.status_label)(status)) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    review::chrome::status_label(status)
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(super) fn eager_module() -> WorkspaceReviewModule {
    static MOD: OnceLock<WorkspaceReviewModule> = OnceLock::new();
    *MOD.get_or_init(build)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_review_module(s: &App) -> Option<WorkspaceReviewModule> {
    let st = s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT)?;
    (st.phase == LoadPhase::Initialized && st.review.phase == LoadPhase::Initialized)
        .then(|| st.review.slot.value().copied())
        .flatten()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn ready_review_module(_s: &App) -> Option<WorkspaceReviewModule> {
    Some(eager_module())
}

#[inline]
pub(crate) fn is_review_failed(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ignored = s; false }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT)
        .is_some_and(|st| st.phase.is_failed() || st.review.phase.is_failed())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) struct WorkspaceReviewSplit {
    pub(super) slot: SplitSlot<WorkspaceReviewModule>,
    pending: VecDeque<PendingReviewAction>,
    needs_full_bump: Cell<bool>,
    failure_toast_shown: bool,
    pub(super) phase: LoadPhase,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl Default for WorkspaceReviewSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_workspace_review_module),
            pending: VecDeque::new(),
            needs_full_bump: Cell::new(false),
            failure_toast_shown: false,
            phase: LoadPhase::Idle,
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl Drop for WorkspaceReviewSplit {
    fn drop(&mut self) {
        self.slot.clear_waker();
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl WorkspaceReviewSplit {
    pub(super) fn needs_poll(&self) -> bool {
        self.slot.is_loading()
            || self.slot.is_waiting_retry()
            || self.phase.is_requested()
            || (matches!(self.phase, LoadPhase::Idle | LoadPhase::Requested { .. }) && self.slot.value().is_some())
    }

    pub(super) fn needs_code_chunk(&self) -> bool {
        self.needs_poll() || !self.pending.is_empty()
    }

    fn clear_requested_if_idle(&mut self) {
        if self.phase.is_requested() && self.pending.is_empty() && !self.slot.is_loading() && !self.slot.is_waiting_retry() {
            self.phase = LoadPhase::Idle;
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn install_core_ops_when_loaded() -> bool {
    if REVIEW_CORE_OPS.get().is_some() && opencode_code_view::core_ops::has_core_ops() {
        return true;
    }
    if rune::split::is_chunk_loaded("workspace_code")
        && let Some(Ok(ops)) = opencode_kit::async_task::try_block_on_ready(core_ops_loader::load_workspace_review_core_ops())
    {
        let _ops = REVIEW_CORE_OPS.get_or_init(|| ops);
        return opencode_code_view::core_ops::has_core_ops();
    }
    false
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn enqueue(s: &mut App, action: Option<PendingReviewAction>, allow_retry: bool, mut tx: Option<&mut Tx>) {
    if !allow_retry && is_review_failed(s) { return; }
    let mut changed = ensure_code_requested(s, allow_retry, tx.as_deref_mut());
    let (queued_changed, settled) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_CODE_SPLIT);
        if (st.phase.is_failed() || st.review.phase.is_failed()) && !allow_retry {
            (false, false)
        } else {
            if let Some(act) = action { let _evicted = push_bounded(&mut st.review.pending, act); }
            let mut rv_changed = false;
            match st.review.phase {
                LoadPhase::Idle => {
                    st.review.phase = LoadPhase::Requested { retry: false };
                    rv_changed = true;
                }
                LoadPhase::Failed { .. } if allow_retry => {
                    st.review.failure_toast_shown = false;
                    st.review.phase = LoadPhase::Requested { retry: true };
                    rv_changed = true;
                }
                _ => {}
            }
            if let (LoadPhase::Requested { retry }, Some(tx)) = (st.review.phase, tx.as_deref_mut())
                && !st.review.slot.is_waiting_retry()
            {
                if st.review.slot.is_idle() {
                    st.review.phase = LoadPhase::Requested { retry: false };
                    rv_changed |= st.review.slot.load(tx);
                } else if retry && st.review.slot.is_failed() {
                    st.review.phase = LoadPhase::Requested { retry: false };
                    rv_changed |= st.review.slot.retry(tx);
                }
            }
            let code_settled = st.phase != LoadPhase::Initialized && (st.slot.value().is_some() || st.slot.is_failed());
            let review_settled = st.review.slot.value().is_some() || st.review.slot.is_failed();
            let settled = code_settled || review_settled;
            (rv_changed, settled)
        }
    };
    changed |= queued_changed;
    if changed { s.kernel.slots.touch(&WORKSPACE_CODE_SPLIT); }
    if settled { drain_with_opt_tx(s, tx); } else if changed { wake_app(s); }
}

pub(crate) fn request_review_load_from_render(s: &App, full_bump: bool) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let _ignored = (s, full_bump);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if ready_review_module(s).is_some() { return; }
        if full_bump && let Some(st) = s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT) {
            st.review.needs_full_bump.set(true);
        }
        let should = s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT)
            .is_none_or(|st| st.review.phase == LoadPhase::Idle && st.review.slot.is_idle());
        if should {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| {
                if ready_review_module(app).is_none() { enqueue(app, None, false, Some(tx)); }
            }));
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn retry_load(s: &mut App, tx: &mut Tx) {
    enqueue(s, None, true, Some(tx));
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn retain_pending(s: &mut App, mut keep: impl FnMut(&PendingReviewAction) -> bool) -> bool {
    let changed = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_CODE_SPLIT).is_some_and(|st| {
        let before = st.review.pending.len();
        st.review.pending.retain(|a| keep(a));
        let removed = st.review.pending.len() != before;
        if removed {
            st.review.clear_requested_if_idle();
            st.clear_requested_if_idle();
        }
        removed
    });
    if changed { s.kernel.slots.touch(&WORKSPACE_CODE_SPLIT); }
    changed
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn cancel_foreground_for_navigation(s: &mut App) { let _changed = retain_pending(s, |a| !a.is_foreground()); }
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) fn cancel_foreground_for_navigation(_s: &mut App) {}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn cancel_review_opens(s: &mut App) { let _changed = retain_pending(s, |a| !a.is_review_open()); }
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) fn cancel_review_opens(_s: &mut App) {}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn cancel_foreground_opens(s: &mut App) -> bool { retain_pending(s, |a| !a.is_foreground_open()) }
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) fn cancel_foreground_opens(_s: &mut App) -> bool { false }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn cancel_for_server(s: &mut App, key: &ServerKey) {
    let _changed = retain_pending(s, |a| !a.origin().belongs_to_server(key));
}
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) fn cancel_for_server(_s: &mut App, _key: &ServerKey) {}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn prune_stale_pending(s: &mut App) {
    let Some(mut pending) = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_CODE_SPLIT).map(|st| std::mem::take(&mut st.review.pending)) else { return; };
    let before = pending.len();
    pending.retain(|a| a.origin().matches_server(s));
    let removed = pending.len() != before;
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_CODE_SPLIT) {
        st.review.pending = pending;
        if removed {
            st.review.clear_requested_if_idle();
            st.clear_requested_if_idle();
        }
    }
    if removed { s.kernel.slots.touch(&WORKSPACE_CODE_SPLIT); }
}
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) fn prune_stale_pending(_s: &mut App) {}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn fail_review(st: &mut super::WorkspaceCodeSplit, stale: bool, changed: bool) -> (bool, Option<(bool, bool, bool)>) {
    if st.review.phase == (LoadPhase::Failed { stale }) && st.review.pending.is_empty() {
        return (changed, None);
    }
    st.review.phase = LoadPhase::Failed { stale };
    let dropped: Vec<_> = st.review.pending.drain(..).collect();
    let had_explicit = dropped.iter().any(PendingReviewAction::is_explicit_user);
    let show_toast = had_explicit && !st.review.failure_toast_shown;
    if show_toast { st.review.failure_toast_shown = true; }
    let full_bump = st.review.needs_full_bump.replace(false);
    (true, Some((stale, show_toast, full_bump)))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
enum Outcome {
    Pending,
    Failed { stale: bool, show_toast: bool, full_bump: bool },
    Ready {
        became_ready: bool,
        waker: Option<Waker>,
        dmode: Option<DiffMode>,
        emode: Option<ExpandMode>,
        full_bump: bool,
        actions: Vec<PendingReviewAction>,
    },
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let (changed, module, outcome) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_CODE_SPLIT) else { return false; };
        if (st.review.phase == LoadPhase::Idle && st.review.slot.is_idle() && st.review.pending.is_empty())
            || (st.review.phase == LoadPhase::Initialized && st.review.pending.is_empty())
        {
            return false;
        }
        let mut changed = false;
        if let LoadPhase::Requested { retry } = st.review.phase && !st.review.slot.is_waiting_retry() {
            if st.review.slot.is_idle() {
                st.review.phase = LoadPhase::Requested { retry: false };
                changed |= st.review.slot.load(tx);
            } else if retry && st.review.slot.is_failed() {
                st.review.phase = LoadPhase::Requested { retry: false };
                changed |= st.review.slot.retry(tx);
            }
        }
        changed |= st.review.slot.poll(tx);
        if let Some(module) = st.review.slot.value().copied() {
            if st.phase == LoadPhase::Initialized && install_core_ops_when_loaded() {
                let became_ready = st.review.phase != LoadPhase::Initialized;
                if became_ready {
                    st.review.phase = LoadPhase::Initialized;
                    st.review.failure_toast_shown = false;
                }
                let out = Outcome::Ready {
                    became_ready,
                    waker: if became_ready { st.waker.clone() } else { None },
                    dmode: st.pending_diff_mode.take(),
                    emode: st.pending_expand_mode.take(),
                    full_bump: st.review.needs_full_bump.replace(false),
                    actions: st.review.pending.drain(..).collect(),
                };
                (changed || became_ready, Some(module), out)
            } else if let LoadPhase::Failed { stale } = st.phase {
                let (c, failed) = fail_review(st, stale, changed);
                (c, None, failed.map_or(Outcome::Pending, |(stale, show_toast, full_bump)| Outcome::Failed { stale, show_toast, full_bump }))
            } else {
                (changed, None, Outcome::Pending)
            }
        } else if let Some(stale) = slot_failed_stale(&st.review.slot) {
            let (c, failed) = fail_review(st, stale, changed);
            (c, None, failed.map_or(Outcome::Pending, |(stale, show_toast, full_bump)| Outcome::Failed { stale, show_toast, full_bump }))
        } else if let LoadPhase::Failed { stale } = st.phase && st.review.phase.is_requested() && !st.slot.is_loading() {
            let (c, failed) = fail_review(st, stale, changed);
            (c, None, failed.map_or(Outcome::Pending, |(stale, show_toast, full_bump)| Outcome::Failed { stale, show_toast, full_bump }))
        } else {
            st.review.pending.retain(|a| a.origin().token_alive());
            st.review.clear_requested_if_idle();
            st.clear_requested_if_idle();
            (changed, None, Outcome::Pending)
        }
    };
    if changed { s.kernel.slots.touch(&WORKSPACE_CODE_SPLIT); }
    match outcome {
        Outcome::Pending => changed,
        Outcome::Failed { stale, show_toast, full_bump } => {
            if show_toast { toast_load_failure(s, "Review", stale); }
            if full_bump { crate::plugin_host::bump(); } else { crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels); }
            true
        }
        Outcome::Ready { became_ready, waker, dmode, emode, full_bump, actions } => {
            let Some(m) = module else { return changed; };
            if became_ready {
                (m.init_state)(s, waker, dmode, emode);
                if full_bump { crate::plugin_host::bump(); } else { crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels); }
            }
            let drained = !actions.is_empty();
            for action in actions { replay_review(s, m, action, tx); }
            changed || became_ready || drained
        }
    }
}

pub(crate) fn render_lazy_review(s: &App, p: &Pal, key: &str, label: &'static str, compact: bool, f: impl FnOnce(WorkspaceReviewModule) -> El) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ignored = (s, p, key, label, compact); f(eager_module()) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let split = s.kernel.slots.get(&WORKSPACE_CODE_SPLIT);
        if let LazyState::Failed(err) = split.slot.state() && !split.review.slot.is_failed() {
            return failed_pane(p, "workspace-review-split", label, err, retry_load)
                .w_full().h_full().grow(1.0).shrink().min_h(0.0);
        }
        let initialized = split.phase == LoadPhase::Initialized && split.review.phase == LoadPhase::Initialized;
        LazyView::new(&split.review.slot)
            .region(key.to_owned(), label)
            .placeholder(|| loading_pane(p, key, compact))
            .failed(|err| failed_pane(p, "workspace-review-split", label, err, retry_load))
            .ready(|m| if initialized { f(*m) } else { loading_pane(p, key, compact) })
            .finish()
            .w_full().h_full().grow(1.0).shrink().min_h(0.0)
    }
}