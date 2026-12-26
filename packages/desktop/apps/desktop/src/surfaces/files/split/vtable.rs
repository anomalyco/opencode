//! `Copy` vtable and chunk-side state initializer for the `workspace_code` Wasm split chunk.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_feature_files::{self as files_feat, FilesHost, FilesPane, ReplyFileClick};
use opencode_feature_review::Anchor;
use opencode_kit::servers::ServerKey;
use rune::{Cx, El, KeyEvent, Tx, Waker};
use rune_kit::diff::FileDiff;
use rustc_hash::FxHashSet;
use serde_json::Value;
use session_view::palette::Pal;

use super::super::{FILES, pose, reply};
use super::{
    CodeNodeArgs, CustomDiffFileRow, CustomDiffViewArgs, FileTreeArgs, PendingCustomDiff,
    ready_review_module, register_global_hooks,
};
use crate::App;
use crate::line_comments::{Range as CommentRange, Spot as CommentSpot};
use crate::plugin_host::native::{custom_diff, files as pfiles, tree as ptree};
use crate::plugin_host::ui::{code_node, nodes as pnodes};
use crate::shell::memory_reclaim::{self, SweepMode, trim};

/// `Copy` vtable of plain function pointers returned across `#[rune::split("workspace_code")]`.
#[derive(Clone, Copy)]
pub(crate) struct WorkspaceCodeModule {
    pub(crate) init_state: fn(&mut App, Option<Waker>, Vec<PendingCustomDiff>),
    pub(crate) poll_files: fn(&mut App, &mut Tx) -> bool,
    pub(crate) poll_reply_links: fn(&mut App, &mut Tx) -> bool,
    pub(crate) key_files: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) render_video_overlay: fn(&App, &Pal, &mut Cx<App>) -> Vec<El>,
    pub(crate) key_video_overlay: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) ensure_workspace_files: fn(&mut App, &str),
    pub(crate) refresh_workspace_tree: fn(&mut App, &str, bool),
    pub(crate) toggle_workspace_dir: fn(&mut App, &str),
    pub(crate) ensure_file_loaded: fn(&mut App, &str, &str),
    pub(crate) reload_file: fn(&mut App, &str, &str),
    pub(crate) read_file: fn(&mut App, &str, &str, bool),
    pub(crate) prepare_preview_reload: fn(&mut App, &str, &str) -> bool,
    pub(crate) open_file_at: fn(&mut App, &str, bool, Option<(u32, u32)>, &mut Tx),
    pub(crate) open_file_for_session: fn(&mut App, &str, &str, bool, Option<(u32, u32)>, bool, &mut Tx),
    pub(crate) open_file_viewer: fn(&mut App, &str, &str, bool, Option<(u32, u32)>, bool, &mut Tx),
    pub(crate) open_file_source: fn(&mut App, &str, &str, bool, Option<(u32, u32)>, bool, &mut Tx),
    pub(crate) open_file_or_page: fn(&mut App, &str, bool, &mut Tx),
    pub(crate) show_html_source: fn(&mut App, &str, &str),
    pub(crate) filtered_sidebar_files: fn(&App, &str) -> Vec<String>,
    pub(crate) filtered_files: fn(&App, &str, &str) -> Vec<String>,
    pub(crate) submit_files_filter: fn(&mut App, &mut Tx),
    pub(crate) request_sidebar_file_search: fn(&mut App),
    pub(crate) request_file_search: fn(&mut App, &str, &str),
    pub(crate) open_reply_link: fn(&mut App, &str, &mut Tx),
    pub(crate) click_reply_link: fn(&mut App, &str, ReplyFileClick, &mut Tx),
    pub(crate) open_link: fn(&mut App, &str, Option<&str>, &str, &mut Tx),
    pub(crate) reply_code_links: fn(&App, &str, &str, bool) -> Option<Rc<HashMap<String, Option<String>>>>,
    pub(crate) reply_media_sources: fn(&App, &str, &[(&str, Option<&str>)], bool) -> Vec<Option<String>>,
    pub(crate) reply_versions: fn(&App, &str) -> (u64, u64),
    pub(crate) toggle_rendered: fn(&mut App, &str, &str, &mut Tx),
    pub(crate) set_file_wrap: fn(&mut App, &str, &str, bool),
    pub(crate) sync_rendered_find: fn(&mut App, &str, &str, &mut Tx) -> bool,
    pub(crate) file_find_step: fn(&mut App, &str, &str, bool, &mut Tx),
    pub(crate) scroll_to_heading: fn(&mut App, &str, &str, &str, &mut Tx),
    pub(crate) files_visible: fn(&App) -> bool,
    pub(crate) close_file_tab: fn(&mut App, &str, &str),
    pub(crate) files_filter_focused: fn(&App) -> bool,
    pub(crate) blur_files_filter: fn(&mut App) -> bool,
    pub(crate) find_focused: fn(&App) -> bool,
    pub(crate) has_fullscreen_video: fn(&App) -> bool,
    pub(crate) observe_window_full_screen: fn(&App, bool),
    pub(crate) link_tip_prepare: fn(&App),
    pub(crate) enter_reply_fullscreen: fn(&mut App, &str, Rc<dyn AsRef<rune::Player>>, &mut Tx),
    pub(crate) reload_wrap_prefs: fn(&mut App),
    pub(crate) local_workspace_files: fn(&App, &str, &str, usize) -> Vec<String>,
    pub(crate) markdown_quote_visible: fn(&App, &str, &str) -> bool,
    pub(crate) selected_lines: fn(&App, &str, &str) -> Option<Option<(u32, u32)>>,
    pub(crate) watch_connected: fn(&mut App, bool),
    pub(crate) watch_on_event: fn(&mut App, &str, &Value, &str),
    pub(crate) pose_bottom_corners: fn(&App, &str, &str, f32) -> Option<[f32; 2]>,
    pub(crate) pose_chrome_stamp: fn(&App) -> u64,
    pub(crate) pose_narrow_owns: fn(&App) -> bool,
    pub(crate) has_pending_work: fn(&App) -> bool,
    pub(crate) is_certifiable_quiet: fn(&App) -> bool,
    pub(crate) any_pending_docs: fn() -> bool,
    pub(crate) tree_width_generation: fn() -> u64,
    #[cfg(target_arch = "wasm32")]
    pub(crate) blur_files_find: fn(&mut App) -> bool,
    // Retained forwarder for `session/timeline/tool_open.rs` (delegates to `workspace_review`).
    pub(crate) focus_review_change: fn(&mut App, &str, &str, Option<&Anchor>, &mut Tx) -> bool,
    pub(crate) files_on_open_picker: fn(&mut App, &str, String, bool),
    pub(crate) files_tree_can_request: fn(&App, &str, Option<&str>, Option<&str>) -> bool,
    pub(crate) files_doc_missing: fn(&App, &str, &str) -> bool,
    pub(crate) files_doc_binary: fn(&App, &str, &str) -> bool,
    pub(crate) files_version: fn(&App, &str) -> u64,
    pub(crate) files_missing_version: fn(&App, &str, &str) -> Option<(bool, bool)>,
    pub(crate) files_tree_version: fn(&App, &str) -> u64,
    pub(crate) files_doc_version: fn(&App, &str, &str) -> u64,
    pub(crate) files_view: fn(&App, &Pal, &str, &str, bool) -> El,
    pub(crate) tree_expand_workspace: fn(&mut App, &str, &str, bool),
    pub(crate) tree_reveal: fn(&mut App, &str, &str),
    pub(crate) tree_filter_paths: fn(&[String], &str) -> Vec<String>,
    pub(crate) tree_view: fn(&App, &Pal, FileTreeArgs) -> El,
    pub(crate) custom_diff_create: fn(&App, String, u64, u64, Vec<FileDiff>, usize) -> Result<(), String>,
    pub(crate) custom_diff_flush: fn(&mut App),
    pub(crate) custom_diff_reap: fn(&mut App, &str, Option<u64>),
    pub(crate) custom_diff_focus: fn(&mut App, &str, u64, &str),
    pub(crate) custom_diff_close: fn(&mut App, &str, u64),
    pub(crate) custom_diff_version: fn(&App, u64) -> u64,
    pub(crate) custom_diff_watched_stamp: fn(&App) -> u64,
    pub(crate) custom_diff_is_owned: fn(&App, &str, u64) -> bool,
    pub(crate) custom_diff_file_paths_owned: fn(&App, &str, u64) -> Option<Vec<String>>,
    pub(crate) custom_diff_totals: fn(&App, &str, u64) -> (usize, usize, usize),
    pub(crate) custom_diff_files: fn(&App, &str, u64) -> Vec<CustomDiffFileRow>,
    pub(crate) custom_diff_stamp: fn(&App, &str, u64) -> u64,
    pub(crate) custom_diff_active: fn(&App, &str, u64) -> Option<String>,
    pub(crate) custom_diff_view: fn(&App, &Pal, CustomDiffViewArgs) -> Result<El, String>,
    pub(crate) code_node_render: fn(&Pal, CodeNodeArgs<'_>) -> El,
    pub(crate) filter_candidates: fn(&App, &str, &str) -> (Vec<String>, Option<String>),
    pub(crate) filter_set_highlight: fn(&mut App, &str, Option<String>, Option<&mut Tx>),
    pub(crate) lc_view_selection: fn(&App, &CommentSpot) -> Option<CommentRange>,
    pub(crate) lc_set_view_selection: fn(&mut App, &CommentSpot, Option<CommentRange>),
    pub(crate) lc_line_preview: fn(&App, &CommentSpot, CommentRange) -> Option<String>,
    pub(crate) lc_scroll_to_lines: fn(&mut App, &CommentSpot, CommentRange, &mut Tx),
    pub(crate) script_file_fallback: for<'a> fn(&'a App, &str, Option<&str>, &str, bool) -> session_view::ScriptFileFallback<'a>,
    pub(crate) script_file_version: fn(&App, &str, bool) -> u64,
    pub(crate) script_file_load: fn(&mut App, &str, Option<&str>, &str),
    pub(crate) script_file_unpin: fn(&App, &str, &str),
    pub(crate) mr_sweep_after_close: fn(&App, bool, bool),
    pub(crate) mr_heavy_flags: fn(&App) -> (bool, bool),
    pub(crate) mr_forget_closed_session: fn(&mut App, &str),
    pub(crate) mr_forget_files_session: fn(&mut App, &str),
    pub(crate) mr_trim_markdown: fn(),
    pub(crate) mr_retain_reply_links: fn(&App, &HashSet<String>),
    pub(crate) mr_sweep_syntax_pool: fn(bool),
    pub(crate) mr_collect_candidates: fn(&App, &mut HashSet<String>),
    pub(crate) mr_stale_keys: fn(&App, &HashSet<String>) -> (Vec<String>, Vec<String>),
    pub(crate) mr_prune_files: fn(&mut App, SweepMode),
    pub(crate) th_hibernate: fn(&mut App, &[&String], &HashSet<&str>, &HashSet<String>, &FxHashSet<String>, &[(ServerKey, Vec<String>)]),
    #[cfg(feature = "perf-monitor")]
    pub(crate) perf_bytes: fn(&App) -> [usize; 8],
}

