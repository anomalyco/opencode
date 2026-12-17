//! Bounded pending-action queue and deferred enqueue wrappers for `workspace_code`.

use std::rc::Rc;

use opencode_feature_files::ReplyFileClick;
use opencode_feature_review::{Anchor, ChangeMode};
use rune::Tx;
use rune_kit::diff::DiffMode;

use super::{WorkspaceCodeModule, enqueue, ready_module};
use crate::App;
use crate::surfaces::review;
use crate::surfaces::split::ServerOrigin;

pub(super) enum PendingWorkspaceAction {
    EnsureWorkspaceFiles { origin: ServerOrigin, sid: String },
    RefreshWorkspaceTree { origin: ServerOrigin, sid: String, force: bool },
    ToggleWorkspaceDir { origin: ServerOrigin, dir_path: String },
    EnsureFileLoaded { origin: ServerOrigin, sid: String, path: String },
    ReloadFile { origin: ServerOrigin, sid: String, path: String },
    ReadFile { origin: ServerOrigin, sid: String, path: String, force: bool },
    OpenFile { origin: ServerOrigin, path: String, preview: bool, lines: Option<(u32, u32)> },
    OpenFileForSession { origin: ServerOrigin, sid: String, path: String, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool },
    OpenFileViewer { origin: ServerOrigin, sid: String, path: String, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool },
    OpenFileSource { origin: ServerOrigin, sid: String, path: String, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool },
    OpenFileOrPage { origin: ServerOrigin, path: String, preview: bool },
    ShowHtmlSource { origin: ServerOrigin, sid: String, path: String },
    SubmitFilesFilter { origin: ServerOrigin },
    RequestSidebarFileSearch { origin: ServerOrigin },
    RequestFileSearch { origin: ServerOrigin, sid: String, query: String },
    OpenReplyLink { origin: ServerOrigin, href: String },
    ClickReplyLink { origin: ServerOrigin, url: String, click: ReplyFileClick },
    OpenLink { origin: ServerOrigin, sid: String, from: Option<String>, href: String },
    OnOpenPicker { origin: ServerOrigin, sid: String, query: String, focused: bool },
    ShowReview { origin: ServerOrigin, sid: String },
    OpenReview { origin: ServerOrigin, sid: String },
    PrepareRoute { origin: ServerOrigin, sid: String },
    EnsureSessionReview { origin: ServerOrigin, sid: String },
    RefreshReviewOnOpen { origin: ServerOrigin, sid: String },
    SetSessionChangeMode { origin: ServerOrigin, sid: String, mode: ChangeMode, wait_for_listing: bool },
    OpenReviewForSession { origin: ServerOrigin, sid: String, mode: Option<ChangeMode>, view: Option<DiffMode>, path: Option<String>, line: Option<u32> },
    OpenChange { origin: ServerOrigin, sid: String, path: String, anchor: Option<Anchor> },
    ExpandReviewDir { origin: ServerOrigin, sid: String, path: String, open: bool },
    DiffFocus { origin: ServerOrigin, sid: String, path: String },
    DiffRetry { origin: ServerOrigin, sid: String },
    TreeExpandWorkspace { origin: ServerOrigin, sid: String, path: String, open: bool },
    TreeReveal { origin: ServerOrigin, sid: String, path: String, workspace: bool },
    CustomDiffFocus { plugin: String, id: u64, path: String },
    LoadScriptFile { origin: ServerOrigin, session: String, path: String },
    EnterReplyFullscreen { name: String, clip: Rc<dyn AsRef<rune::Player>> },
    OpenFilterMatchReview { origin: ServerOrigin, sid: String, path: String },
}

