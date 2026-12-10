//! `Terminal`, `ui.terminalSurface` and `ui.terminalTabLabel`: a session's terminals as the
//! app's terminal engine (`crate::terminal`) runs them, which starts and streams their shells,
//! parses and draws their screens and takes their keys and IME. The terminal plugin lists them
//! as tabs and says what each is called; the engine does the rest.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_runtime::bindings::services::terminal as binding;
use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_decode, arg_opt_bool,
    arg_str, arg_str_vec, arg_val, async_method, data_to_val, map, method,
};
use rune::{El, Ime, KeyEvent, Tx};
use rune_psychoscript::NodeArgs;

use super::super::cx::{self, Dep};
use super::super::services::{spec_half, with_app};
use super::super::vm::Vmx;
use super::{handle_field, p, set_str_field};
use crate::App;

struct TerminalServiceHost;

impl binding::Service for TerminalServiceHost {
    fn available(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        Ok(!crate::flag("--read-only"))
    }

    fn new(&self, _ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<()> {
        // The terminal's pane opens on SIDE_SPRING; `show_pane_tab` lands a tab switch at once.
        with_app("Terminal.New", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if session_id.as_deref().is_none_or(|id| s.active_session_id() == Some(id)) {
                    s.create_terminal_tab(None, tx);
                }
            }));
            Ok(())
        })
    }

    fn toggle(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        with_app("Terminal.Toggle", |app| {
            app.later(Box::new(|s: &mut App, tx: &mut Tx| {
                s.toggle_terminal(tx);
            }));
            Ok(())
        })
    }

    fn select(
        &self,
        _ctx: &mut HostCtx<'_>,
        session_id: String,
        id: String,
        focus: bool,
    ) -> JsResult<()> {
        with_app("Terminal.Select", |app| {
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                s.select_session_terminal(&session_id, &id, focus)
            }));
            Ok(())
        })
    }
}

/// The `Terminal` service.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(TerminalServiceHost))?;
    // Handwritten opt-out (`rust: false`): accepts nullish `open` array as empty `Vec`.
    method(ctx, obj, binding::KEY_LIST.as_str(), |ctx, args| {
        let sid = arg_str(ctx, args, 0)?;
        let open = if arg_val(args, 1).is_nullish() {
            Vec::new()
        } else {
            arg_str_vec(ctx, args, 1)?
        };
        cx::read(Dep::Terminals(sid.clone()));
        let rows = with_app("Terminal.List", |app| {
            let row = |id: &str, title: String, number: usize, hidden: bool| {
                map([
                    ("id", Data::String(id.to_owned())),
                    ("title", Data::String(title)),
                    ("number", Data::Integer(number as i64)),
                    ("hidden", Data::Bool(hidden)),
                ])
            };
            let ws = app
                .kernel
                .slots
                .get(&crate::terminal::TERMINAL)
                .workspaces
                .get(&app.terminal_workspace_key_for_session(&sid));
            Ok(match ws {
                // Still being listed by the server: the tabs the strip holds stay, as before it was asked.
                Some(ws) if ws.call == crate::terminal::calls::Call::Listing => {
                    open.iter().map(|id| row(id, String::new(), 0, true)).collect()
                }
                Some(ws) if !ws.tabs.is_empty() || ws.failure.is_none() => ws
                    .tabs
                    .iter()
                    .map(|t| row(&t.id, t.title.trim().to_owned(), t.title_number, false))
                    .collect(),
                Some(_) => open.iter().map(|id| row(id, String::new(), 0, false)).collect(),
                None => open.iter().map(|id| row(id, String::new(), 0, true)).collect(),
            })
        })?;
        Ok(data_to_val(ctx, &Data::List(rows)))
    });
    method(ctx, obj, binding::KEY_ATTACH.as_str(), |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        let Some(sid) = with_app("Terminal.Attach", |app| {
            Ok(app.active_session_id().map(str::to_owned))
        })?
        else {
            return Ok(Val::NULL);
        };
        Ok(session(ctx, &sid, &id))
    });
    // A terminal of the routed session, on its server, running the spec's program in its folder;
    // its tab joins the session's others.
    method(ctx, obj, binding::KEY_CREATE.as_str(), |ctx, args| {
        let spec: opencode_plugin_spec::TerminalSpec = arg_decode(ctx, args, 0, "TerminalSpec")?;
        let (sid, id) = with_app("Terminal.Create", |app| {
            let sid = app
                .active_session_id()
                .map(str::to_owned)
                .ok_or_else(|| {
                    JsError::runtime("Terminal.Create needs a session: this window shows none")
                })?;
            let cwd = spec.cwd.or(Some(spec.directory));
            let info = app
                .start_terminal(&sid, spec.title, cwd, spec.command, spec.args.unwrap_or_default())
                .map_err(JsError::runtime)?;
            let id = info.id.clone();
            let owner = sid.clone();
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                s.adopt_terminal(&owner, info);
            }));
            Ok((sid, id))
        })?;
        Ok(session(ctx, &sid, &id))
    });
    async_method(ctx, obj, binding::KEY_OPEN_ASYNC.as_str(), open)
}