pub(super) fn build() -> WorkspaceCodeModule {
    register_global_hooks();
        WorkspaceCodeModule {
        init_state: init_state_impl,
        poll_files: pfiles::poll_impl,
        poll_reply_links: |s, tx| files_feat::poll_reply_links(s, tx),
        key_files: |s, ev, tx| files_feat::key_files(s, ev, tx),
        render_video_overlay: |s, p, cx| files_feat::video::fullscreen_overlay(s, p, cx),
        key_video_overlay: |s, ev, tx| files_feat::video::fullscreen_key(s, ev, tx),
        ensure_workspace_files: |s, sid| files_feat::ensure_workspace_files(s, sid),
        refresh_workspace_tree: |s, sid, f| files_feat::refresh_workspace_tree(s, sid, f),
        toggle_workspace_dir: |s, d| files_feat::toggle_workspace_dir(s, d),
        ensure_file_loaded: |s, sid, p| files_feat::ensure_file_loaded(s, sid, p),
        reload_file: pfiles::reload_file_impl,
        read_file: |s, sid, p, f| files_feat::read_file(s, sid, p, f),
        prepare_preview_reload: |s, sid, p| files_feat::prepare_preview_reload(s, sid, p),
        open_file_at: |s, p, prev, lines, tx| files_feat::open_workspace_file_at(s, p, prev, lines, tx),
        open_file_for_session: |s, sid, p, prev, lines, sf, tx| files_feat::open_workspace_file_for_session(s, sid, p, prev, lines, sf, tx),
        open_file_viewer: |s, sid, p, prev, lines, sf, tx| files_feat::open_workspace_file_viewer(s, sid, p, prev, lines, sf, tx),
        open_file_source: |s, sid, p, prev, lines, sf, tx| files_feat::open_workspace_file_source(s, sid, p, prev, lines, sf, tx),
        open_file_or_page: |s, p, prev, tx| files_feat::ops::open_workspace_file_or_page(s, p, prev, tx),
        show_html_source: pfiles::show_html_source_impl,
        filtered_sidebar_files: |s, sid| files_feat::filtered_sidebar_files(s, sid),
        filtered_files: |s, sid, q| files_feat::filtered_files(s, sid, q),
        submit_files_filter: |s, tx| files_feat::submit_files_filter(s, tx),
        request_sidebar_file_search: |s| files_feat::request_sidebar_file_search(s),
        request_file_search: |s, sid, q| files_feat::request_file_search(s, sid, q),
        open_reply_link: |s, h, tx| files_feat::open_reply_link(s, h, tx),
        click_reply_link: |s, u, c, tx| files_feat::click_reply_link(s, u, c, tx),
        open_link: |s, sid, from, h, tx| files_feat::open_link(s, sid, from, h, tx),
        reply_code_links: |s, sid, b, live| files_feat::reply_code_links(s, sid, b, live),
        reply_media_sources: reply::media_sources_impl,
        reply_versions: |s, sid| {
            let f = s.kernel.slots.untracked(&FILES);
            (f.reply_version(sid), f.reply_media_version(sid))
        },
        toggle_rendered: |s, sid, p, tx| files_feat::toggle_rendered(s, sid, p, tx),
        set_file_wrap: |s, sid, p, w| files_feat::set_file_wrap(s, sid, p, w),
        sync_rendered_find: |s, sid, p, tx| files_feat::sync_rendered_find(s, sid, p, tx),
        file_find_step: |s, sid, p, fwd, tx| files_feat::file_find_step(s, sid, p, fwd, tx),
        scroll_to_heading: |s, sid, p, a, tx| files_feat::scroll_to_heading(s, sid, p, a, tx),
        files_visible: |s| if s.narrow() { s.narrow_view().starts_with("file") } else { !s.visible_file_tabs().is_empty() || s.files_tree_shown_session().is_some() },
        close_file_tab: |s, sid, p| {
            s.kernel.slots.get_mut(&FILES).close_file_tab(sid, p);
            super::super::pdf::close_preview(s, sid, p);
            super::super::html_preview::close_preview(s, sid, p);
            files_feat::watch::unwatch(s, sid, p);
        },
        files_filter_focused: |s| s.kernel.slots.untracked(&FILES).filter.focused,
        blur_files_filter: |s| {
            if !s.kernel.slots.untracked(&FILES).filter.focused { return false; }
            s.kernel.slots.get_mut(&FILES).filter.focused = false;
            true
        },
        find_focused: find_focused_impl,
        has_fullscreen_video: |s| s.kernel.slots.try_get(&FILES).is_some_and(FilesPane::has_fullscreen_video),
        observe_window_full_screen: |s, fs| if let Some(f) = s.kernel.slots.try_untracked(&FILES) { f.observe_window_full_screen(fs); },
        link_tip_prepare: |s| files_feat::link_tip::prepare(s),
        enter_reply_fullscreen: |s, name, clip, tx| files_feat::video::enter_reply_fullscreen(s, name, clip, tx),
        reload_wrap_prefs: |s| { let wrap = files_feat::markdown::WrapPrefs::load(s); let width = files_feat::markdown::ReadWidth::load(s); let pane = s.kernel.slots.get_mut(&FILES); pane.wrap = wrap; pane.read_width = width; },
        local_workspace_files: |s, sid, q, lim| s.kernel.slots.get(&FILES).sessions.get(sid).map(|w| w.local_files(q, lim)).unwrap_or_default(),
        markdown_quote_visible: crate::quote::markdown_quote_visible_impl,
        selected_lines: selected_lines_impl,
        watch_connected: |s, reread| { files_feat::watch::connected(s); if reread { files_feat::watch::reread(s); } },
        watch_on_event: |s, ty, d, sid| files_feat::watch::on_event(s, ty, d, sid),
        pose_bottom_corners: pose::pane_pose_bottom_corners_impl,
        pose_chrome_stamp: pose::pose_chrome_stamp_impl,
        pose_narrow_owns: pose::narrow_owns_pose_impl,
        has_pending_work: |s| {
            opencode_code_view::any_pending_docs()
                || super::super::pdf::has_pending_work(s)
                || super::super::html_preview::has_pending_work(s)
                || s.kernel.slots.try_tracked(&FILES).is_some_and(|t| rune::Tracked::untracked(t).has_pending_work_versioned(rune::Tracked::version(t)))
        },
        is_certifiable_quiet: |s| s.kernel.slots.try_tracked(&FILES).is_none_or(|t| rune::Tracked::untracked(t).is_certifiable_quiet(rune::Tracked::version(t))),
        any_pending_docs: opencode_code_view::any_pending_docs,
        tree_width_generation: files_feat::view::tree_width_generation,
        #[cfg(target_arch = "wasm32")]
        blur_files_find: blur_files_find_impl,
        focus_review_change: |s, sid, p, a, tx| ready_review_module(s).is_some_and(|r| (r.focus_review_change)(s, sid, p, a, tx)),
        files_on_open_picker: pfiles::on_open_picker_impl,
        files_tree_can_request: pfiles::tree_can_request_impl,
        files_doc_missing: pfiles::doc_missing_impl,
        files_doc_binary: pfiles::doc_binary_impl,
        files_version: pfiles::version_impl,
        files_missing_version: pfiles::missing_version_impl,
        files_tree_version: pfiles::tree_version_impl,
        files_doc_version: pfiles::doc_version_impl,
        files_view: pfiles::view_impl,
        tree_expand_workspace: ptree::expand_workspace_impl,
        tree_reveal: ptree::reveal_impl,
        tree_filter_paths: |paths, q| opencode_code_view::data::review::filter_review_files(paths, q),
        tree_view: ptree::view_impl,
        custom_diff_create: custom_diff::create_impl,
        custom_diff_flush: custom_diff::flush_pending_impl,
        custom_diff_reap: custom_diff::reap_plugin_impl,
        custom_diff_focus: custom_diff::focus_path_impl,
        custom_diff_close: custom_diff::close_doc_impl,
        custom_diff_version: custom_diff::version_impl,
        custom_diff_watched_stamp: custom_diff::watched_stamp_impl,
        custom_diff_is_owned: custom_diff::is_owned_impl,
        custom_diff_file_paths_owned: custom_diff::file_paths_owned_impl,
        custom_diff_totals: custom_diff::totals_impl,
        custom_diff_files: custom_diff::files_impl,
        custom_diff_stamp: custom_diff::stamp_impl,
        custom_diff_active: custom_diff::active_path_impl,
        custom_diff_view: custom_diff::render_impl,
        code_node_render: code_node::render_impl,
        filter_candidates: pnodes::filter_candidates_impl,
        filter_set_highlight: pnodes::filter_set_highlight_impl,
        lc_view_selection: crate::line_comments::view_selection_impl,
        lc_set_view_selection: crate::line_comments::set_view_selection_impl,
        lc_line_preview: crate::line_comments::line_preview_impl,
        lc_scroll_to_lines: crate::line_comments::scroll_to_lines_impl,
        script_file_fallback: crate::view::host::state::script_file_fallback_impl,
        script_file_version: crate::view::host::state::script_file_version_impl,
        script_file_load: crate::view::host::state::load_script_file_impl,
        script_file_unpin: crate::view::host::state::unpin_script_file_impl,
        mr_sweep_after_close: memory_reclaim::sweep_code_view_after_close_impl,
        mr_heavy_flags: memory_reclaim::heavy_flags_impl,
        mr_forget_closed_session: |s, sid| {
            if let Some(r) = ready_review_module(s) { (r.mr_forget_closed_session)(s, sid); }
            memory_reclaim::forget_files_session_all_impl(s, sid);
        },
        mr_forget_files_session: memory_reclaim::forget_files_session_all_impl,
        mr_trim_markdown: || {
            if files_feat::markdown::has_trimmable_cache() {
                files_feat::markdown::rest_trim_cache();
            }
        },
        mr_retain_reply_links: |s, kept| {
            if let Some(files) = s.kernel.slots.try_untracked(&FILES) {
                files.retain_reply_links(|id| kept.contains(id));
            }
        },
        mr_sweep_syntax_pool: opencode_code_view::sweep_syntax_pool,
        mr_collect_candidates: memory_reclaim::keep::collect_candidates_impl,
        mr_stale_keys: memory_reclaim::keep::stale_slot_keys_impl,
        mr_prune_files: trim::prune_files_impl,
        th_hibernate: crate::shell::tab_hibernate::sweep::hibernate_impl,
        #[cfg(feature = "perf-monitor")]
        perf_bytes: perf_bytes_impl,
    }
}

