//! Desktop host adapter for `opencode-feature-timeline-extras::auto_accept`
//! (`features/timeline-extras`).

pub use opencode_feature_timeline_extras::auto_accept::*;

use std::borrow::Cow;

use opencode_kit::model::Pending;
use rune::Tx;

use crate::App;

#[inline]
fn active_scope_str(s: &App) -> &str {
    let key = crate::servers::runtime::active(s);
    if key.is_sidecar() { opencode_kit::servers::ServerScope::LOCAL } else { key.as_str() }
}

impl AutoAcceptHost for App {
    fn auto_accept_default(&self) -> bool {
        self.settings.auto_accept
    }

    fn project_auto_accept(&self, scope: &str, project_id: &str) -> Option<bool> {
        self.settings.project_auto_accept_for(scope, project_id)
    }

    fn set_auto_accept_default(&mut self, on: bool) {
        self.change_settings(|s| s.auto_accept = on);
    }

    fn set_project_auto_accept_override(&mut self, scope: &str, project_id: &str, on: Option<bool>) {
        let scope = scope.to_owned();
        let project = project_id.to_owned();
        self.change_settings(|s| s.set_project_auto_accept_for(&scope, &project, on));
    }

    fn session_scope(&self, _session_id: &str) -> Cow<'_, str> {
        // `self.pending`, `self.session()`, and `self.project_for_session()` all belong to the
        // window's active checked-out server, so scope must match `active(self)` (never the first
        // tab sharing a bare session ID across servers). Borrowed slice avoids any `Arc`/`String`
        // allocation on hot dock and status polls; also compiles on `wasm32`.
        Cow::Borrowed(active_scope_str(self))
    }

    fn active_scope(&self) -> Cow<'_, str> {
        Cow::Borrowed(active_scope_str(self))
    }

    fn project_id_for_session(&self, session_id: &str) -> Option<&str> {
        self.session_untracked(session_id)
            .and_then(|i| self.project_for_session(i))
            .map(|p| p.id.as_str())
    }

    fn pending(&self) -> &[Pending] {
        &self.pending
    }

    fn reply_permission(&mut self, id: &str, decision: &str) {
        App::auto_reply_permission(self, id, decision);
    }
}

impl App {
    pub fn set_auto_accept(&mut self, on: bool) {
        opencode_feature_timeline_extras::auto_accept::set_auto_accept(self, on);
    }

    pub fn set_project_auto_accept(&mut self, project: &str, on: Option<bool>) {
        opencode_feature_timeline_extras::auto_accept::set_project_auto_accept(self, project, on);
    }

    pub fn auto_accepts(&self, session: &str) -> bool {
        opencode_feature_timeline_extras::auto_accept::auto_accepts(self, session)
    }

    pub(crate) fn auto_accepting(&self) -> bool {
        opencode_feature_timeline_extras::auto_accept::auto_accepting(self)
    }

    pub fn toggle_auto_accept(&mut self, tx: &mut Tx) {
        opencode_feature_timeline_extras::auto_accept::toggle_auto_accept(self, tx);
    }

    pub(crate) fn auto_answer(&mut self, id: &str) {
        opencode_feature_timeline_extras::auto_accept::auto_answer(self, id);
    }
}
