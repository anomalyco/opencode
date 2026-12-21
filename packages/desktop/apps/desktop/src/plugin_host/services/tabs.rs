//! The `Tabs` JS service (contract 1.14): lists, opens, focuses, closes, and reorders window
//! tabs across all connected servers, matching official Desktop's `ctx.tabs`.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::servers::ServerKey;
use opencode_plugin_runtime::bindings::{Encoded, TypedVal, services::tabs as binding};
use opencode_plugin_spec as spec;
use rune::Tx;

use super::session::server_id;
use super::session_peer::peer_root_of;
use super::{HostCtx, JsResult, Val, lazy_signals, spec_half, with_app};
use crate::pickers::PickerHost as _;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::vm::Vmx;
use crate::servers::runtime::same_peer_key;
use crate::tabs::{Tab, TabKind};
use crate::{App, Route};

struct TabsHost {
    plugin: Rc<str>,
    server: Option<std::sync::Arc<str>>,
}

impl binding::Service for TabsHost {
    fn list(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::TabInfo>>> {
        cx::read(Dep::Tabs);
        with_app("Tabs.List", |app| {
            TypedVal::snapshot(ctx, "tabs", tabs_version(app), || {
                let active_tab = app.current_tab();
                let active_server = crate::servers::runtime::active(app);
                let info = |tab: &Tab| {
                    let id = tab.uid();
                    let (title, directory) = tab_meta(app, active_server, tab);
                    spec::TabInfo {
                        active: active_tab.as_deref() == Some(id.as_str()),
                        id,
                        kind: match tab.kind {
                            TabKind::Session => spec::TabKind::Session,
                            TabKind::Draft => spec::TabKind::Draft,
                        },
                        title: crate::tabs::tab_title(title),
                        server: server_id(&tab.server),
                        directory: directory.to_owned(),
                        session_id: (!tab.is_draft()).then(|| tab.id.clone()),
                    }
                };
                Ok(app.tabs.iter().filter(|t| self.server.as_deref().is_none_or(|o| super::session_peer::origin_matches_key(o, &t.server))).map(info).collect::<Vec<_>>())
            })
            .map(Encoded::Ready)
        })
    }

    fn open(&self, _ctx: &mut HostCtx<'_>, spec: Option<spec::TabOpenSpec>) -> JsResult<Option<String>> {
        let s = spec.unwrap_or_default();
        let Some(scoped) = super::session_peer::scoped_server_key(self.server.as_deref(), s.server.as_deref().filter(|key| !key.is_empty())) else {
            return Err(super::JsError::runtime("Remote plugin cannot target another server"));
        };
        let result = with_app("Tabs.Open", |app| {
            let active = crate::servers::runtime::active(app);
            let server_key = match scoped {
                Some(resolved) => {
                    let is_active = same_peer_key(&resolved, active);
                    if crate::servers::runtime::signed_out(&resolved)
                        || !(is_active || crate::servers::runtime::listed().iter().any(|l| same_peer_key(&l.key, &resolved) && !l.signed_out))
                    {
                        return Ok(None);
                    }
                    if is_active { active.clone() } else { resolved }
                }
                None => active.clone(),
            };
            let focus = s.focus.unwrap_or(true);
            let (uid, session_id, draft_id) = match s.session_id.filter(|id| !id.is_empty()) {
                Some(sid) => {
                    let root = peer_root_of(app, &server_key, &sid);
                    let uid = existing_session_tab(app, &server_key, &root)
                        .map_or_else(|| crate::tabs::session_uid(&server_key, &root), Tab::uid);
                    (uid, Some(sid), None)
                }
                None => {
                    let draft_id = crate::tabs::draft_id();
                    (draft_id.clone(), None, Some(draft_id))
                }
            };
            Ok(Some((uid, Request::OpenTab { server: server_key, session_id, draft_id, directory: s.directory, focus })))
        })?;
        Ok(result.map(|(uid, req)| {
            cx::ask(&self.plugin, req);
            uid
        }))
    }

    fn focus(&self, _ctx: &mut HostCtx<'_>, tab_id: String) -> JsResult<()> {
        if self.allows_tab(&tab_id)? { cx::ask(&self.plugin, Request::FocusTab(tab_id)); }
        Ok(())
    }

    fn close(&self, _ctx: &mut HostCtx<'_>, tab_id: String) -> JsResult<()> {
        if self.allows_tab(&tab_id)? { cx::ask(&self.plugin, Request::CloseTab(tab_id)); }
        Ok(())
    }

    fn r#move(&self, _ctx: &mut HostCtx<'_>, tab_id: String, index: i64) -> JsResult<()> {
        if self.allows_tab(&tab_id)? { cx::ask(&self.plugin, Request::MoveTab { tab_id, index }); }
        Ok(())
    }
}

impl TabsHost {
    fn allows_tab(&self, tab_id: &str) -> JsResult<bool> {
        let Some(origin) = self.server.as_deref() else { return Ok(true); };
        with_app("Tabs", |app| Ok(app.tab(tab_id).is_some_and(|t| super::session_peer::origin_matches_key(origin, &t.server))))
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(TabsHost { plugin: vmx.half.id.clone(), server: vmx.half.server.clone() }))?;
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}

/// Returns an already-open session tab for `root` on `server` or an equivalent peer alias,
/// preferring an exact `ServerKey` match when both exist.
fn existing_session_tab<'a>(app: &'a App, server: &ServerKey, root: &str) -> Option<&'a Tab> {
    app.tabs
        .iter()
        .find(|t| !t.is_draft() && t.id == root && t.server == *server)
        .or_else(|| app.tabs.iter().find(|t| !t.is_draft() && t.id == root && same_peer_key(&t.server, server)))
}