fn init_state_impl(
    s: &mut App,
    waker: Option<Waker>,
    pending_custom: Vec<PendingCustomDiff>,
) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    opencode_code_view::core_ops::install_core_ops();
    if s.kernel.slots.try_untracked(&FILES).is_none() {
        s.kernel.slots.insert(&FILES, FilesPane::default());
    }
    if s.kernel.slots.try_untracked(&custom_diff::CUSTOM_DIFFS).is_none() {
        s.kernel.slots.insert(&custom_diff::CUSTOM_DIFFS, custom_diff::CustomDiffStore::default());
    }
    if let Some(w) = waker {
        opencode_code_view::register_syntax_waker(w.clone());
        s.kernel.slots.get_mut(&FILES).set_waker(w);
    }
    let wrap = files_feat::markdown::WrapPrefs::load(s);
    let width = files_feat::markdown::ReadWidth::load(s);
    let pane = s.kernel.slots.get_mut(&FILES);
    pane.wrap = wrap;
    pane.read_width = width;
    for item in pending_custom {
        let (plugin, id, focused) = (item.plugin.clone(), item.id, item.focused_path);
        let _ = custom_diff::create_impl(s, item.plugin, item.vm, item.id, item.file_diffs, item.input_bytes);
        custom_diff::flush_pending_impl(s);
        if let Some(path) = focused { custom_diff::focus_path_impl(s, &plugin, id, &path); }
    }
    files_feat::link_tip::prepare(s);
}