pub(super) fn replay(s: &mut App, m: WorkspaceCodeModule, action: PendingWorkspaceAction, tx: &mut Tx) {
    use PendingWorkspaceAction as A;
    match action {
        A::EnsureWorkspaceFiles { origin, sid } if origin.matches(s) => (m.ensure_workspace_files)(s, &sid),
        A::RefreshWorkspaceTree { origin, sid, force } if origin.matches(s) => (m.refresh_workspace_tree)(s, &sid, force),
        A::ToggleWorkspaceDir { origin, dir_path } if origin.matches(s) => (m.toggle_workspace_dir)(s, &dir_path),
        A::EnsureFileLoaded { origin, sid, path } if origin.matches(s) => (m.ensure_file_loaded)(s, &sid, &path),
        A::ReloadFile { origin, sid, path } if origin.matches(s) => (m.reload_file)(s, &sid, &path),
        A::ReadFile { origin, sid, path, force } if origin.matches(s) => (m.read_file)(s, &sid, &path, force),
        A::OpenFile { origin, path, preview, lines } if origin.matches(s) => (m.open_file_at)(s, &path, preview, lines, tx),
        A::OpenFileForSession { origin, sid, path, preview, lines, steal_focus } if origin.matches(s) => (m.open_file_for_session)(s, &sid, &path, preview, lines, steal_focus, tx),
        A::OpenFileViewer { origin, sid, path, preview, lines, steal_focus } if origin.matches(s) => (m.open_file_viewer)(s, &sid, &path, preview, lines, steal_focus, tx),
        A::OpenFileSource { origin, sid, path, preview, lines, steal_focus } if origin.matches(s) => (m.open_file_source)(s, &sid, &path, preview, lines, steal_focus, tx),
        A::OpenFileOrPage { origin, path, preview } if origin.matches(s) => (m.open_file_or_page)(s, &path, preview, tx),
        A::ShowHtmlSource { origin, sid, path } if origin.matches(s) => (m.show_html_source)(s, &sid, &path),
        A::SubmitFilesFilter { origin } if origin.matches(s) => (m.submit_files_filter)(s, tx),
        A::RequestSidebarFileSearch { origin } if origin.matches(s) => (m.request_sidebar_file_search)(s),
        A::RequestFileSearch { origin, sid, query } if origin.matches(s) => (m.request_file_search)(s, &sid, &query),
        A::OpenReplyLink { origin, href } if origin.matches(s) => (m.open_reply_link)(s, &href, tx),
        A::ClickReplyLink { origin, url, click } if origin.matches(s) => (m.click_reply_link)(s, &url, click, tx),
        A::OpenLink { origin, sid, from, href } if origin.matches(s) => (m.open_link)(s, &sid, from.as_deref(), &href, tx),
        A::OnOpenPicker { origin, sid, query, focused } if origin.matches(s) => (m.files_on_open_picker)(s, &sid, query, focused),
        A::ShowReview { origin, sid } if origin.matches(s) => (m.show_review)(s, &sid, tx),
        A::OpenReview { origin, sid } if origin.matches(s) => (m.open_review)(s, &sid),
        A::PrepareRoute { origin, sid } if origin.matches(s) => (m.prepare_route)(s, &sid),
        A::EnsureSessionReview { origin, sid } if origin.matches(s) => (m.ensure_session_review)(s, &sid),
        A::RefreshReviewOnOpen { origin, sid } if origin.matches(s) => (m.refresh_review_on_open)(s, &sid),
        A::SetSessionChangeMode { origin, sid, mode, wait_for_listing } if origin.matches(s) => (m.set_session_change_mode)(s, &sid, mode, wait_for_listing),
        A::OpenReviewForSession { origin, sid, mode, view, path, line } if origin.matches(s) => (m.open_review_for_session)(s, &sid, mode, view, path.as_deref(), line, tx),
        A::OpenChange { origin, sid, path, anchor } if origin.matches(s) => { let _ = (m.open_change)(s, &sid, &path, anchor.as_ref(), tx); }
        A::ExpandReviewDir { origin, sid, path, open } if origin.matches(s) => (m.expand_review_dir)(s, &sid, &path, open),
        A::DiffFocus { origin, sid, path } if origin.matches(s) => (m.diff_focus)(s, &sid, &path, tx),
        A::DiffRetry { origin, sid } if origin.matches(s) => (m.diff_retry)(s, &sid),
        A::TreeExpandWorkspace { origin, sid, path, open } if origin.matches(s) => (m.tree_expand_workspace)(s, &sid, &path, open),
        A::TreeReveal { origin, sid, path, workspace } if origin.matches(s) => (m.tree_reveal)(s, &sid, &path, workspace, tx),
        A::CustomDiffFocus { plugin, id, path } => (m.custom_diff_focus)(s, &plugin, id, &path),
        A::LoadScriptFile { origin, session, path } if origin.matches(s) => {
            let dir = s.session_untracked(&session).map(|i| i.directory.as_str().to_owned());
            (m.script_file_load)(s, &session, dir.as_deref(), &path);
        }
        A::EnterReplyFullscreen { name, clip } => (m.enter_reply_fullscreen)(s, &name, clip, tx),
        A::OpenFilterMatchReview { origin, sid, path } if origin.matches(s) => (m.filter_open_review)(s, &sid, &path, tx),
        _ => {}
    }
}

macro_rules! defer_action {
    ($fn_name:ident ($($arg:ident : $ty:ty),*) => |$m:ident, $s:ident| $call:expr; $variant:expr) => {
        pub(crate) fn $fn_name($s: &mut App, $($arg: $ty),*) {
            if let Some($m) = ready_module($s) { $call; return; }
            let origin = ServerOrigin::capture($s);
            let _ = &origin;
            let act = $variant(origin);
            enqueue($s, Some(act), None);
        }
    };
    (tx $fn_name:ident ($($arg:ident : $ty:ty),*) => |$m:ident, $s:ident, $tx:ident| $call:expr; $variant:expr) => {
        pub(crate) fn $fn_name($s: &mut App, $($arg: $ty,)* $tx: &mut Tx) {
            if let Some($m) = ready_module($s) { $call; return; }
            let origin = ServerOrigin::capture($s);
            let _ = &origin;
            let act = $variant(origin);
            enqueue($s, Some(act), Some($tx));
        }
    };
}

