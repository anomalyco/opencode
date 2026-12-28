//! Bounded pending-action queue and deferred enqueue wrappers for `workspace_code`.

use std::rc::Rc;

use opencode_feature_files::ReplyFileClick;
use opencode_feature_review::{Anchor, ChangeMode};
use rune::{Mods, PointerButton, Tx};
use rune_kit::diff::DiffMode;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::{WorkspaceCodeModule, WorkspaceReviewModule, review_split};
use super::{enqueue, focus_pending_custom_diff, ready_module, ready_review_module};
use crate::App;
use crate::surfaces::review;
use crate::surfaces::split::{ActionOrigin, try_handle_immediate_link};

#[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
pub(super) enum PendingWorkspaceAction {
    EnsureWorkspaceFiles { origin: ActionOrigin, sid: String },
    RefreshWorkspaceTree { origin: ActionOrigin, sid: String, force: bool },
    ToggleWorkspaceDir { origin: ActionOrigin, dir_path: String },
    EnsureFileLoaded { origin: ActionOrigin, sid: String, path: String },
    ReloadFile { origin: ActionOrigin, sid: String, path: String },
    ReadFile { origin: ActionOrigin, sid: String, path: String, force: bool },
    OpenFile { origin: ActionOrigin, path: String, preview: bool, lines: Option<(u32, u32)> },
    OpenFileForSession { origin: ActionOrigin, sid: String, path: String, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool },
    OpenFileViewer { origin: ActionOrigin, sid: String, path: String, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool },
    OpenFileSource { origin: ActionOrigin, sid: String, path: String, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool },
    OpenFileOrPage { origin: ActionOrigin, path: String, preview: bool },
    ShowHtmlSource { origin: ActionOrigin, sid: String, path: String },
    SubmitFilesFilter { origin: ActionOrigin },
    RequestSidebarFileSearch { origin: ActionOrigin },
    RequestFileSearch { origin: ActionOrigin, sid: String, query: String },
    OpenReplyLink { origin: ActionOrigin, href: String, button: PointerButton, mods: Mods },
    ClickReplyLink { origin: ActionOrigin, url: String, click: ReplyFileClick, button: PointerButton, mods: Mods },
    OpenLink { origin: ActionOrigin, sid: String, from: Option<String>, href: String, button: PointerButton, mods: Mods },
    OnOpenPicker { origin: ActionOrigin, sid: String, query: String, focused: bool },
    TreeExpandWorkspace { origin: ActionOrigin, sid: String, path: String, open: bool },
    TreeReveal { origin: ActionOrigin, sid: String, path: String },
    CustomDiffFocus { plugin: String, id: u64, path: String },
    LoadScriptFile { origin: ActionOrigin, session: String, path: String },
    EnterReplyFullscreen { origin: ActionOrigin, name: String, clip: Rc<dyn AsRef<rune::Player>> },
}

impl PendingWorkspaceAction {
    pub(super) fn origin(&self) -> Option<&ActionOrigin> {
        use PendingWorkspaceAction as A;
        match self {
            A::CustomDiffFocus { .. } => None,
            A::EnsureWorkspaceFiles { origin, .. }
            | A::RefreshWorkspaceTree { origin, .. }
            | A::ToggleWorkspaceDir { origin, .. }
            | A::EnsureFileLoaded { origin, .. }
            | A::ReloadFile { origin, .. }
            | A::ReadFile { origin, .. }
            | A::OpenFile { origin, .. }
            | A::OpenFileForSession { origin, .. }
            | A::OpenFileViewer { origin, .. }
            | A::OpenFileSource { origin, .. }
            | A::OpenFileOrPage { origin, .. }
            | A::ShowHtmlSource { origin, .. }
            | A::SubmitFilesFilter { origin }
            | A::RequestSidebarFileSearch { origin }
            | A::RequestFileSearch { origin, .. }
            | A::OpenReplyLink { origin, .. }
            | A::ClickReplyLink { origin, .. }
            | A::OpenLink { origin, .. }
            | A::OnOpenPicker { origin, .. }
            | A::TreeExpandWorkspace { origin, .. }
            | A::TreeReveal { origin, .. }
            | A::LoadScriptFile { origin, .. }
            | A::EnterReplyFullscreen { origin, .. } => Some(origin),
        }
    }