fn find_focused_impl(s: &App) -> bool {
    let files = s.kernel.slots.get(&FILES);
    if files.filter.focused
        || (files.empty_doc.find_open() && files.empty_doc.find_input.focused)
        || files.sessions.values().any(|sf| sf.docs.values().any(|d| d.find_open() && d.find_input.focused))
    {
        return true;
    }
    ready_review_module(s).is_some_and(|r| (r.find_focused)(s))
}

#[cfg(target_arch = "wasm32")]
fn blur_files_find_impl(s: &mut App) -> bool {
    let has = s.kernel.slots.try_untracked(&FILES).is_some_and(|f| {
        f.filter.focused || f.sessions.values().any(|sf| sf.docs.values().any(|d| d.find_input.focused))
    });
    if !has { return false; }
    let f = s.kernel.slots.get_mut(&FILES);
    f.filter.focused = false;
    for sf in f.sessions.values_mut() {
        for doc in sf.docs.values_mut() { doc.find_input.focused = false; }
    }
    true
}

fn selected_lines_impl(s: &App, session: &str, path: &str) -> Option<Option<(u32, u32)>> {
    let ws = s.kernel.slots.get(&FILES).sessions.get(session);
    if ws.is_some_and(|w| files_feat::markdown::is_markdown(path) && files_feat::markdown::shows_rendered(w, path)) {
        return None;
    }
    Some(ws.and_then(|w| w.docs.get(path)).and_then(|d| d.selection()).map(|r| r.ordered()))
}

#[cfg(feature = "perf-monitor")]
fn perf_bytes_impl(s: &App) -> [usize; 8] {
    let slots = &s.kernel.slots;
    let (docs, images, paths, md) = slots.try_untracked(&FILES).map_or((0, 0, 0, 0), |f| {
        let (d, i, p) = f.estimated_bytes();
        (d, i, p, files_feat::markdown::estimated_bytes(f))
    });
    [
        docs,
        images,
        paths,
        md,
        ready_review_module(s).map_or(0, |r| (r.perf_bytes)(s)),
        opencode_code_view::syntax_pool_overhead_bytes(),
        slots.try_untracked(&custom_diff::CUSTOM_DIFFS).map_or(0, custom_diff::CustomDiffStore::estimated_bytes),
        files_feat::tree_scroll_tls_bytes(),
    ]
}