use PendingWorkspaceAction as PA;
defer_action!(ensure_workspace_files(sid: &str) => |m, s| (m.ensure_workspace_files)(s, sid); |origin| PA::EnsureWorkspaceFiles { origin, sid: sid.to_owned() });
defer_action!(refresh_workspace_tree(sid: &str, force: bool) => |m, s| (m.refresh_workspace_tree)(s, sid, force); |origin| PA::RefreshWorkspaceTree { origin, sid: sid.to_owned(), force });
defer_action!(toggle_workspace_dir(dir_path: &str) => |m, s| (m.toggle_workspace_dir)(s, dir_path); |origin| PA::ToggleWorkspaceDir { origin, dir_path: dir_path.to_owned() });
defer_action!(ensure_file_loaded(sid: &str, path: &str) => |m, s| (m.ensure_file_loaded)(s, sid, path); |origin| PA::EnsureFileLoaded { origin, sid: sid.to_owned(), path: path.to_owned() });
defer_action!(reload_file(sid: &str, path: &str) => |m, s| (m.reload_file)(s, sid, path); |origin| PA::ReloadFile { origin, sid: sid.to_owned(), path: path.to_owned() });
defer_action!(read_file(sid: &str, path: &str, force: bool) => |m, s| (m.read_file)(s, sid, path, force); |origin| PA::ReadFile { origin, sid: sid.to_owned(), path: path.to_owned(), force });
defer_action!(tx open_file_at(path: &str, preview: bool, lines: Option<(u32, u32)>) => |m, s, tx| (m.open_file_at)(s, path, preview, lines, tx); |origin| PA::OpenFile { origin, path: path.to_owned(), preview, lines });
defer_action!(tx open_file_for_session(sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool) => |m, s, tx| (m.open_file_for_session)(s, sid, path, preview, lines, steal_focus, tx); |origin| PA::OpenFileForSession { origin, sid: sid.to_owned(), path: path.to_owned(), preview, lines, steal_focus });
defer_action!(tx open_file_viewer(sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool) => |m, s, tx| (m.open_file_viewer)(s, sid, path, preview, lines, steal_focus, tx); |origin| PA::OpenFileViewer { origin, sid: sid.to_owned(), path: path.to_owned(), preview, lines, steal_focus });
defer_action!(tx open_file_source(sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool) => |m, s, tx| (m.open_file_source)(s, sid, path, preview, lines, steal_focus, tx); |origin| PA::OpenFileSource { origin, sid: sid.to_owned(), path: path.to_owned(), preview, lines, steal_focus });
defer_action!(tx open_file_or_page(path: &str, preview: bool) => |m, s, tx| (m.open_file_or_page)(s, path, preview, tx); |origin| PA::OpenFileOrPage { origin, path: path.to_owned(), preview });
defer_action!(show_html_source(sid: &str, path: &str) => |m, s| (m.show_html_source)(s, sid, path); |origin| PA::ShowHtmlSource { origin, sid: sid.to_owned(), path: path.to_owned() });
defer_action!(tx submit_files_filter() => |m, s, tx| (m.submit_files_filter)(s, tx); |origin| PA::SubmitFilesFilter { origin });
defer_action!(request_sidebar_file_search() => |m, s| (m.request_sidebar_file_search)(s); |origin| PA::RequestSidebarFileSearch { origin });
defer_action!(request_file_search(sid: &str, query: &str) => |m, s| (m.request_file_search)(s, sid, query); |origin| PA::RequestFileSearch { origin, sid: sid.to_owned(), query: query.to_owned() });
defer_action!(tx open_reply_link(href: &str) => |m, s, tx| (m.open_reply_link)(s, href, tx); |origin| PA::OpenReplyLink { origin, href: href.to_owned() });
defer_action!(tx click_reply_link(url: &str, click: ReplyFileClick) => |m, s, tx| (m.click_reply_link)(s, url, click, tx); |origin| PA::ClickReplyLink { origin, url: url.to_owned(), click });
defer_action!(tx open_link(sid: &str, from: Option<&str>, href: &str) => |m, s, tx| (m.open_link)(s, sid, from, href, tx); |origin| PA::OpenLink { origin, sid: sid.to_owned(), from: from.map(str::to_owned), href: href.to_owned() });
defer_action!(on_open_picker(sid: &str, query: String, focused: bool) => |m, s| (m.files_on_open_picker)(s, sid, query, focused); |origin| PA::OnOpenPicker { origin, sid: sid.to_owned(), query, focused });
defer_action!(tx show_review(sid: &str) => |m, s, tx| (m.show_review)(s, sid, tx); |origin| PA::ShowReview { origin, sid: sid.to_owned() });
defer_action!(open_review(sid: &str) => |m, s| (m.open_review)(s, sid); |origin| PA::OpenReview { origin, sid: sid.to_owned() });
defer_action!(prepare_route(sid: &str) => |m, s| (m.prepare_route)(s, sid); |origin| PA::PrepareRoute { origin, sid: sid.to_owned() });
defer_action!(ensure_session_review(sid: &str) => |m, s| (m.ensure_session_review)(s, sid); |origin| PA::EnsureSessionReview { origin, sid: sid.to_owned() });
defer_action!(refresh_review_on_open(sid: &str) => |m, s| (m.refresh_review_on_open)(s, sid); |origin| PA::RefreshReviewOnOpen { origin, sid: sid.to_owned() });
defer_action!(set_session_change_mode(sid: &str, mode: ChangeMode, wait_for_listing: bool) => |m, s| (m.set_session_change_mode)(s, sid, mode, wait_for_listing); |origin| PA::SetSessionChangeMode { origin, sid: sid.to_owned(), mode, wait_for_listing });
defer_action!(tx open_review_for_session(sid: &str, mode: Option<ChangeMode>, view: Option<DiffMode>, path: Option<&str>, line: Option<u32>) => |m, s, tx| (m.open_review_for_session)(s, sid, mode, view, path, line, tx); |origin| PA::OpenReviewForSession { origin, sid: sid.to_owned(), mode, view, path: path.map(str::to_owned), line });
defer_action!(expand_review_dir(sid: &str, path: &str, open: bool) => |m, s| (m.expand_review_dir)(s, sid, path, open); |origin| PA::ExpandReviewDir { origin, sid: sid.to_owned(), path: path.to_owned(), open });
defer_action!(tx diff_focus(sid: &str, path: &str) => |m, s, tx| (m.diff_focus)(s, sid, path, tx); |origin| PA::DiffFocus { origin, sid: sid.to_owned(), path: path.to_owned() });
defer_action!(diff_retry(sid: &str) => |m, s| (m.diff_retry)(s, sid); |origin| PA::DiffRetry { origin, sid: sid.to_owned() });
defer_action!(tree_expand_workspace(sid: &str, path: &str, open: bool) => |m, s| (m.tree_expand_workspace)(s, sid, path, open); |origin| PA::TreeExpandWorkspace { origin, sid: sid.to_owned(), path: path.to_owned(), open });
defer_action!(tx tree_reveal(sid: &str, path: &str, workspace: bool) => |m, s, tx| (m.tree_reveal)(s, sid, path, workspace, tx); |origin| PA::TreeReveal { origin, sid: sid.to_owned(), path: path.to_owned(), workspace });
defer_action!(custom_diff_focus(plugin: &str, id: u64, path: &str) => |m, s| (m.custom_diff_focus)(s, plugin, id, path); |_| PA::CustomDiffFocus { plugin: plugin.to_owned(), id, path: path.to_owned() });
defer_action!(load_script_file(session: &str, dir: Option<&str>, path: &str) => |m, s| (m.script_file_load)(s, session, dir, path); |origin| PA::LoadScriptFile { origin, session: session.to_owned(), path: path.to_owned() });
defer_action!(tx enter_reply_fullscreen(name: &str, clip: Rc<dyn AsRef<rune::Player>>) => |m, s, tx| (m.enter_reply_fullscreen)(s, name, clip, tx); |_| PA::EnterReplyFullscreen { name: name.to_owned(), clip });
defer_action!(tx filter_open_review(sid: &str, path: &str) => |m, s, tx| (m.filter_open_review)(s, sid, path, tx); |origin| PA::OpenFilterMatchReview { origin, sid: sid.to_owned(), path: path.to_owned() });

pub(crate) fn open_change(s: &mut App, sid: &str, path: &str, anchor: Option<&Anchor>, tx: &mut Tx) -> String {
    if let Some(m) = ready_module(s) { return (m.open_change)(s, sid, path, anchor, tx); }
    s.show_pane_tab(tx, |s| s.show_side_tab(sid, review::REVIEW_KEY, None));
    let origin = ServerOrigin::capture(s);
    enqueue(s, Some(PA::OpenChange { origin, sid: sid.to_owned(), path: path.to_owned(), anchor: anchor.cloned() }), Some(tx));
    review::REVIEW_KEY.to_owned()
}