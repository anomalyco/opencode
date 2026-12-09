//! Desktop host adapter for `opencode-feature-review` (`features/review`).

pub use opencode_feature_review::*;

mod stories;

use opencode_code_view::ExpandMode;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::client::Server;
use opencode_kit::wire_error::WireError;
use rune::time::Instant;
use rune::Tx;
use rune_kit::diff::DiffMode;
use serde_json::Value;

use crate::jobs::Apply;
use crate::{App, Route, Source};

pub(crate) static REVIEW: Slot<ReviewPane> = Slot::new();

impl ReviewHost for App {
    fn review(&self) -> &ReviewPane {
        self.kernel.slots.get(&REVIEW)
    }

    fn review_mut(&mut self) -> &mut ReviewPane {
        self.kernel.slots.get_mut(&REVIEW)
    }

    fn session_directory(&self, sid: &str) -> Option<&str> {
        self.session(sid).map(|s| s.directory.as_str())
    }

    fn session_project_root(&self, sid: &str) -> Option<String> {
        let info = self.session(sid)?;
        let dir = info.directory.as_str();
        if let Some(project) = self.project_for_session(info) {
            if dir.is_empty() {
                return Some(project.directory.clone());
            }
            // Resolve to the session's active worktree root (longest matching worktree containing
            // `info.directory`), else `project.directory` if it contains `info.directory`, else
            // `info.directory` (`packages/gui-plugins/src/review/folder-machine.ts`).
            if let Some(worktree) = self
                .project_worktrees(&project.id, &project.directory)
                .into_iter()
                .filter(|w| opencode_kit::path::contains(w, dir))
                .max_by_key(|w| opencode_kit::path::trim(w).len())
            {
                return Some(worktree);
            }
            if opencode_kit::path::contains(&project.directory, dir) {
                return Some(project.directory.clone());
            }
        }
        Some(info.directory.clone())
    }

    fn live_server(&self) -> Option<&Server> {
        match &*self.source {
            Source::Live { server, .. } => Some(server),
            Source::Fixture => None,
        }
    }

    fn fixture_root(&self) -> Option<&Value> {
        Some(&self.fixture_run.fixture)
    }

    fn saved_mode(&self, sid: &str) -> Option<ChangeMode> {
        crate::plugin_host::native::diff::stored_review_mode(self, sid)
    }

    fn review_shown(&self) -> bool {
        App::review_shown(self)
    }

    fn should_refresh_on_poll(&self) -> bool {
        App::review_shown(self) || self.fixture_run.stage.is_some()
    }

    fn wrap_lines(&self) -> bool {
        self.settings.mobile_diff_wrap
    }

    fn server_label(&self) -> String {
        crate::servers::runtime::label(crate::servers::runtime::active(self))
    }

    fn format_wire_error(&self, what: &str, error: &WireError) -> String {
        let server = self.server_label();
        crate::errors::UserError::from_wire(what, &server, error).description()
    }

    fn show_review_tab(&mut self, sid: &str, focus_panel: bool, tx: &mut Tx) {
        let saved_focus = (self.composer.focused, self.kernel.slots.get(&crate::panels::SIDE).focus.mode());
        self.show_pane_tab(tx, |s| s.show_side_tab(sid, REVIEW_KEY, None));
        if focus_panel {
            let pane = crate::panels::tabs::session_tab_pane(
                &self.session_side_mut(sid).tab_state.tabs,
                REVIEW_KEY,
            );
            let side = self.kernel.slots.get_mut(&crate::panels::SIDE);
            side.focus.focus();
            side.active_pane_focus = pane;
            self.composer.focused = false;
        } else {
            self.composer.focused = saved_focus.0;
            self.kernel.slots.get_mut(&crate::panels::SIDE).focus.restore(saved_focus.1);
        }
    }

    fn open_file_in_files_panel(&mut self, sid: &str, path: &str, tx: &mut Tx) {
        self.open_link(sid, None, path, tx);
    }