    pub(super) fn is_foreground(&self) -> bool {
        use PendingWorkspaceAction as A;
        matches!(
            self,
            A::ToggleWorkspaceDir { .. }
                | A::OpenFile { .. }
                | A::OpenFileOrPage { .. }
                | A::SubmitFilesFilter { .. }
                | A::RequestSidebarFileSearch { .. }
                | A::OpenReplyLink { .. }
                | A::ClickReplyLink { .. }
                | A::OpenLink { .. }
                | A::OnOpenPicker { .. }
                | A::EnterReplyFullscreen { .. }
        )
    }

    pub(super) fn is_foreground_open(&self) -> bool {
        self.is_foreground()
    }

    pub(super) fn matches_file_close(&self, closed: Option<&str>) -> bool {
        use PendingWorkspaceAction as A;
        match (self, closed) {
            (
                A::OpenFile { path, .. }
                | A::OpenFileForSession { path, .. }
                | A::OpenFileViewer { path, .. }
                | A::OpenFileSource { path, .. }
                | A::OpenFileOrPage { path, .. }
                | A::EnsureFileLoaded { path, .. }
                | A::ReloadFile { path, .. }
                | A::ShowHtmlSource { path, .. },
                Some(p),
            ) => path == p,
            (
                A::OpenFile { .. }
                | A::OpenFileOrPage { .. }
                | A::OnOpenPicker { .. }
                | A::SubmitFilesFilter { .. }
                | A::OpenReplyLink { .. }
                | A::ClickReplyLink { .. }
                | A::OpenLink { .. },
                None,
            ) => true,
            _ => false,
        }
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) fn is_explicit_user(&self) -> bool {
        use PendingWorkspaceAction as A;
        matches!(
            self,
            A::OpenFile { .. }
                | A::OpenFileOrPage { .. }
                | A::OpenReplyLink { .. }
                | A::ClickReplyLink { .. }
                | A::OpenLink { .. }
                | A::EnterReplyFullscreen { .. }
        )
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) enum PendingReviewAction {
    ShowReview { origin: ActionOrigin, sid: String },
    OpenReview { origin: ActionOrigin, sid: String },
    PrepareRoute { origin: ActionOrigin, sid: String },
    EnsureSessionReview { origin: ActionOrigin, sid: String },
    RefreshReviewOnOpen { origin: ActionOrigin, sid: String },
    SetSessionChangeMode { origin: ActionOrigin, sid: String, mode: ChangeMode, wait_for_listing: bool },
    OpenReviewForSession { origin: ActionOrigin, sid: String, mode: Option<ChangeMode>, view: Option<DiffMode>, path: Option<String>, line: Option<u32> },
    OpenChange { origin: ActionOrigin, sid: String, path: String, anchor: Option<Anchor> },
    ExpandReviewDir { origin: ActionOrigin, sid: String, path: String, open: bool },
    DiffFocus { origin: ActionOrigin, sid: String, path: String },
    DiffRetry { origin: ActionOrigin, sid: String },
    TreeReveal { origin: ActionOrigin, sid: String, path: String },
    OpenFilterMatchReview { origin: ActionOrigin, sid: String, path: String },
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl PendingReviewAction {
    pub(super) fn origin(&self) -> &ActionOrigin {
        use PendingReviewAction as A;
        match self {
            A::ShowReview { origin, .. } | A::OpenReview { origin, .. } | A::PrepareRoute { origin, .. }
            | A::EnsureSessionReview { origin, .. } | A::RefreshReviewOnOpen { origin, .. }
            | A::SetSessionChangeMode { origin, .. } | A::OpenReviewForSession { origin, .. }
            | A::OpenChange { origin, .. } | A::ExpandReviewDir { origin, .. }
            | A::DiffFocus { origin, .. } | A::DiffRetry { origin, .. }
            | A::TreeReveal { origin, .. } | A::OpenFilterMatchReview { origin, .. } => origin,
        }
    }
    pub(super) fn is_foreground(&self) -> bool {
        matches!(self, Self::ShowReview { .. } | Self::OpenReview { .. } | Self::OpenReviewForSession { .. } | Self::OpenChange { .. } | Self::OpenFilterMatchReview { .. })
    }
    pub(super) fn is_foreground_open(&self) -> bool {
        self.is_foreground() || matches!(self, Self::DiffFocus { .. })
    }
    pub(super) fn is_review_open(&self) -> bool {
        matches!(self, Self::ShowReview { .. } | Self::OpenReview { .. } | Self::OpenReviewForSession { .. } | Self::OpenChange { .. } | Self::DiffFocus { .. } | Self::OpenFilterMatchReview { .. })
    }
    pub(super) fn is_explicit_user(&self) -> bool {
        matches!(self, Self::ShowReview { .. } | Self::OpenReview { .. } | Self::OpenReviewForSession { .. } | Self::OpenChange { .. } | Self::OpenFilterMatchReview { .. } | Self::DiffRetry { .. })
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn is_web_href(href: &str) -> bool {
    ["http:", "https:", "mailto:"].iter().any(|p| href.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn replay(s: &mut App, m: WorkspaceCodeModule, action: PendingWorkspaceAction, tx: &mut Tx) {
    crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
    use PendingWorkspaceAction as A;
    match action {
        A::EnsureWorkspaceFiles { origin, sid } if origin.matches_target_session(s, &sid) => (m.ensure_workspace_files)(s, &sid),
        A::RefreshWorkspaceTree { origin, sid, force } if origin.matches_target_session(s, &sid) => (m.refresh_workspace_tree)(s, &sid, force),
        A::ToggleWorkspaceDir { origin, dir_path } if origin.matches_foreground(s) => (m.toggle_workspace_dir)(s, &dir_path),
        A::EnsureFileLoaded { origin, sid, path } if origin.matches_target_session(s, &sid) => (m.ensure_file_loaded)(s, &sid, &path),
        A::ReloadFile { origin, sid, path } if origin.matches_target_session(s, &sid) => (m.reload_file)(s, &sid, &path),
        A::ReadFile { origin, sid, path, force } if origin.matches_target_session(s, &sid) => (m.read_file)(s, &sid, &path, force),
        A::OpenFile { origin, path, preview, lines } if origin.matches_foreground(s) => (m.open_file_at)(s, &path, preview, lines, tx),
        A::OpenFileForSession { origin, sid, path, preview, lines, steal_focus } if origin.matches_target_session(s, &sid) => (m.open_file_for_session)(s, &sid, &path, preview, lines, steal_focus, tx),
        A::OpenFileViewer { origin, sid, path, preview, lines, steal_focus } if origin.matches_target_session(s, &sid) => (m.open_file_viewer)(s, &sid, &path, preview, lines, steal_focus, tx),
        A::OpenFileSource { origin, sid, path, preview, lines, steal_focus } if origin.matches_target_session(s, &sid) => (m.open_file_source)(s, &sid, &path, preview, lines, steal_focus, tx),
        A::OpenFileOrPage { origin, path, preview } if origin.matches_foreground(s) => (m.open_file_or_page)(s, &path, preview, tx),
        A::ShowHtmlSource { origin, sid, path } if origin.matches_target_session(s, &sid) => (m.show_html_source)(s, &sid, &path),
        A::SubmitFilesFilter { origin } if origin.matches_foreground(s) => (m.submit_files_filter)(s, tx),
        A::RequestSidebarFileSearch { origin } if origin.matches_foreground(s) => (m.request_sidebar_file_search)(s),
        A::RequestFileSearch { origin, sid, query } if origin.matches_target_session(s, &sid) => (m.request_file_search)(s, &sid, &query),
        A::OpenReplyLink { origin, href, button, mods } if origin.matches_foreground(s) => {
            if button == PointerButton::Middle && !is_web_href(&href) { return; }
            let _ = mods;
            (m.open_reply_link)(s, &href, tx);
        }
        A::ClickReplyLink { origin, url, click, button, mods } if origin.matches_foreground(s) => {
            if button == PointerButton::Middle && !is_web_href(&url) { return; }
            let _ = mods;
            (m.click_reply_link)(s, &url, click, tx);
        }
        A::OpenLink { origin, sid, from, href, button, mods } if origin.matches_foreground(s) => {
            if button == PointerButton::Middle && !is_web_href(&href) { return; }
            let _ = mods;
            (m.open_link)(s, &sid, from.as_deref(), &href, tx);
        }
        A::OnOpenPicker { origin, sid, query, focused } if origin.matches_foreground(s) => (m.files_on_open_picker)(s, &sid, query, focused),
        A::TreeExpandWorkspace { origin, sid, path, open } if origin.matches_target_session(s, &sid) => (m.tree_expand_workspace)(s, &sid, &path, open),
        A::TreeReveal { origin, sid, path } if origin.matches_target_session(s, &sid) => (m.tree_reveal)(s, &sid, &path),
        A::CustomDiffFocus { plugin, id, path } => (m.custom_diff_focus)(s, &plugin, id, &path),
        A::LoadScriptFile { origin, session, path } if origin.matches_target_session(s, &session) => {
            let dir = s.session_untracked(&session).map(|i| i.directory.as_str().to_owned());
            (m.script_file_load)(s, &session, dir.as_deref(), &path);
        }
        A::EnterReplyFullscreen { origin, name, clip } if origin.matches_foreground(s) => (m.enter_reply_fullscreen)(s, &name, clip, tx),
        _ => {}
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn replay_review(s: &mut App, m: WorkspaceReviewModule, action: PendingReviewAction, tx: &mut Tx) {
    crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
    use PendingReviewAction as A;
    match action {
        A::ShowReview { origin, sid } if origin.matches_foreground(s) => (m.show_review)(s, &sid, tx),
        A::OpenReview { origin, sid } if origin.matches_foreground(s) => (m.open_review)(s, &sid),
        A::PrepareRoute { origin, sid } if origin.matches_target_session(s, &sid) => (m.prepare_route)(s, &sid),
        A::EnsureSessionReview { origin, sid } if origin.matches_target_session(s, &sid) => (m.ensure_session_review)(s, &sid),
        A::RefreshReviewOnOpen { origin, sid } if origin.matches_target_session(s, &sid) => (m.refresh_review_on_open)(s, &sid),
        A::SetSessionChangeMode { origin, sid, mode, wait_for_listing } if origin.matches_target_session(s, &sid) => (m.set_session_change_mode)(s, &sid, mode, wait_for_listing),
        A::OpenReviewForSession { origin, sid, mode, view, path, line } if origin.matches_foreground(s) && origin.matches_target_session(s, &sid) => (m.open_review_for_session)(s, &sid, mode, view, path.as_deref(), line, tx),
        A::OpenChange { origin, sid, path, anchor } if origin.matches_foreground(s) => {
            let still_open = s.workspace_panes.tool_open.as_ref().is_some_and(|o| o.session == sid)
                || s.side_tab_visible(review::REVIEW_KEY);
            if still_open { let _tab = (m.open_change)(s, &sid, &path, anchor.as_ref(), tx); }
        }
        A::ExpandReviewDir { origin, sid, path, open } if origin.matches_target_session(s, &sid) => (m.expand_review_dir)(s, &sid, &path, open),
        A::DiffFocus { origin, sid, path } if origin.matches_target_session(s, &sid) => (m.diff_focus)(s, &sid, &path, tx),
        A::DiffRetry { origin, sid } if origin.matches_target_session(s, &sid) => (m.diff_retry)(s, &sid),
        A::TreeReveal { origin, sid, path } if origin.matches_target_session(s, &sid) => (m.tree_reveal_review)(s, &sid, &path, tx),
        A::OpenFilterMatchReview { origin, sid, path } if origin.matches_foreground(s) => (m.filter_open_review)(s, &sid, &path, tx),
        _ => {}
    }
}

macro_rules! defer_action {
    ($retry:expr, $fn_name:ident ($($arg:ident : $ty:ty),*) => |$m:ident, $s:ident| $call:expr; $variant:expr) => {
        pub(crate) fn $fn_name($s: &mut App, $($arg: $ty),*) {
            if let Some($m) = ready_module($s) {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
                $call;
                return;
            }
            let origin = ActionOrigin::capture($s);
            enqueue($s, Some($variant(origin)), $retry, None);
        }
    };
    (sid $retry:expr, $fn_name:ident ($sid:ident : &str $(, $arg:ident : $ty:ty)*) => |$m:ident, $s:ident| $call:expr; $variant:expr) => {
        pub(crate) fn $fn_name($s: &mut App, $sid: &str $(, $arg: $ty)*) {
            if let Some($m) = ready_module($s) {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
                $call;
                return;
            }
            let origin = ActionOrigin::capture_for_session($s, Some($sid));
            enqueue($s, Some($variant(origin)), $retry, None);
        }
    };
    (tx $retry:expr, $fn_name:ident ($($arg:ident : $ty:ty),*) => |$m:ident, $s:ident, $tx:ident| $call:expr; $variant:expr) => {
        pub(crate) fn $fn_name($s: &mut App, $($arg: $ty,)* $tx: &mut Tx) {
            if let Some($m) = ready_module($s) {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
                $call;
                return;
            }
            let origin = ActionOrigin::capture($s);
            enqueue($s, Some($variant(origin)), $retry, Some($tx));
        }
    };
    (tx sid $retry:expr, $fn_name:ident ($sid:ident : &str $(, $arg:ident : $ty:ty)*) => |$m:ident, $s:ident, $tx:ident| $call:expr; $variant:expr) => {
        pub(crate) fn $fn_name($s: &mut App, $sid: &str $(, $arg: $ty)*, $tx: &mut Tx) {
            if let Some($m) = ready_module($s) {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
                $call;
                return;
            }
            let origin = ActionOrigin::capture_for_session($s, Some($sid));
            enqueue($s, Some($variant(origin)), $retry, Some($tx));
        }
    };
}

macro_rules! defer_review {
    (sid $retry:expr, $fn_name:ident ($sid:ident : &str $(, $arg:ident : $ty:ty)*) => |$m:ident, $s:ident| $call:expr; $variant:expr) => {
        pub(crate) fn $fn_name($s: &mut App, $sid: &str $(, $arg: $ty)*) {
            if let Some($m) = ready_review_module($s) {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
                $call;
                return;
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            {
                let origin = ActionOrigin::capture_for_session($s, Some($sid));
                review_split::enqueue($s, Some($variant(origin)), $retry, None);
            }
        }
    };
    (tx $retry:expr, $fn_name:ident ($($arg:ident : $ty:ty),*) => |$m:ident, $s:ident, $tx:ident| $call:expr; $variant:expr) => {
        pub(crate) fn $fn_name($s: &mut App, $($arg: $ty,)* $tx: &mut Tx) {
            if let Some($m) = ready_review_module($s) {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
                $call;
                return;
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            {
                let origin = ActionOrigin::capture($s);
                review_split::enqueue($s, Some($variant(origin)), $retry, Some($tx));
            }
        }
    };
    (tx sid $retry:expr, $fn_name:ident ($sid:ident : &str $(, $arg:ident : $ty:ty)*) => |$m:ident, $s:ident, $tx:ident| $call:expr; $variant:expr) => {
        pub(crate) fn $fn_name($s: &mut App, $sid: &str $(, $arg: $ty)*, $tx: &mut Tx) {
            if let Some($m) = ready_review_module($s) {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
                $call;
                return;
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            {
                let origin = ActionOrigin::capture_for_session($s, Some($sid));
                review_split::enqueue($s, Some($variant(origin)), $retry, Some($tx));
            }
        }
    };
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use PendingReviewAction as PR;
use PendingWorkspaceAction as PA;
defer_action!(sid false, ensure_workspace_files(sid: &str) => |m, s| (m.ensure_workspace_files)(s, sid); |origin| PA::EnsureWorkspaceFiles { origin, sid: sid.to_owned() });
defer_action!(sid true, refresh_workspace_tree(sid: &str, force: bool) => |m, s| (m.refresh_workspace_tree)(s, sid, force); |origin| PA::RefreshWorkspaceTree { origin, sid: sid.to_owned(), force });
defer_action!(false, toggle_workspace_dir(dir_path: &str) => |m, s| (m.toggle_workspace_dir)(s, dir_path); |origin| PA::ToggleWorkspaceDir { origin, dir_path: dir_path.to_owned() });
defer_action!(sid false, ensure_file_loaded(sid: &str, path: &str) => |m, s| (m.ensure_file_loaded)(s, sid, path); |origin| PA::EnsureFileLoaded { origin, sid: sid.to_owned(), path: path.to_owned() });
defer_action!(sid true, reload_file(sid: &str, path: &str) => |m, s| (m.reload_file)(s, sid, path); |origin| PA::ReloadFile { origin, sid: sid.to_owned(), path: path.to_owned() });
defer_action!(sid false, read_file(sid: &str, path: &str, force: bool) => |m, s| (m.read_file)(s, sid, path, force); |origin| PA::ReadFile { origin, sid: sid.to_owned(), path: path.to_owned(), force });
defer_action!(tx true, open_file_at(path: &str, preview: bool, lines: Option<(u32, u32)>) => |m, s, tx| (m.open_file_at)(s, path, preview, lines, tx); |origin| PA::OpenFile { origin, path: path.to_owned(), preview, lines });
defer_action!(tx sid true, open_file_for_session(sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool) => |m, s, tx| (m.open_file_for_session)(s, sid, path, preview, lines, steal_focus, tx); |origin| PA::OpenFileForSession { origin, sid: sid.to_owned(), path: path.to_owned(), preview, lines, steal_focus });
defer_action!(tx sid true, open_file_viewer(sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool) => |m, s, tx| (m.open_file_viewer)(s, sid, path, preview, lines, steal_focus, tx); |origin| PA::OpenFileViewer { origin, sid: sid.to_owned(), path: path.to_owned(), preview, lines, steal_focus });
defer_action!(tx sid true, open_file_source(sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool) => |m, s, tx| (m.open_file_source)(s, sid, path, preview, lines, steal_focus, tx); |origin| PA::OpenFileSource { origin, sid: sid.to_owned(), path: path.to_owned(), preview, lines, steal_focus });
defer_action!(tx true, open_file_or_page(path: &str, preview: bool) => |m, s, tx| (m.open_file_or_page)(s, path, preview, tx); |origin| PA::OpenFileOrPage { origin, path: path.to_owned(), preview });
defer_action!(sid false, show_html_source(sid: &str, path: &str) => |m, s| (m.show_html_source)(s, sid, path); |origin| PA::ShowHtmlSource { origin, sid: sid.to_owned(), path: path.to_owned() });
defer_action!(tx true, submit_files_filter() => |m, s, tx| (m.submit_files_filter)(s, tx); |origin| PA::SubmitFilesFilter { origin });
defer_action!(false, request_sidebar_file_search() => |m, s| (m.request_sidebar_file_search)(s); |origin| PA::RequestSidebarFileSearch { origin });
defer_action!(sid false, request_file_search(sid: &str, query: &str) => |m, s| (m.request_file_search)(s, sid, query); |origin| PA::RequestFileSearch { origin, sid: sid.to_owned(), query: query.to_owned() });
defer_action!(sid false, on_open_picker(sid: &str, query: String, focused: bool) => |m, s| (m.files_on_open_picker)(s, sid, query, focused); |origin| PA::OnOpenPicker { origin, sid: sid.to_owned(), query, focused });
defer_review!(tx sid true, show_review(sid: &str) => |m, s, tx| (m.show_review)(s, sid, tx); |origin| PR::ShowReview { origin, sid: sid.to_owned() });
defer_review!(sid true, open_review(sid: &str) => |m, s| (m.open_review)(s, sid); |origin| PR::OpenReview { origin, sid: sid.to_owned() });
defer_review!(sid false, prepare_route(sid: &str) => |m, s| (m.prepare_route)(s, sid); |origin| PR::PrepareRoute { origin, sid: sid.to_owned() });
defer_review!(sid true, ensure_session_review(sid: &str) => |m, s| (m.ensure_session_review)(s, sid); |origin| PR::EnsureSessionReview { origin, sid: sid.to_owned() });
defer_review!(sid false, ensure_session_review_bg(sid: &str) => |m, s| (m.ensure_session_review)(s, sid); |origin| PR::EnsureSessionReview { origin, sid: sid.to_owned() });
defer_review!(sid true, refresh_review_on_open(sid: &str) => |m, s| (m.refresh_review_on_open)(s, sid); |origin| PR::RefreshReviewOnOpen { origin, sid: sid.to_owned() });
defer_review!(sid true, set_session_change_mode(sid: &str, mode: ChangeMode, wait_for_listing: bool) => |m, s| (m.set_session_change_mode)(s, sid, mode, wait_for_listing); |origin| PR::SetSessionChangeMode { origin, sid: sid.to_owned(), mode, wait_for_listing });
defer_review!(sid false, set_session_change_mode_bg(sid: &str, mode: ChangeMode, wait_for_listing: bool) => |m, s| (m.set_session_change_mode)(s, sid, mode, wait_for_listing); |origin| PR::SetSessionChangeMode { origin, sid: sid.to_owned(), mode, wait_for_listing });
defer_review!(tx sid true, open_review_for_session(sid: &str, mode: Option<ChangeMode>, view: Option<DiffMode>, path: Option<&str>, line: Option<u32>) => |m, s, tx| (m.open_review_for_session)(s, sid, mode, view, path, line, tx); |origin| PR::OpenReviewForSession { origin, sid: sid.to_owned(), mode, view, path: path.map(str::to_owned), line });
defer_review!(sid false, expand_review_dir(sid: &str, path: &str, open: bool) => |m, s| (m.expand_review_dir)(s, sid, path, open); |origin| PR::ExpandReviewDir { origin, sid: sid.to_owned(), path: path.to_owned(), open });
defer_review!(tx sid true, diff_focus(sid: &str, path: &str) => |m, s, tx| (m.diff_focus)(s, sid, path, tx); |origin| PR::DiffFocus { origin, sid: sid.to_owned(), path: path.to_owned() });
defer_review!(sid true, diff_retry(sid: &str) => |m, s| (m.diff_retry)(s, sid); |origin| PR::DiffRetry { origin, sid: sid.to_owned() });
defer_action!(sid false, tree_expand_workspace(sid: &str, path: &str, open: bool) => |m, s| (m.tree_expand_workspace)(s, sid, path, open); |origin| PA::TreeExpandWorkspace { origin, sid: sid.to_owned(), path: path.to_owned(), open });
defer_action!(sid false, load_script_file(session: &str, dir: Option<&str>, path: &str) => |m, s| (m.script_file_load)(s, session, dir, path); |origin| PA::LoadScriptFile { origin, session: session.to_owned(), path: path.to_owned() });
defer_action!(tx true, enter_reply_fullscreen(name: &str, clip: Rc<dyn AsRef<rune::Player>>) => |m, s, tx| (m.enter_reply_fullscreen)(s, name, clip, tx); |origin| PA::EnterReplyFullscreen { origin, name: name.to_owned(), clip });
defer_review!(tx true, filter_open_review(sid: &str, path: &str) => |m, s, tx| (m.filter_open_review)(s, sid, path, tx); |origin| PR::OpenFilterMatchReview { origin, sid: sid.to_owned(), path: path.to_owned() });

pub(crate) fn tree_reveal(s: &mut App, sid: &str, path: &str, workspace: bool, tx: &mut Tx) {
    if workspace {
        if let Some(m) = ready_module(s) {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
            (m.tree_reveal)(s, sid, path);
            return;
        }
        let origin = ActionOrigin::capture_for_session(s, Some(sid));
        enqueue(s, Some(PA::TreeReveal { origin, sid: sid.to_owned(), path: path.to_owned() }), false, Some(tx));
        return;
    }
    if let Some(m) = ready_review_module(s) {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
        (m.tree_reveal_review)(s, sid, path, tx);
        return;
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let origin = ActionOrigin::capture_for_session(s, Some(sid));
        review_split::enqueue(s, Some(PR::TreeReveal { origin, sid: sid.to_owned(), path: path.to_owned() }), false, Some(tx));
    }
}

pub(crate) fn open_reply_link(s: &mut App, href: &str, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.open_reply_link)(s, href, tx); return; }
    let sid = opencode_kernel::AppEnv::active_session_id(s).map(str::to_owned);
    if try_handle_immediate_link(s, sid.as_deref(), href, false, tx) { return; }
    let origin = ActionOrigin::capture(s);
    enqueue(s, Some(PA::OpenReplyLink { origin, href: href.to_owned(), button: tx.button(), mods: tx.mods() }), true, Some(tx));
}

pub(crate) fn click_reply_link(s: &mut App, url: &str, click: ReplyFileClick, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.click_reply_link)(s, url, click, tx); return; }
    let sid = opencode_kernel::AppEnv::active_session_id(s).map(str::to_owned);
    if try_handle_immediate_link(s, sid.as_deref(), url, false, tx) { return; }
    let origin = ActionOrigin::capture(s);
    enqueue(s, Some(PA::ClickReplyLink { origin, url: url.to_owned(), click, button: tx.button(), mods: tx.mods() }), true, Some(tx));
}

pub(crate) fn open_link(s: &mut App, sid: &str, from: Option<&str>, href: &str, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.open_link)(s, sid, from, href, tx); return; }
    if try_handle_immediate_link(s, Some(sid), href, from.is_some(), tx) { return; }
    let origin = ActionOrigin::capture(s);
    enqueue(s, Some(PA::OpenLink { origin, sid: sid.to_owned(), from: from.map(str::to_owned), href: href.to_owned(), button: tx.button(), mods: tx.mods() }), true, Some(tx));
}

pub(crate) fn custom_diff_focus(s: &mut App, plugin: &str, id: u64, path: &str) {
    if super::is_failed_custom_diff(s, plugin, id) { return; }
    if let Some(m) = ready_module(s) { (m.custom_diff_focus)(s, plugin, id, path); return; }
    if focus_pending_custom_diff(s, plugin, id, path) { return; }
    enqueue(s, Some(PA::CustomDiffFocus { plugin: plugin.to_owned(), id, path: path.to_owned() }), false, None);
}

pub(crate) fn open_change(s: &mut App, sid: &str, path: &str, anchor: Option<&Anchor>, tx: &mut Tx) -> String {
    if let Some(m) = ready_review_module(s) { return (m.open_change)(s, sid, path, anchor, tx); }
    s.show_pane_tab(tx, |s| s.show_side_tab(sid, review::REVIEW_KEY, None));
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let origin = ActionOrigin::capture(s);
        review_split::enqueue(s, Some(PR::OpenChange { origin, sid: sid.to_owned(), path: path.to_owned(), anchor: anchor.cloned() }), true, Some(tx));
    }
    review::REVIEW_KEY.to_owned()
}