fn tab_meta<'a>(app: &'a App, active_server: &ServerKey, tab: &'a Tab) -> (&'a str, &'a str) {
    if !tab.is_draft() && same_peer_key(&tab.server, active_server) && let Some(info) = app.session(&tab.id) {
        return (&info.title, &info.directory);
    }
    (&tab.title, &tab.directory)
}

/// Version hash of this window's tabs list, order, metadata, and active tab (`Dep::Tabs`, `Tabs.Changed`).
pub fn tabs_version(app: &App) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let active_server = crate::servers::runtime::active(app);
    app.current_tab_str().hash(&mut h);
    app.tabs.len().hash(&mut h);
    for tab in app.tabs.iter() {
        let (title, dir) = tab_meta(app, active_server, tab);
        (tab.uid_str(), tab.kind, title, &tab.server, dir).hash(&mut h);
    }
    h.finish()
}

pub(crate) fn apply_open(app: &mut App, server: ServerKey, session_id: Option<String>, draft_id: Option<String>, directory: Option<String>, focus: bool, tx: &mut Tx) {
    if crate::servers::runtime::signed_out(&server) {
        return;
    }
    tx.instant();
    if let Some(sid) = session_id {
        if focus {
            app.close_settings();
            crate::servers::runtime::switch(app, &server);
            let root = app.root_of(&sid).to_owned();
            let existing_uid = existing_session_tab(app, &server, &root).map(Tab::uid);
            if let Some(uid) = existing_uid.filter(|_| root == sid) {
                app.select_tab(&uid, tx);
            } else {
                app.open(&sid, tx);
            }
        } else {
            let active = crate::servers::runtime::active(app).clone();
            if same_peer_key(&server, &active) {
                let exists = {
                    let root = app.root_of(&sid);
                    existing_session_tab(app, &active, root).is_some()
                };
                if !exists {
                    app.open_in_background(&sid);
                }
            } else {
                let root = peer_root_of(app, &server, &sid);
                if existing_session_tab(app, &server, &root).is_none() {
                    let (title, dir) = crate::servers::runtime::peer(&server)
                        .and_then(|peer| peer.with_data(|sessions, _, _| sessions.iter().find(|s| s.id == root).map(|s| (s.title.to_string(), s.directory.clone()))))
                        .flatten()
                        .unwrap_or_else(|| (String::new(), directory.unwrap_or_default()));
                    app.tabs.push(Tab::session(root, title, dir).on(server));
                    app.save_tabs();
                }
            }
        }
        return;
    }

    let id = draft_id.unwrap_or_else(crate::tabs::draft_id);
    let explicit_dir = directory.filter(|d| !d.is_empty());
    if focus {
        app.close_settings();
        app.close_picker(false);
        *app.opening = None;
        crate::servers::runtime::switch(app, &server);
        let dir = if let Some(dir) = explicit_dir {
            (*app.default_dir).clone_from(&dir);
            dir
        } else {
            let first = app.projects.first().map(|p| p.directory.clone());
            first.filter(|d| !d.is_empty() && !server.is_sidecar()).unwrap_or_else(|| (*app.default_dir).clone())
        };
        app.tabs.push(Tab::draft(id.clone(), dir.clone()).on(server));
        *app.route = Route::Draft(id);
        let _ = app.show_draft();
        app.apply_default_destination();
        if let Some(pid) = app.project_at(&dir).map(|p| p.id.clone()) {
            app.touch_project(&pid);
        }
        if !crate::auto_focus_composer(tx) {
            app.composer.focused = false;
        } else if app.fixture_run.stage.is_none() {
            app.search.focused = false;
            if app.kernel.slots.try_untracked(&crate::find::FIND).is_some_and(|f| f.input.focused) {
                app.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
            }
            if app.kernel.slots.try_untracked(&crate::panels::SIDE).is_some_and(|side| side.focus.is_focused()) {
                app.kernel.slots.get_mut(&crate::panels::SIDE).focus.blur();
            }
            crate::plugin_host::blur_fields(app);
            app.composer.focused = true;
            tx.focus("prompt", tx.focus_visible());
        }
        app.save_tabs();
        tx.settle();
    } else {
        let dir = explicit_dir.unwrap_or_else(|| {
            if same_peer_key(&server, crate::servers::runtime::active(app)) {
                (*app.default_dir).clone()
            } else {
                crate::servers::runtime::with_server(app, &server, |s| s.projects.first().map(|p| p.directory.clone()).unwrap_or_default()).unwrap_or_default()
            }
        });
        app.tabs.push(Tab::draft(id, dir).on(server));
        app.save_tabs();
    }
}

pub(crate) fn apply_focus(app: &mut App, tab_id: &str, tx: &mut Tx) {
    if app.tab_at(tab_id).is_some() {
        app.select_tab(tab_id, tx);
    }
}

pub(crate) fn apply_close(app: &mut App, tab_id: &str, tx: &mut Tx) {
    app.close_tab(tab_id, tx);
}

pub(crate) fn apply_move(app: &mut App, tab_id: &str, index: i64, tx: &mut Tx) {
    let Some(from) = app.tab_at(tab_id) else { return };
    if app.tabs.is_empty() {
        return;
    }
    let to = usize::try_from(index.max(1) - 1).unwrap_or(usize::MAX).min(app.tabs.len() - 1);
    if from != to {
        tx.instant();
        app.move_tab(from, to);
    }
}