    fn spawn_job(&mut self, job: ReviewJob) {
        self.job(move |srv| {
            let reply = execute_job(srv, job);
            Box::new(move |s: &mut App, tx: &mut Tx| apply_reply(s, reply, tx)) as Apply
        });
    }

    fn trace_review_asked(&self, sid: &str, revision: u64) {
        crate::files::trace::review_asked(sid, revision);
    }

    fn trace_review_landed(&self, sid: &str, revision: u64, swap: Instant, files: usize) {
        crate::files::trace::review_landed(sid, revision, swap, files);
    }
}

impl App {
    /// Opens the review tab, and the side region with it (Desktop's `show`): added to the
    /// strip when it isn't there, selected, its changes read.
    pub fn show_review(&mut self, sid: &str, tx: &mut Tx) {
        show(self, sid, tx);
    }

    /// The changes show somewhere: the side region open, or a narrow window's Changes view.
    pub fn review_shown(&self) -> bool {
        self.side_open() || (self.narrow() && self.narrow_view().starts_with("review"))
    }

    pub fn is_review_active(&self) -> bool {
        if !(self.side_open() || self.fixture_run.stage.is_some()) {
            return false;
        }
        self.resolve_side_region().and_then(|r| r.active.clone()).as_deref() == Some(REVIEW_KEY)
    }

    pub fn note_review_event(&mut self, ty: &str, data: &Value) -> bool {
        note_event(self, ty, data)
    }

    pub fn ensure_session_review(&mut self, session_id: &str) {
        ensure_session(self, session_id);
    }

    pub fn prefetch_review_vcs(&mut self, directory: &str) {
        prefetch_vcs(self, directory);
    }

    pub fn refresh_review_on_open(&mut self, session_id: &str) {
        refresh_on_open(self, session_id);
    }

    pub fn note_review_branch_updated(&mut self, directory: &str, branch: Option<String>) {
        note_branch_updated(self, directory, branch);
    }

    /// Compares `mode` in the routed session's review.
    pub fn set_review_change_mode(&mut self, mode: ChangeMode) {
        set_mode(self, mode);
    }

    pub fn set_session_change_mode(&mut self, sid: &str, mode: ChangeMode) {
        set_session_mode(self, sid, mode);
    }

    pub fn set_review_diff_mode(&mut self, mode: DiffMode) {
        set_diff_mode(self, mode);
    }

    pub fn set_review_expand_mode(&mut self, mode: ExpandMode) {
        set_expand_mode(self, mode);
    }

    /// Loads the whole text of file `f` of the active session's review, which a fold waits on
    /// (`FoldEffect::FetchText`); without a server to ask, the fold gives up at once.
    pub fn request_review_file_text(&mut self, f: usize) {
        request_file_text(self, f);
    }

    pub fn route_supports_review(&self) -> bool {
        matches!(*self.route, Route::Session { .. })
    }

    /// Opens the review of `sid` (the MCP `open_diff` tool, a tool step's change), in `mode` and
    /// `view` when given, at `path` near `line`.
    pub fn open_review_for_session(
        &mut self,
        sid: &str,
        mode: Option<ChangeMode>,
        view: Option<DiffMode>,
        path: Option<&str>,
        line: Option<u32>,
        tx: &mut Tx,
    ) {
        open_for_session(self, sid, mode, view, path, line, tx);
    }

    pub(crate) fn expand_review_dir(&mut self, sid: &str, path: &str, open: bool) {
        expand_folder(self, sid, path, open);
    }
}

/// Kernel feature registration for the Review changes engine.
pub struct ReviewFeature;

impl Feature<App> for ReviewFeature {
    fn id(&self) -> &'static str {
        "feature.review"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&REVIEW);
        builder.add_setup("review.waker", |s, w| {
            opencode_code_view::register_syntax_waker(w.clone());
            s.kernel.slots.get_mut(&REVIEW).set_waker(w);
        });
        // Precaution: `panels.poll` reconciles side tabs before native panel polls run.
        builder
            .schedule(crate::tick::stage::REACT_PANELS, "review.poll", |s, _, tx| poll(s, tx))
            .after("panels.poll");
    }
}