/// Shows the session's terminal tab on the next poll (starting one when asked or it has none),
/// then answers with its id and where a first terminal opens.
fn open(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let sid = arg_str(ctx, args, 0)?;
    let new = arg_opt_bool(args, 1)?;
    with_app("Terminal.OpenAsync", |app| {
        app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            let id = s.open_terminal_for_session(&sid, new.unwrap_or(false));
            done.complete(map([
                ("id", id.map_or(Data::Nil, Data::String)),
                ("placement", Data::String(s.dock_placement().name().to_owned())),
            ]));
        }));
        Ok(())
    })
}

/// A `PtySession` for terminal `id` of session `sid`.
fn session(ctx: &mut HostCtx<'_>, sid: &str, id: &str) -> Val {
    let obj = ctx.new_object(6);
    set_str_field(ctx, obj, "Id", id);
    set_str_field(ctx, obj, "sessionId", sid);

    let (s_title, i_title) = (sid.to_owned(), id.to_owned());
    method(ctx, obj, "Title", move |ctx, _| {
        cx::read(Dep::Terminals(s_title.clone()));
        let title = with_app("PtySession.Title", |app| {
            let ws = app
                .kernel
                .slots
                .get(&crate::terminal::TERMINAL)
                .workspaces
                .get(&app.terminal_workspace_key_for_session(&s_title));
            Ok(ws
                .and_then(|w| w.tabs.iter().find(|t| t.id == i_title))
                .map(|t| t.title.clone())
                .unwrap_or_default())
        })?;
        Ok(ctx.new_str(&title))
    });

    let (s_run, i_run) = (sid.to_owned(), id.to_owned());
    method(ctx, obj, "Running", move |_, _| {
        cx::read(Dep::Terminals(s_run.clone()));
        let running = with_app("PtySession.Running", |app| {
            let ws = app
                .kernel
                .slots
                .get(&crate::terminal::TERMINAL)
                .workspaces
                .get(&app.terminal_workspace_key_for_session(&s_run));
            Ok(ws.is_some_and(|w| w.tabs.iter().any(|t| t.id == i_run)))
        })?;
        Ok(Val::bool(running))
    });

    let (s_close, i_close) = (sid.to_owned(), id.to_owned());
    method(ctx, obj, "Close", move |_, _| {
        let (sid, id) = (s_close.clone(), i_close.clone());
        with_app("PtySession.Close", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                let wk = s.terminal_workspace_key_for_session(&sid);
                s.close_terminal_tab(&wk, &id, tx);
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });

    let (s_write, i_write) = (sid.to_owned(), id.to_owned());
    method(ctx, obj, "Write", move |ctx, args| {
        let text = arg_str(ctx, args, 0)?;
        let (sid, id) = (s_write.clone(), i_write.clone());
        with_app("PtySession.Write", |app| {
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                let wk = s.terminal_workspace_key_for_session(&sid);
                if let Some(tab) = s
                    .kernel
                    .slots
                    .get(&crate::terminal::TERMINAL)
                    .workspaces
                    .get(&wk)
                    .and_then(|w| w.tabs.iter().find(|t| t.id == id))
                {
                    tab.session.write_bytes(text.into_bytes());
                }
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });

    obj
}

/// Looks up `session`'s terminal workspace by byte-matching `"{server_base}\0{panel_root}"`
/// without allocating a workspace key string (`MAX_TERMINAL_WORKSPACES == 20`).
fn workspace_for_session<'a>(
    app: &'a App,
    workspaces: &'a std::collections::HashMap<String, crate::terminal::TerminalWorkspace>,
    session: &str,
) -> Option<&'a crate::terminal::TerminalWorkspace> {
    let server_base = match &*app.source {
        crate::Source::Live { server, .. } => server.base.as_str(),
        crate::Source::Fixture => "fixture",
    };
    let root = app.panel_root(session);
    let key_len = server_base.len().checked_add(1)?.checked_add(root.len())?;
    workspaces.iter().find_map(|(k, ws)| {
        (k.len() == key_len
            && k.as_bytes().get(server_base.len()) == Some(&0)
            && k.starts_with(server_base)
            && k.ends_with(root))
            .then_some(ws)
    })
}

fn hash_workspace_meta(ws: Option<&crate::terminal::TerminalWorkspace>, h: &mut impl Hasher) {
    match ws {
        Some(ws) => {
            (1u8, &ws.active, &ws.failure, ws.call == crate::terminal::calls::Call::Listing).hash(h);
            ws.tabs.iter().for_each(|t| (&t.id, &t.title, t.title_number).hash(h));
        }
        None => 0u8.hash(h),
    }
}

/// The version of what `Dep::Terminals(session)` reads: its terminals, their titles, the active
/// one and why a list failed.
pub fn version(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let term = app.kernel.slots.get(&crate::terminal::TERMINAL);
    hash_workspace_meta(workspace_for_session(app, &term.workspaces, session), &mut h);
    h.finish()
}

/// Narrow structural version of what `Dep::TerminalScreen(session)` mounts OUTSIDE each tab's
/// isolated `RetainedRegion` (`screen` + `scrollbar`): workspace/tab metadata, outer structural
/// state projected via `Selector<OuterShellStamp>` (mount, failure, size, mouse tracking, find bar
/// counts, password/settled IME cell, OSC 133 marks, settled quote toolbar, link hover, preedit),
/// bell flash, focus, and inline rename.
///
/// Intentionally excludes per-PTY-tick `session.generation()`, `cursor_offset()`, and 2 Hz cursor
/// blink so live PTY output and cursor blinking never invalidate enclosing `side-body`,
/// `bottom-body`, `side-tabbar`, or Psychoscript plugin surfaces.
pub fn screen_version(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let term = app.kernel.slots.get(&crate::terminal::TERMINAL);
    let a11y = term.a11y_active.get();
    let ws = workspace_for_session(app, &term.workspaces, session);
    hash_workspace_meta(ws, &mut h);
    if let Some(ws) = ws {
        ws.tabs.iter().for_each(|t| {
            crate::terminal::outer_shell_stamp(t).hash(&mut h);
            if a11y {
                t.session.generation().hash(&mut h);
            }
        });
    }
    // Untracked clock: `terminal_surface::poll` mutates `TERMINAL` on bell rang/expiry while
    // 2 Hz cursor blink splices directly inside each tab's `RetainedRegion` (except under
    // AccessKit screen-reader mode where the grid mounts directly on `SCREEN_KEY`).
    let now = *app.clock;
    let side = app.kernel.slots.get(&crate::panels::SIDE);
    (
        a11y,
        term.bell.is_ringing(now),
        app.plugins.window_blurred.get(),
        a11y && term.cursor_lit(now),
        app.composer.focused,
        side.focus.is_focused(),
        side.active_pane_focus,
    )
        .hash(&mut h);
    crate::terminal::rename_stamp(app, &mut h);
    h.finish()
}

/// `ui.terminalSurface`: terminal `session` filling the pane (its grid, cursor and selection),
/// or with `narrow` the narrow window's Terminal view of session `sessionId`.
pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    cx::with_app(|app| {
        let pal = p(a);
        if a.flag("narrow") {
            let sid = a
                .string("sessionId")
                .map(str::to_owned)
                .or_else(|| app.active_session_id().map(str::to_owned))
                .unwrap_or_default();
            cx::read(Dep::TerminalScreen(sid.clone()));
            return Ok(crate::terminal::narrow::view(app, &pal, &sid));
        }
        let sid = handle_field(a, "session", "sessionId")
            .ok_or("ui.terminalSurface needs a session from Terminal.Attach")?;
        let id = handle_field(a, "session", "Id").unwrap_or_default();
        cx::read(Dep::TerminalScreen(sid.clone()));
        let size = (
            a.number("width").unwrap_or(0.0) as f32,
            a.number("height").unwrap_or(0.0) as f32,
        );
        Ok(crate::terminal::surface(
            app,
            &pal,
            &sid,
            &id,
            size,
            app.plugins.panel_scale.get(),
            a.flag("focused"),
        ))
    })
    .ok_or_else(|| "ui.terminalSurface draws only in a render".to_owned())?
}

/// `ui.terminalTabLabel`: the prompt glyph and the title, renamed in place by a double-click on
/// the title or from the label's menu.
pub fn label(a: &mut NodeArgs) -> Result<El, String> {
    cx::with_app(|app| {
        let pal = p(a);
        let id = handle_field(a, "session", "Id")
            .ok_or("ui.terminalTabLabel needs a session from Terminal.Attach")?;
        if let Some(sid) = handle_field(a, "session", "sessionId") {
            cx::read(Dep::TerminalScreen(sid));
        }
        let title = a.string("title").unwrap_or_default().to_owned();
        Ok(crate::terminal::tab_label(app, &pal, &id, &title, a.flag("selected")))
    })
    .ok_or_else(|| "ui.terminalTabLabel draws only in a render".to_owned())?
}

/// Lands what the terminals' streams and the rename did.
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    crate::terminal::poll_panel(app, tx)
}

/// Keys for the terminal that has the keyboard.
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    crate::terminal::key_terminal(app, ev, tx)
}

/// IME for the terminal that has the keyboard.
pub fn ime(app: &mut App, ime: &Ime) -> bool {
    crate::terminal::ime_terminal(app, ime)
}
