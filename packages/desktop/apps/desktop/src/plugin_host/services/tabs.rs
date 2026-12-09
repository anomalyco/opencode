//! The `Tabs` JS service (contract 1.14): lists, opens, focuses, closes, and reorders window
//! tabs across all connected servers, matching official Desktop's `ctx.tabs`.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::servers::ServerKey;
use opencode_plugin_runtime::bindings::{Encoded, TypedVal, services::tabs as binding};
use opencode_plugin_spec as spec;
use rune::Tx;

use super::session::server_id;
use super::session_peer::{peer_root_of, resolve_server_key};
use super::{HostCtx, JsResult, Val, arg_opt_decode, lazy_signals, method, spec_half, with_app};
use crate::pickers::PickerHost as _;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::vm::Vmx;
use crate::tabs::{Tab, TabKind};
use crate::{App, Route};

struct TabsHost {
    plugin: Rc<str>,
}

impl binding::Service for TabsHost {
    fn list(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::TabInfo>>> {
        cx::read(Dep::Tabs);
        with_app("Tabs.List", |app| {
            let ver = tabs_version(app);
            TypedVal::snapshot(ctx, "tabs", ver, || {
                let active_tab = app.current_tab();
                let active_server = crate::servers::runtime::active(app);
                let entries: Vec<spec::TabInfo> = app
                    .tabs
                    .iter()
                    .map(|tab| {
                        let id = tab.uid();
                        let (title, directory) = tab_meta(app, active_server, tab);
                        let kind = match tab.kind {
                            TabKind::Session => spec::TabKind::Session,
                            TabKind::Draft => spec::TabKind::Draft,
                        };
                        let active = active_tab.as_deref() == Some(id.as_str());
                        spec::TabInfo {
                            id,
                            kind,
                            title: crate::tabs::tab_title(title),
                            server: server_id(&tab.server),
                            directory: directory.to_owned(),
                            session_id: (!tab.is_draft()).then(|| tab.id.clone()),
                            active,
                        }
                    })
                    .collect();
                Ok(entries)
            })
            .map(Encoded::Ready)
        })
    }

    fn focus(&self, _ctx: &mut HostCtx<'_>, tab_id: String) -> JsResult<()> {
        cx::ask(&self.plugin, Request::FocusTab(tab_id));
        Ok(())
    }

    fn close(&self, _ctx: &mut HostCtx<'_>, tab_id: String) -> JsResult<()> {
        cx::ask(&self.plugin, Request::CloseTab(tab_id));
        Ok(())
    }

    fn r#move(&self, _ctx: &mut HostCtx<'_>, tab_id: String, index: i64) -> JsResult<()> {
        cx::ask(&self.plugin, Request::MoveTab { tab_id, index });
        Ok(())
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let p = vmx.half.id.clone();
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(TabsHost { plugin: p.clone() }))?;
    // Handwritten opt-out (`rust: false`): accepts nullish spec via `arg_opt_decode` for default draft tabs.
    method(ctx, obj, binding::KEY_OPEN.as_str(), move |ctx, args| {
        let s: spec::TabOpenSpec = arg_opt_decode(ctx, args, 0, "TabOpenSpec")?;
        let result = with_app("Tabs.Open", |app| {
            let active = crate::servers::runtime::active(app);
            let server_key = match s.server.as_deref() {
                Some(key) if !key.is_empty() => {
                    let resolved = resolve_server_key(key);
                    if crate::servers::runtime::signed_out(&resolved) {
                        return Ok(None);
                    }
                    let known = resolved == *active
                        || crate::servers::runtime::listed()
                            .iter()
                            .any(|l| l.key == resolved && !l.signed_out);
                    if !known {
                        return Ok(None);
                    }
                    resolved
                }
                _ => active.clone(),
            };
            let focus = s.focus.unwrap_or(true);
            if let Some(sid) = s.session_id.filter(|id| !id.is_empty()) {
                let root = if server_key == *active {
                    app.root_of(&sid).to_owned()
                } else {
                    peer_root_of(&server_key, &sid)
                };
                let uid = crate::tabs::session_uid(&server_key, &root);
                if !focus && app.tab_layout() == crate::layout_state::TabLayout::Inbox {
                    // Inbox layout does not create background session tabs.
                    let existing =
                        app.tabs.iter().any(|t| t.is(&server_key, &root) && !t.is_draft());
                    if !existing {
                        return Ok(None);
                    }
                }
                Ok(Some((
                    uid,
                    Request::OpenTab {
                        server: server_key,
                        session_id: Some(sid),
                        draft_id: None,
                        directory: s.directory,
                        focus,
                    },
                )))
            } else {
                let draft_id = crate::tabs::draft_id();
                Ok(Some((
                    draft_id.clone(),
                    Request::OpenTab {
                        server: server_key,
                        session_id: None,
                        draft_id: Some(draft_id),
                        directory: s.directory,
                        focus,
                    },
                )))
            }
        })?;
        match result {
            Some((uid, req)) => {
                cx::ask(&p, req);
                Ok(ctx.new_str(&uid))
            }
            None => Ok(Val::NULL),
        }
    });
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}

