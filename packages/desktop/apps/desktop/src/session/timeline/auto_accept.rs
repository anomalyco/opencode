//! Desktop host adapter for `opencode-feature-timeline-extras::auto_accept`
//! (`features/timeline-extras`).
//!
//! All `<App as AutoAcceptHost>` coercions and the localized toggle toast live behind
//! `#[rune::split("session_overlays")]` in `crate::todos::split`. On split `wasm32` builds before
//! the chunk loads, settings reads, settings writes, and `auto_answer` execute synchronously with
//! identical semantics (zero dropped or raced permission approvals and zero chunk load when
//! disabled), while `toggle_auto_accept` applies the toggle immediately and queues only its toast
//! until `session_overlays` finishes loading.

#![deny(unsafe_code)]

use std::borrow::Cow;

use opencode_feature_timeline_extras::auto_accept::AutoAcceptHost;
use opencode_kit::model::Pending;
use rune::Tx;

use crate::App;
use crate::todos::split;

#[inline]
fn active_scope_str(s: &App) -> &str {
    let key = crate::servers::runtime::active(s);
    if key.is_sidecar() { opencode_kit::servers::ServerScope::LOCAL } else { key.as_str() }
}

fn project_id_for_session<'a>(s: &'a App, session_id: &str) -> Option<&'a str> {
    s.session_untracked(session_id)
        .and_then(|i| s.project_for_session(i))
        .map(|p| p.id.as_str())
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
        project_id_for_session(self, session_id)
    }

    fn pending(&self) -> &[Pending] {
        &self.pending
    }

    fn reply_permission(&mut self, id: &str, decision: &str) {
        App::reply_permission(self, id, decision);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn active_session_target(s: &App) -> Option<(&str, &str)> {
    let id = s.active_session_id()?;
    let project = project_id_for_session(s, id)?;
    Some((active_scope_str(s), project))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn auto_accepts_unloaded(s: &App, session: &str) -> bool {
    let scope = active_scope_str(s);
    if scope.contains('\0') {
        return false;
    }
    match project_id_for_session(s, session) {
        Some(id) if id.contains('\0') => false,
        Some(id) => s.settings.project_auto_accept_for(scope, id).unwrap_or(s.settings.auto_accept),
        None => s.settings.auto_accept,
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn auto_accepting_unloaded(s: &App) -> bool {
    match active_session_target(s) {
        Some((scope, project)) => {
            s.settings.project_auto_accept_for(scope, project).unwrap_or(s.settings.auto_accept)
        }
        None => s.settings.auto_accept,
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn answer_auto_accepted_unloaded(s: &mut App) {
    let open: Vec<String> = s
        .pending
        .iter()
        .filter_map(|p| match p {
            Pending::Permission { id, session, required: false, .. }
                if auto_accepts_unloaded(s, session) =>
            {
                Some(id.clone())
            }
            _ => None,
        })
        .collect();
    for id in open {
        App::reply_permission(s, &id, "once");
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn toggle_unloaded(s: &mut App, tx: &mut Tx) -> (bool, bool) {
    tx.instant();
    let target = active_session_target(s).map(|(scope, project)| (scope.to_owned(), project.to_owned()));
    let has_project = target.is_some();
    let active = !auto_accepting_unloaded(s);
    let default = s.settings.auto_accept;
    match target {
        None => {
            s.change_settings(|st| st.auto_accept = active);
            answer_auto_accepted_unloaded(s);
        }
        Some((scope, project)) => {
            let override_val = (active != default).then_some(active);
            s.change_settings(|st| st.set_project_auto_accept_for(&scope, &project, override_val));
            answer_auto_accepted_unloaded(s);
        }
    }
    (active, has_project)
}

impl App {
    pub fn set_auto_accept(&mut self, on: bool) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().aa_set_auto_accept)(self, on);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.aa_set_auto_accept)(self, on);
            } else {
                self.change_settings(|s| s.auto_accept = on);
                answer_auto_accepted_unloaded(self);
            }
        }
    }

    pub fn set_project_auto_accept(&mut self, project: &str, on: Option<bool>) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().aa_set_project_auto_accept)(self, project, on);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.aa_set_project_auto_accept)(self, project, on);
            } else {
                let scope = active_scope_str(self).to_owned();
                let project = project.to_owned();
                self.change_settings(|s| s.set_project_auto_accept_for(&scope, &project, on));
                answer_auto_accepted_unloaded(self);
            }
        }
    }

    pub fn auto_accepts(&self, session: &str) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().aa_auto_accepts)(self, session)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.aa_auto_accepts)(self, session)
            } else {
                auto_accepts_unloaded(self, session)
            }
        }
    }

    pub(crate) fn auto_accepting(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().aa_auto_accepting)(self)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.aa_auto_accepting)(self)
            } else {
                auto_accepting_unloaded(self)
            }
        }
    }

    pub fn toggle_auto_accept(&mut self, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().aa_toggle)(self, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.aa_toggle)(self, tx);
            } else {
                let (active, has_project) = toggle_unloaded(self, tx);
                split::extras::queue_toggle_toast(self, active, has_project, tx);
            }
        }
    }

    pub(crate) fn auto_answer(&mut self, id: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().aa_auto_answer)(self, id);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.aa_auto_answer)(self, id);
            } else {
                let covered = self.pending.iter().any(|p| {
                    matches!(
                        p,
                        Pending::Permission { id: pid, session, required: false, .. }
                            if pid == id && auto_accepts_unloaded(self, session)
                    )
                });
                if covered {
                    App::reply_permission(self, id, "once");
                }
            }
        }
    }
}
