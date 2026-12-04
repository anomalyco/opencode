//! The `Tabs` JS service (contract 1.14): lists, opens, focuses, closes, and reorders window
//! tabs across all connected servers, matching official Desktop's `ctx.tabs`.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::servers::ServerKey;
use opencode_plugin_spec as spec;
use rune::Tx;

use super::session::server_id;
use super::session_peer::{peer_root_of, resolve_server_key};
use super::{
    HostCtx, JsResult, Val, arg_i64, arg_opt_decode, arg_str, lazy_signals, method, record,
    snapshot, with_app,
};
use crate::pickers::PickerHost as _;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::vm::Vmx;
use crate::tabs::{Tab, TabKind};
use crate::{App, Route};

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    method(ctx, obj, "List", |ctx, _| {
        cx::read(Dep::Tabs);
        with_app("Tabs.List", |app| {
            let ver = tabs_version(app);
            snapshot(ctx, "tabs", ver, |ctx| {
                let active_tab = app.current_tab();
                let active_server = crate::servers::runtime::active(app);
                let entries: Vec<Val> = app
                    .tabs
                    .iter()
                    .map(|tab| {
                        let uid = tab.uid();
                        let (title, directory) = tab_meta(app, active_server, tab);
                        let display_title = crate::tabs::tab_title(title);
                        let kind = match tab.kind {
                            TabKind::Session => "session",
                            TabKind::Draft => "draft",
                        };
                        let active = active_tab.as_deref() == Some(uid.as_str());
                        record(ctx, 7, |e| {
                            e.str("id", &uid);
                            e.str("kind", kind);
                            e.str("title", &display_title);
                            e.str("server", &server_id(&tab.server));
                            e.str("directory", directory);
                            e.opt_str("sessionId", (!tab.is_draft()).then_some(tab.id.as_str()));
                            e.bool("active", active);
                        })
                    })
                    .collect();
                Ok(ctx.new_array_from(&entries))
            })
        })
    });
    let p = vmx.half.id.clone();
    method(ctx, obj, "Open", move |ctx, args| {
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
    let p = vmx.half.id.clone();
    method(ctx, obj, "Focus", move |ctx, args| {
        let tab_id = arg_str(ctx, args, 0)?;
        cx::ask(&p, Request::FocusTab(tab_id));
        Ok(Val::UNDEFINED)
    });
    let p = vmx.half.id.clone();
    method(ctx, obj, "Close", move |ctx, args| {
        let tab_id = arg_str(ctx, args, 0)?;
        cx::ask(&p, Request::CloseTab(tab_id));
        Ok(Val::UNDEFINED)
    });
    let p = vmx.half.id.clone();
    method(ctx, obj, "Move", move |ctx, args| {
        let tab_id = arg_str(ctx, args, 0)?;
        let index = arg_i64(args, 1)?;
        cx::ask(&p, Request::MoveTab { tab_id, index });
        Ok(Val::UNDEFINED)
    });
    lazy_signals(ctx, vmx, obj, "Tabs", &["Changed"])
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
                                    .map(|s| (s.title.clone(), s.directory.clone()))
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