fn tab_meta<'a>(app: &'a App, active_server: &ServerKey, tab: &'a Tab) -> (&'a str, &'a str) {
    if !tab.is_draft()
        && tab.server == *active_server
        && let Some(info) = app.session(&tab.id)
    {
        return (&info.title, &info.directory);
    }
    (&tab.title, &tab.directory)
}

/// Version hash of this window's tabs list, order, metadata, and active tab (`Dep::Tabs`, `Tabs.Changed`).
pub fn tabs_version(app: &App) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let active_server = crate::servers::runtime::active(app);
    app.current_tab().hash(&mut h);
    app.tabs.len().hash(&mut h);
    for tab in app.tabs.iter() {
        let (title, dir) = tab_meta(app, active_server, tab);
        (tab.uid(), tab.kind, title, &tab.server, dir).hash(&mut h);
    }
    h.finish()
}

pub(crate) fn apply_open(
    app: &mut App,
    server: ServerKey,
    session_id: Option<String>,
    draft_id: Option<String>,
    directory: Option<String>,
    focus: bool,
    tx: &mut Tx,
) {
    if crate::servers::runtime::signed_out(&server) {
        return;
    }
    tx.instant();
    if let Some(sid) = session_id {
        if focus {
            app.close_settings();
            crate::servers::runtime::switch(app, &server);
            let root = app.root_of(&sid).to_owned();
            let uid = crate::tabs::session_uid(&server, &root);
            if app.tab(&uid).is_some() && root == sid {
                app.select_tab(&uid, tx);
            } else {
                app.open(&sid, tx);
            }
        } else {
            let active = crate::servers::runtime::active(app).clone();
            if server == active {
                app.open_in_background(&sid);
            } else if app.tab_layout() != crate::layout_state::TabLayout::Inbox {
                let root = peer_root_of(&server, &sid);
                if !app.tabs.iter().any(|t| t.is(&server, &root) && !t.is_draft()) {
                    let (title, dir) = crate::servers::runtime::peer(&server)
                        .and_then(|peer| {
                            peer.with_data(|sessions, _, _| {
                                sessions
                                    .iter()
                                    .find(|s| s.id == root)
                                    .map(|s| (s.title.to_string(), s.directory.clone()))
                            })
                        })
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
            *app.default_dir = dir.clone();
            dir
        } else {
            app.projects
                .first()
                .map(|p| p.directory.clone())
                .filter(|d| !d.is_empty() && !server.is_sidecar())
                .unwrap_or_else(|| (*app.default_dir).clone())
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
            app.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
            app.kernel.slots.get_mut(&crate::panels::SIDE).focus.blur();
            crate::plugin_host::blur_fields(app);
            app.composer.focused = true;
            tx.focus("prompt", tx.focus_visible());
        }
        app.save_tabs();
        tx.settle();
    } else {
        let dir = explicit_dir.unwrap_or_else(|| {
            if server == *crate::servers::runtime::active(app) {
                (*app.default_dir).clone()
            } else {
                crate::servers::runtime::with_server(app, &server, |s| {
                    s.projects.first().map(|p| p.directory.clone()).unwrap_or_default()
                })
                .unwrap_or_default()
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
    let Some(from) = app.tab_at(tab_id) else {
        return;
    };
    if app.tabs.is_empty() {
        return;
    }
    let to = usize::try_from(index.max(1) - 1)
        .unwrap_or(usize::MAX)
        .min(app.tabs.len() - 1);
    if from != to {
        tx.instant();
        app.move_tab(from, to);
    }
}
