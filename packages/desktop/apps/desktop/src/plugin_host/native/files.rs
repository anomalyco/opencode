//! `Workspace.OpenTree`, `Workspace.OpenDocument` and `ui.codeView`: the Files panel's workspace
//! tree and open file, read from the app's file engine (`crate::files`), which lists folders,
//! loads files, highlights them and finds in them. A tree or a document belongs to the session
//! whose folder it reads: the routed one, else the first open in that folder.

use std::hash::{Hash, Hasher};

use opencode_plugin_runtime::js::{HostCtx, JsError, JsResult, Val, arg_str, method};
use rune::{El, KeyEvent, Tx, col};
use rune_psychoscript::NodeArgs;

use super::super::commands::{CallerTarget, ToolScopeSnapshot, in_flight_caller_target};
pub(crate) use super::super::feature::surface_key_session;
use super::super::cx::{self, Dep};
use super::super::services::with_app;
use super::{handle_field, p, set_str_field, vmx_of};
use crate::App;

/// Built-in file plugin id and its filter editor index (`filter: ctx.CreateEditor("")` in
/// `plugins/file/init.js`).
const PLUGIN: &str = "file";
const FILTER_EDITOR: usize = 0;

fn blur_for_filter(app: &mut App) {
    app.composer.focused = false;
    super::super::blur_fields(app);
}

/// Prefills and optionally focuses the built-in `file` plugin's sidebar filter editor so Rust's
/// `open_file_picker` lands in the visible Psychoscript field (`plugins/file/panel.js`).
pub fn sync_picker_filter(app: &mut App, query: &str, focus: bool) {
    if focus {
        blur_for_filter(app);
    }
    let edit = super::super::editors::get_mut(app, PLUGIN, FILTER_EDITOR);
    edit.replace_text(query);
    edit.focused = focus;
    super::super::bump_scope(super::super::SurfaceScope::Panels);
}

/// Keeps `FilesPane.filter`, narrow browse state, and keyboard focus aligned when the built-in
/// `file` plugin opens its `file:open` launcher (`browse`).
pub fn on_open_picker(app: &mut App, sid: &str, background: bool) {
    if background {
        let pane = app.kernel.slots.get_mut(&crate::files::FILES);
        let ws = pane.sessions.entry(sid.to_owned()).or_default();
        ws.highlighted_filter_path = None;
        ws.narrow = ws.narrow.step(crate::files::narrow::NarrowFilesEvent::AllFiles);
        return;
    }
    let query = super::super::editors::text_in(app, PLUGIN, FILTER_EDITOR);
    let focused = super::super::editors::focused_in(app, PLUGIN, FILTER_EDITOR);
    if focused {
        blur_for_filter(app);
        super::super::editors::get_mut(app, PLUGIN, FILTER_EDITOR).focused = true;
    }
    crate::files::split::on_open_picker(app, sid, query, focused);
}

pub(crate) fn on_open_picker_impl(app: &mut App, sid: &str, query: String, focused: bool) {
    let pane = app.kernel.slots.get_mut(&crate::files::FILES);
    pane.filter = rune::TextEdit::new(query);
    pane.filter.focused = focused;
    let ws = pane.sessions.entry(sid.to_owned()).or_default();
    ws.highlighted_filter_path = None;
    ws.narrow = ws.narrow.step(crate::files::narrow::NarrowFilesEvent::AllFiles);
}

fn capture_tool_scope(ctx: &HostCtx<'_>) -> ToolScopeSnapshot {
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::super::commands::current_tool_scope_snapshot(ctx)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = ctx;
        ToolScopeSnapshot::default()
    }
}

fn resolve_confined_session_path(
    app: &App,
    what: &str,
    sid: &str,
    raw_path: &str,
    scope: &ToolScopeSnapshot,
) -> JsResult<(String, String, String)> {
    let effective_sid = match &scope.target {
        Some(Some(target)) => {
            let caller = scope.caller.as_ref().and_then(Option::as_deref);
            if sid != target.as_str() && Some(sid) != caller {
                return Err(JsError::runtime(format!("{what} cannot target another session inside a tool call.")));
            }
            target.as_str()
        }
        Some(None) => {
            return Err(JsError::runtime(format!("{what} cannot target another session inside a tool call.")));
        }
        None => match in_flight_caller_target(&scope.in_flight, sid) {
            CallerTarget::Unique(target) => target,
            CallerTarget::NoMatch => sid,
            CallerTarget::Conflict => {
                return Err(JsError::runtime(format!("{what} cannot target another session inside a tool call.")));
            }
        },
    };
    let dir = app.session(effective_sid).map(|i| i.directory.clone()).unwrap_or_default();
    let Some(path) = crate::tool_open::relative(raw_path, &dir) else {
        return Err(JsError::runtime(format!("{what}: path '{raw_path}' is outside the session folder")));
    };
    #[cfg(not(target_arch = "wasm32"))]
    if app.can_reveal_outside() && app.live() && !dir.is_empty() {
        let abs = opencode_kit::path::absolute(&dir, &path);
        if browser_policy::verify_within_root(&abs, &dir, false).is_none() {
            return Err(JsError::runtime(format!("{what}: path '{path}' is outside the session folder")));
        }
    }
    Ok((effective_sid.to_owned(), dir, path))
}

/// Contract-bound body of `Workspace.OpenFile(sessionId, path, options?)`.
pub(crate) fn open_file_spec(
    ctx: &mut HostCtx<'_>,
    sid: String,
    path: String,
    options: Option<opencode_plugin_spec::OpenFileOptions>,
) -> JsResult<()> {
    let o = options.unwrap_or_default();
    let caller = vmx_of(ctx).map(|v| v.half.id.to_string());
    let scope = capture_tool_scope(ctx);
    let lines = o.start_line.map(|a| {
        let a = a.max(1) as u32;
        (a, o.end_line.map_or(a, |b| (b.max(1) as u32).max(a)))
    });
    let preview = o.preview == Some(true);
    with_app("Workspace.OpenFile", |app| {
        let is_builtin = caller.as_deref().is_some_and(|id| rune::Tracked::untracked(&app.plugins).is_builtin_or_override_plugin(id));
        #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
        let (sid, dir, path) = resolve_confined_session_path(app, "Workspace.OpenFile", &sid, &path, &scope)?;
        let in_tool = scope.target.is_some() || (!is_builtin && !scope.in_flight.is_empty());
        let tool_sid = scope.target;
        let target_server = crate::servers::runtime::active(app).clone();
        let origin_token = app.server_jobs_token();
        // Any tool-scoped call (built-in `file` `open_file` included) is an agent request:
        // hidden/secret HTML entries are refused synchronously and allowed HTML previews are
        // marked `agent_driven` (`notes/review-rd281.md` PR 2 2nd read #2). Broad session folders
        // (`$HOME`) fall back to the Files source viewer instead of claiming hidden/secret.
        #[cfg(not(target_arch = "wasm32"))]
        if is_builtin && in_tool && lines.is_none() && app.opens_as_page(&path) {
            let win_rules = browser_policy::preview::root_is_windows(&dir);
            if browser_policy::preview::is_hidden_or_secret_path(&path, win_rules) {
                return Err(JsError::runtime("Hidden or secret files cannot be opened as a browser preview by an agent."));
            }
            match app.resolve_workspace_file_target(&sid, &path, true) {
                crate::browser::preview::PreviewTarget::Preview { display_url, spec } => {
                    app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                        if origin_token.upgrade().is_none() { return; }
                        let alive = crate::servers::runtime::with_resolved_server_no_snap(s, &target_server, |s| {
                            std::sync::Weak::ptr_eq(&origin_token, &s.server_jobs_token()) && s.live()
                        }).unwrap_or(false);
                        if !alive { return; }
                        let steal = crate::servers::runtime::same_peer_key(&target_server, crate::servers::runtime::active(s)) && s.is_checked_out_server_routed();
                        let prev_focused = (!steal).then(|| s.workspace_panes.browser.host.focused_tab_id()).flatten();
                        if steal { tx.instant(); }
                        let id = s.open_resolved_preview_tab_for(Some(&target_server), Some(&sid), &display_url, spec, None, steal, Some(browser_pane::TabDriver::Agent));
                        if let Some(prev) = prev_focused.filter(|prev| *prev != id) {
                            s.workspace_panes.browser.host.focus_tab(prev);
                        }
                    }));
                    return Ok(());
                }
                crate::browser::preview::PreviewTarget::Refused("browser.address.home")
                | crate::browser::preview::PreviewTarget::Refused("browser.address.broad_workspace") => {}
                crate::browser::preview::PreviewTarget::Refused(_) | crate::browser::preview::PreviewTarget::NotPreview => {
                    return Err(JsError::runtime("Hidden or secret files cannot be opened as a browser preview by an agent."));
                }
            }
        }
        app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            if origin_token.upgrade().is_none() { return; }
            let _ = crate::servers::runtime::with_resolved_server_no_snap(s, &target_server, |s| {
                if !std::sync::Weak::ptr_eq(&origin_token, &s.server_jobs_token()) { return; }
                if s.is_checked_out_server_routed() { tx.instant(); }
                let builtin_now = caller.as_deref().is_some_and(|id| s.plugins.is_builtin_or_override_plugin(id));
                if !builtin_now {
                    // Third-party plugins always open workspace files in the Files source viewer
                    // on the allowed session only — never minting an `oc-preview://` grant
                    // (`notes/review-rd281.md` PR 2 Blocker #1).
                    let allowed_sid = tool_sid.as_ref().map(|c| c.as_deref() == Some(sid.as_str()))
                        .unwrap_or_else(|| s.is_checked_out_server_routed() && s.active_session_id() == Some(sid.as_str()));
                    if allowed_sid { s.open_workspace_file_source(&sid, &path, preview, lines, false, tx); }
                    return;
                }
                if in_tool {
                    // Tool-scoped non-preview open: open strictly in Files source viewer so it can never mint a non-agent preview.
                    s.open_workspace_file_source(&sid, &path, preview, lines, false, tx);
                    return;
                }
                s.open_workspace_file_for_session(&sid, &path, preview, lines, false, tx);
                if std::path::Path::new(&path).extension().is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm")) {
                    crate::files::split::show_html_source(s, &sid, &path);
                }
            });
        }));
        Ok(())
    })
}

/// Contract-bound body of `Workspace.OpenTree(directory)`.
pub(crate) fn open_tree_spec(ctx: &mut HostCtx<'_>, directory: String) -> JsResult<Val> {
    let sid = with_app("Workspace.OpenTree", |app| {
        let sid = session_for(app, &directory).ok_or_else(|| {
            JsError::runtime(format!("Workspace.OpenTree: no session is open in {directory}"))
        })?;
        // Listed once its session's folder is known (an empty one would list the server's own).
        let session_dir = app.session(&sid).map(|i| i.directory.as_str()).filter(|d| !d.is_empty());
        let live_base = match rune::Tracked::untracked(&app.source) {
            crate::Source::Live { server, .. } => Some(server.base.as_str()),
            crate::Source::Fixture => None,
        };
        let can_ask = crate::files::split::ready_module(app)
            .is_none_or(|m| (m.files_tree_can_request)(app, &sid, live_base, session_dir));
        if can_ask && session_dir.is_some() {
            let id = sid.clone();
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                s.ensure_workspace_files(&id);
            }));
        }
        Ok(sid)
    })?;
    Ok(super::tree::make_model(ctx, super::tree::TreeKind::Workspace { sid }, Some(&directory)))
}

/// Resolves the canonical `FilesPane.sessions` owner for `Workspace.OpenDocument`: matches the
/// routed view session used by `features/files/src/ops.rs`, `visible_file_tabs`, and
/// `shell/panels.rs::on_side_tab_closing` (falling back to `panel_session_id()`), while
/// `is_closing_file_tab` maps through `panel_root(sid)` when reading `SIDE.sessions`.
fn resolve_document_session(app: &App) -> Option<&str> {
    app.active_session_id().or_else(|| app.panel_session_id())
}

/// Whether `(sid, path)` belongs to a closing file tab (already removed from `tab_state.tabs.all`
/// during `SIDE.closing`'s slide-shut animation or closed before a deferred load fired).
fn is_closing_file_tab(app: &App, sid: &str, path: &str, tab_scoped: bool) -> bool {
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let root = app.panel_root(sid);
    let tab_key = crate::files::data::file_tab_key(path);
    let in_strip = side
        .sessions
        .get(root)
        .is_some_and(|st| st.tab_state.tabs.all.iter().any(|k| k == &tab_key));
    if in_strip {
        return false;
    }
    if tab_scoped {
        return true;
    }
    matches!(
        &side.closing,
        crate::panels::closing::State::Sliding { session_id, entry, .. }
            if session_id == root
                && (entry.key == tab_key || entry.tab.file.as_deref() == Some(path))
    )
}

fn matching_session<'a>(
    app: &App,
    files: &'a crate::files::FilesPane,
    sid: &str,
) -> Option<&'a crate::files::SessionFiles> {
    let server_base = app.live_server_ref().map(|s| s.base.as_str());
    let dir = app.session_untracked(sid).map(|i| i.directory.as_str());
    files
        .sessions
        .get(sid)
        .filter(|ws| crate::files::ops::script_binding_matches(ws, server_base, dir))
}

/// Queues `ensure_file_loaded` (and clears `script_loaded`) only when `ui.codeView` mounts an
/// open, non-closing document, re-verifying inside `app.later` before loading.
fn queue_doc_load_if_needed(
    app: &App,
    files: &crate::files::FilesPane,
    ws: Option<&crate::files::SessionFiles>,
    sid: &str,
    path: &str,
    tab_scoped: bool,
) {
    if path.is_empty() || app.live_server_ref().is_some_and(|s| s.base.trim_end_matches('/').is_empty()) {
        return;
    }
    // Hidden tabs evicted under `HIDDEN_DOC_BUDGET` reload via `touch_or_restore_doc`
    // when revealed; skip queueing here so evicted reads don't loop.
    let evicted = ws.is_some_and(|w| w.doc_evicted(path));
    let script_loaded = ws.is_some_and(|w| w.is_script_loaded(path));
    let doc = ws.and_then(|w| w.docs.get(path));
    let known = crate::files::data::read_directory(app, sid, path).is_some();
    let waiting = known
        && doc.is_some_and(|d| d.content().is_loading())
        && !files.reads.running(sid, path)
        && !files.video_loading(sid, path);
    let has_loading_placeholder = !known
        && ws.is_none()
        && files.sessions.get(sid).is_some_and(|w| w.docs.get(path).is_some_and(|d| d.content().is_loading()));
    let need_load = !evicted
        && ((doc.is_none() && !has_loading_placeholder) || waiting || (known && files.reads.stale(sid, path)));
    if !(script_loaded || need_load) {
        return;
    }
    let (id, at) = (sid.to_owned(), path.to_owned());
    let expected_base = app.live_server_ref().map(|s| s.base.clone());
    let expected_key = expected_base.is_some().then(|| app.checkout.active_untracked().clone());
    app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
        let cur_base = s.live_server_ref().map(|srv| srv.base.as_str());
        if cur_base != expected_base.as_deref()
            || expected_key.as_ref().is_some_and(|k| !crate::servers::runtime::same_peer_key(k, s.checkout.active_untracked()))
            || is_closing_file_tab(s, &id, &at, tab_scoped)
        {
            return;
        }
        tx.instant();
        let dir = s.session_untracked(&id).map(|i| i.directory.as_str());
        if s.kernel
            .slots
            .untracked(&crate::files::FILES)
            .sessions
            .get(&id)
            .is_some_and(|ws| crate::files::ops::script_binding_matches(ws, cur_base, dir) && ws.is_script_loaded(&at))
            && let Some(ws) = s.kernel.slots.get_mut(&crate::files::FILES).sessions.get_mut(&id)
        {
            ws.clear_script_loaded(&at);
        }
        if need_load {
            s.ensure_file_loaded(&id, &at);
        }
    }));
}

fn tree_live_target<'a>(app: &'a App, sid: &str) -> (bool, Option<&'a str>, Option<&'a str>, bool) {
    let (live, base) = match rune::Tracked::untracked(&app.source) {
        crate::Source::Live { server, .. } => (true, Some(server.base.as_str()).filter(|b| !b.trim_end_matches('/').is_empty())),
        crate::Source::Fixture => (false, None),
    };
    let dir = app.session_untracked(sid).map(|i| i.directory.as_str()).filter(|d| !d.is_empty());
    let fixture = !live && !rune::Tracked::untracked(&app.fixture_run.fixture).is_null();
    (live, base, dir, fixture)
}

fn tree_needs_load(app: &App, sid: &str, live: Option<(&str, &str)>, fixture: bool) -> bool {
    (live.is_some() || fixture) && app.kernel.slots.try_untracked(&crate::files::FILES).is_some_and(|f| {
        f.sessions.get(sid).is_none_or(|ws| ws.tree_load.is_idle() || live.is_some_and(|(b, d)| !ws.matches_live_dir(b, d)))
    })
}

/// Queues `ensure_workspace_files` when a rendered `ui.fileTree` is `Idle` or bound to a stale dir.
pub(super) fn queue_tree_load_if_needed(app: &App, sid: &str) {
    if sid.is_empty() { return; }
    let (is_live, base, dir, fixture) = tree_live_target(app, sid);
    if !tree_needs_load(app, sid, base.zip(dir), fixture) { return; }
    let (id, expected_base) = (sid.to_owned(), base.map(str::to_owned));
    let expected_key = is_live.then(|| app.checkout.active_untracked().clone());
    app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
        let (cur_live, cur_base, cur_dir, cur_fixture) = tree_live_target(s, &id);
        if cur_live != is_live || cur_base != expected_base.as_deref()
            || expected_key.as_ref().is_some_and(|k| !crate::servers::runtime::same_peer_key(k, s.checkout.active_untracked()))
            || !tree_needs_load(s, &id, cur_base.zip(cur_dir), cur_fixture)
        { return; }
        let snap = |a: &App| a.kernel.slots.try_untracked(&crate::files::FILES).and_then(|f| f.sessions.get(&id)).map(|w| (w.tree_load, w.tree_rev));
        let before = snap(s);
        s.ensure_workspace_files(&id);
        if snap(s) != before { tx.instant(); }
    }));
}

/// Contract-bound body of `Workspace.OpenDocument(path)`: constructs a lazy `CodeDocument`
/// handle without eagerly queueing `ensure_file_loaded`, so `panel.tabs`'s `.Missing()` stays a
/// pure O(1) read and hidden background tabs never eager-load on startup.
pub(crate) fn open_document_spec(ctx: &mut HostCtx<'_>, path: String) -> JsResult<Val> {
    let caller = vmx_of(ctx).map(|v| v.half.id.to_string());
    let (sid, path, tab_scoped) = with_app("Workspace.OpenDocument", |app| {
        let sid = resolve_document_session(app)
            .ok_or_else(|| JsError::runtime("Workspace.OpenDocument: no session is open"))?
            .to_owned();
        // The path the file's tab carries (`plugins/file/panel.js` `panel.path`): a file
        // outside the folder keeps the `/` its absolute path starts at, and a skill's virtual
        // file its `skill://<id>/<file>` whole.
        let path = crate::files::data::document_path(&path);
        let tab_scoped = caller.as_deref() == Some(PLUGIN) && rune::Tracked::untracked(&app.plugins).is_builtin_or_override_plugin(PLUGIN);
        Ok((sid, path, tab_scoped))
    })?;
    Ok(document(ctx, &sid, &path, tab_scoped))
}

/// Attaches the internal `Workspace.OpenFileSource` helper (`OpenTree`, `OpenDocument`, and
/// `OpenFile` are contract-bound in `services::workspace`).
pub fn build(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    method(ctx, obj, "OpenFileSource", |ctx, args| {
        let sid = arg_str(ctx, args, 0)?;
        let path = arg_str(ctx, args, 1)?;
        let caller_vmx = vmx_of(ctx);
        super::super::services::require_active_server(
            caller_vmx.as_ref().and_then(|v| v.half.server.as_deref()),
            "Workspace.OpenFileSource",
        )?;
        let caller = caller_vmx.map(|v| v.half.id.to_string());
        let scope = capture_tool_scope(ctx);
        with_app("Workspace.OpenFileSource", |app| {
            let (sid, _, path) = resolve_confined_session_path(app, "Workspace.OpenFileSource", &sid, &path, &scope)?;
            let tool_sid = scope.target;
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                let is_builtin = caller.as_deref().is_some_and(|id| s.plugins.is_builtin_or_override_plugin(id));
                if !is_builtin && tool_sid.is_none() && s.active_session_id() != Some(sid.as_str()) {
                    return;
                }
                tx.instant();
                s.open_workspace_file_source(&sid, &path, false, None, true, tx);
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });
    Ok(())
}

fn session_doc<'a>(app: &'a App, sid: &str, path: &str) -> Option<&'a opencode_code_view::CodeDocState> {
    matching_session(app, app.kernel.slots.get(&crate::files::FILES), sid).and_then(|w| w.docs.get(path))
}

fn read_doc<R>(
    sid: &str,
    path: &str,
    what: &str,
    f: impl FnOnce(&App, &str, &str) -> R,
) -> JsResult<R> {
    cx::read(Dep::FilesDoc(sid.to_owned(), path.to_owned()));
    with_app(what, |app| Ok(f(app, sid, path)))
}

/// Builds a `CodeDocument` handle object for `(sid, path)`.
fn document(ctx: &mut HostCtx<'_>, sid: &str, path: &str, tab_scoped: bool) -> Val {
    let obj = ctx.new_object(if tab_scoped { 8 } else { 7 });
    set_str_field(ctx, obj, "Path", path);
    set_str_field(ctx, obj, "sessionId", sid);
    if tab_scoped {
        set_str_field(ctx, obj, "tabScoped", "1");
    }

    let (s_ver, p_ver) = (sid.to_owned(), path.to_owned());
    method(ctx, obj, "Version", move |_, _| {
        let v = read_doc(&s_ver, &p_ver, "CodeDocument.Version", |app, sid, path| {
            (doc_version(app, sid, path) >> 11) as f64
        })?;
        Ok(Val::num(v))
    });

    let (s_miss, p_miss) = (sid.to_owned(), path.to_owned());
    method(ctx, obj, "Missing", move |_, _| {
        cx::read(Dep::FilesMissing(s_miss.clone(), p_miss.clone()));
        let missing = with_app("CodeDocument.Missing", |app| {
            Ok(crate::files::split::ready_module(app).is_some_and(|m| (m.files_doc_missing)(app, &s_miss, &p_miss)))
        })?;
        Ok(Val::bool(missing))
    });

    let (s_bin, p_bin) = (sid.to_owned(), path.to_owned());
    method(ctx, obj, "Binary", move |_, _| {
        let binary = read_doc(&s_bin, &p_bin, "CodeDocument.Binary", |app, sid, path| {
            crate::files::split::ready_module(app).is_some_and(|m| (m.files_doc_binary)(app, sid, path))
        })?;
        Ok(Val::bool(binary))
    });

    let (s_rel, p_rel) = (sid.to_owned(), path.to_owned());
    method(ctx, obj, "Reload", move |_, _| {
        let (sid, path) = (s_rel.clone(), p_rel.clone());
        with_app("CodeDocument.Reload", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                crate::files::split::reload_file(s, &sid, &path);
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });

    method(ctx, obj, "Close", |_, _| Ok(Val::UNDEFINED));
    obj
}

/// The session a tree of `directory` reads: the routed one when it's there (or no folder is
/// given), else the first session open in it.
fn session_for(app: &App, directory: &str) -> Option<String> {
    let same = |d: &str| opencode_kit::path::same_directory(d, directory);
    let page = app.active_session_id();
    let routed = page.and_then(|id| app.session(id));
    if let Some(s) = routed.filter(|s| directory.is_empty() || same(s.directory.as_str())) {
        return Some(s.id.to_string());
    }
    // The page's session before the server has listed it (a launch on a subagent's page, a slow or
    // absent server): its panel is drawn with no folder yet, or from its restored tab's folder.
    if directory.is_empty() {
        return page.map(str::to_owned);
    }
    let active = crate::servers::runtime::active(app);
    page.filter(|_| routed.is_none())
        .filter(|&id| app.tabs.iter().any(|t| !t.is_draft() && t.id.as_str() == id && (!app.live() || crate::servers::runtime::same_peer_key(&t.server, active)) && same(&t.directory)))
        .map(str::to_owned)
        .or_else(|| {
            app.tabs.iter().filter_map(|t| app.session(&t.id)).find(|s| same(s.directory.as_str()))
                .or_else(|| app.sessions.iter().find(|s| same(s.directory.as_str())))
                .map(|s| s.id.to_string())
        })
}

/// Streams `StageZoom`'s `Debug` output directly into `h` without heap allocation (its `zoom`,
/// `pan`, `gesture`, and `geom` fields are private inside `rune_kit`).
fn hash_stage_zoom(zoom: &rune_kit::StageZoom, h: &mut impl Hasher) {
    use std::fmt::Write as _;
    struct HashFmt<'a, H>(&'a mut H);
    impl<H: Hasher> std::fmt::Write for HashFmt<'_, H> {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }
    let ok = write!(HashFmt(h), "{zoom:?}").is_ok();
    h.write_u8(if ok { 0xff } else { 0xfe });
}

fn hash_tree_header(w: &crate::files::SessionFiles, h: &mut impl Hasher) {
    (
        w.tree_load.is_ready(),
        w.tree_load.is_failed(),
        w.tree_rev,
        w.tree.visible_len(),
        w.known_files.len(),
        w.known_dirs.len(),
        w.expanded_dirs.len(),
        &w.search,
        &w.highlighted_filter_path,
    )
        .hash(h);
}

fn hash_doc_state(
    w: &crate::files::SessionFiles,
    path: &str,
    d: &opencode_code_view::CodeDocState,
    h: &mut impl Hasher,
) {
    (
        d.rev,
        d.content(),
        d.wrap(),
        d.line_count(),
        d.find_open(),
        d.match_count(),
        d.active_match_index(),
        d.text().len(),
        (rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation()),
    )
        .hash(h);
    (&d.find_input.text, d.find_input.focused).hash(h);
    if d.find_open() {
        w.file_matches(path, d).hash(h);
    }
}

fn hash_image_state(img: &crate::files::image::FileImage, h: &mut impl Hasher) {
    let shown = img.shown();
    (shown.id(), shown.is_ready(), shown.size(), img.shows()).hash(h);
    hash_stage_zoom(&img.zoom, h);
}

fn hash_pdf_state(app: &App, session: &str, path: &str, pdf: &opencode_feature_files::pdf::FilePdf, h: &mut impl Hasher) {
    (pdf.size, pdf.bytes.is_some(), crate::surfaces::files::pdf::doc_version_stamp(app, session, path)).hash(h);
}

fn hash_path_map<V>(
    map: &std::collections::HashMap<String, V>,
    mut f: impl FnMut(&str, &V, &mut std::hash::DefaultHasher),
    h: &mut impl Hasher,
) {
    let mut acc = super::UnorderedHash::default();
    for (path, val) in map {
        let mut eh = std::hash::DefaultHasher::new();
        path.hash(&mut eh);
        f(path, val, &mut eh);
        acc.insert_hash(eh.finish());
    }
    acc.finish_into(h);
}

/// The single file path the narrow Files view currently displays for `session`
/// (`features/files/src/narrow.rs`), or `None` while browsing the tree or with no open file tab.
fn narrow_active_path(app: &App, files: &crate::files::FilesPane, session: &str) -> Option<String> {
    fn file_id(k: &str) -> Option<&str> {
        k.strip_prefix("file:").filter(|id| *id != crate::files::data::OPEN_TAB_ID)
    }
    if files
        .sessions
        .get(session)
        .is_some_and(|w| w.narrow == crate::files::narrow::NarrowFiles::Browse)
    {
        return None;
    }
    let side = app.kernel.slots.get(&crate::panels::SIDE);
    let tabs = &side.sessions.get(app.panel_root(session))?.tab_state.tabs;
    let selected = tabs
        .active
        .as_deref()
        .and_then(file_id)
        .filter(|act| tabs.all.iter().any(|k| file_id(k) == Some(*act)))
        .or_else(|| tabs.all.iter().find_map(|k| file_id(k)))?;
    crate::files::data::file_tab_path(selected)
}

/// The version of what `Dep::Files(session)` reads: the tree, the finds and every open file's
/// state, with where its code is scrolled (a scroll asks for the rows it brings into view).
pub(crate) fn show_html_source_impl(s: &mut App, sid: &str, path: &str) {
    if let Some(ws) = s.kernel.slots.get_mut(&crate::files::FILES).sessions.get_mut(sid) {
        ws.md.entry(path.to_owned()).or_default().mode.step(crate::files::markdown::PreviewModeEvent::ShowSource);
    }
}
pub(crate) fn tree_can_request_impl(app: &App, sid: &str, live_base: Option<&str>, session_dir: Option<&str>) -> bool {
    let now = rune::time::Instant::now();
    app.kernel.slots.get(&crate::files::FILES).sessions.get(sid).is_none_or(|w| {
        w.tree_load.can_request_live(now) || live_base.zip(session_dir).is_some_and(|(b, d)| !w.matches_live_dir(b, d))
    })
}
pub(crate) fn doc_missing_impl(app: &App, sid: &str, path: &str) -> bool {
    session_doc(app, sid, path).is_some_and(|d| d.content().is_missing())
}
pub(crate) fn doc_binary_impl(app: &App, sid: &str, path: &str) -> bool {
    session_doc(app, sid, path).is_some_and(|d| d.content().is_binary())
}
pub(crate) fn reload_file_impl(s: &mut App, sid: &str, path: &str) {
    if session_doc(s, sid, path).is_some() { crate::files::watch::reload(s, sid, path); } else { s.ensure_file_loaded(sid, path); }
}

pub fn version(app: &App, session: &str) -> u64 {
    crate::files::split::ready_module(app).map_or_else(|| crate::files::split::split_version(app), |m| (m.files_version)(app, session))
}
pub(crate) fn version_impl(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let files = app.kernel.slots.get(&crate::files::FILES);
    files.filter.hash(&mut h);
    if let Some(w) = files.sessions.get(session) {
        hash_tree_header(w, &mut h);
        hash_path_map(&w.docs, |path, d, eh| {
            hash_doc_state(w, path, d, eh);
            crate::files::markdown::doc_math_version(w, session, path, d).hash(eh);
            w.preview_cache_state(path).hash(eh);
            w.md.get(path).map(|v| (v.mode, v.matches.len(), v.active)).hash(eh);
            w.code_paths.get(path).map(|c| c.rev).hash(eh);
        }, &mut h);
        hash_path_map(&w.images, |_, img, eh| hash_image_state(img, eh), &mut h);
        hash_path_map(&w.videos, |path, v, eh| { v.version_hash(eh); files.is_fullscreen_video_path(session, path).hash(eh); }, &mut h);
        hash_path_map(&w.pdfs, |path, pdf, eh| hash_pdf_state(app, session, path, pdf, eh), &mut h);
        files.stage_size.get().map(f32::to_bits).hash(&mut h);
    }
    crate::surfaces::files::code_pose_stamp(app, session).hash(&mut h);
    let active_comments = narrow_active_path(app, files, session).map(|path| {
        let server = app.comment_server_for_session(session);
        let ver = app.kernel.slots.get(&crate::line_comments::LINE_COMMENTS).file_version_matching(
            &server, session, crate::line_comments::Surface::Files, &path, crate::servers::runtime::same_peer_key,
        );
        (path, server, ver)
    });
    active_comments.hash(&mut h);
    h.finish()
}

pub fn missing_version(app: &App, session: &str, path: &str) -> Option<(bool, bool)> {
    crate::files::split::ready_module(app).and_then(|m| (m.files_missing_version)(app, session, path))
}
pub(crate) fn missing_version_impl(app: &App, session: &str, path: &str) -> Option<(bool, bool)> {
    let w = matching_session(app, app.kernel.slots.get(&crate::files::FILES), session)?;
    if let Some(d) = w.docs.get(path) { Some((!d.content().is_loading(), d.content().is_missing())) }
    else if w.doc_evicted(path) { Some((true, false)) } else { None }
}

pub fn tree_version(app: &App, session: &str) -> u64 {
    crate::files::split::ready_module(app).map_or_else(|| crate::files::split::split_version(app), |m| (m.files_tree_version)(app, session))
}
pub(crate) fn tree_version_impl(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    if let Some(w) = app.kernel.slots.get(&crate::files::FILES).sessions.get(session) {
        hash_tree_header(w, &mut h);
        let mut expanded = super::UnorderedHash::default();
        for dir in &w.expanded_dirs {
            let mut dh = std::hash::DefaultHasher::new();
            dir.hash(&mut dh);
            expanded.insert_hash(dh.finish());
        }
        expanded.finish_into(&mut h);
    }
    crate::files::view::tree_width_bits("files-tree", session).hash(&mut h);
    h.finish()
}

pub fn doc_version(app: &App, session: &str, path: &str) -> u64 {
    crate::files::split::ready_module(app).map_or_else(|| crate::files::split::split_version(app), |m| (m.files_doc_version)(app, session, path))
}
pub(crate) fn doc_version_impl(app: &App, session: &str, path: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let plugins = rune::Tracked::untracked(&app.plugins);
    (opencode_ui::style::a11y_active(), plugins.plugin_available(crate::surfaces::browser::PLUGIN)).hash(&mut h);
    let files = app.kernel.slots.get(&crate::files::FILES);
    files.read_width.hash(&mut h);
    if let Some(w) = matching_session(app, files, session) {
        if let Some(d) = w.docs.get(path) {
            hash_doc_state(w, path, d, &mut h);
            crate::files::markdown::doc_math_version(w, session, path, d).hash(&mut h);
        }
        (w.doc_evicted(path), w.preview_cache_state(path), crate::surfaces::files::html_pose_doc_stamp(app, session, path)).hash(&mut h);
        w.md.get(path).map(|v| (v.mode, v.matches.len(), v.active)).hash(&mut h);
        w.code_paths.get(path).map(|c| c.rev).hash(&mut h);
        if let Some(img) = w.images.get(path) { hash_image_state(img, &mut h); }
        if let Some(v) = w.videos.get(path) {
            v.version_hash(&mut h);
            files.is_fullscreen_video_path(session, path).hash(&mut h);
            plugins.dialog_open().hash(&mut h);
        }
        if let Some(pdf) = w.pdfs.get(path) { hash_pdf_state(app, session, path, pdf, &mut h); }
        crate::surfaces::files::html_preview::doc_version_stamp(app, session, path).hash(&mut h);
        if w.images.contains_key(path) || w.videos.contains_key(path) || w.pdfs.contains_key(path) {
            files.stage_size.get().map(f32::to_bits).hash(&mut h);
        }
    }
    let server = app.comment_server_for_session(session);
    server.hash(&mut h);
    app.kernel.slots.get(&crate::line_comments::LINE_COMMENTS).file_version_matching(
        &server, session, crate::line_comments::Surface::Files, path, crate::servers::runtime::same_peer_key,
    ).hash(&mut h);
    h.finish()
}

pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    cx::with_app(|app| {
        let pal = p(a);
        let sid = handle_field(a, "doc", "sessionId").ok_or("ui.codeView needs a document from Workspace.OpenDocument")?;
        let path = handle_field(a, "doc", "Path").unwrap_or_default();
        let tab_scoped = handle_field(a, "doc", "tabScoped").is_some();
        cx::read(Dep::FilesDoc(sid.clone(), path.clone()));
        let key = format!("file-doc-{sid}-{path}");
        if is_closing_file_tab(app, &sid, &path, tab_scoped) && crate::files::split::ready_module(app).is_none() {
            return Ok(col().key(key).w_full().grow(1.0).min_h(0.0).fill(pal.bg_base));
        }
        crate::files::split::request_load_from_render(app, false);
        Ok(crate::files::split::render_lazy(app, &pal, &key, "Files", false, |m| {
            (m.files_view)(app, &pal, &sid, &path, tab_scoped)
        }))
    })
    .ok_or_else(|| "ui.codeView draws only in a render".to_owned())?
}

pub(crate) fn view_impl(app: &App, pal: &crate::palette::Pal, sid: &str, path: &str, tab_scoped: bool) -> El {
    let closing = is_closing_file_tab(app, sid, path, tab_scoped);
    let files = app.kernel.slots.get(&crate::files::FILES);
    let ws_opt = matching_session(app, files, sid);
    if !closing {
        queue_doc_load_if_needed(app, files, ws_opt, sid, path, tab_scoped);
    } else if ws_opt.is_none_or(|w| !w.docs.contains_key(path) && !w.images.contains_key(path) && !w.videos.contains_key(path) && !w.pdfs.contains_key(path)) {
        return col().key(format!("file-doc-{sid}-{path}")).w_full().grow(1.0).min_h(0.0).fill(pal.bg_base);
    }
    let ws = ws_opt.unwrap_or_else(|| files.empty_session());
    let server = app.comment_server_for_session(sid);
    let notes: std::rc::Rc<dyn crate::code_view::notes::LineNotes<App>> =
        crate::line_comments::host::Notes::new(server, sid, crate::line_comments::Surface::Files);
    col().key(format!("file-doc-{sid}-{path}")).w_full().grow(1.0).min_h(0.0).child(
        crate::files::viewer::code_area(app, pal, sid, ws, path, true, Some(notes)),
    )
}

pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    crate::files::split::ready_module(app).is_some_and(|m| (m.poll_files)(app, tx))
}
pub(crate) fn poll_impl(app: &mut App, tx: &mut Tx) -> bool {
    let mut changed = crate::files::poll_files(app, tx)
        | crate::surfaces::files::pdf::poll(app, tx)
        | crate::surfaces::files::html_preview::poll(app, tx);
    if opencode_code_view::any_pending_docs() { changed |= poll_custom_diff_highlights(app, tx); }
    changed
}
fn poll_custom_diff_highlights(app: &mut App, tx: &mut Tx) -> bool {
    let has_pending = app.kernel.slots.try_untracked(&super::custom_diff::CUSTOM_DIFFS)
        .is_some_and(|st| st.entries.values().any(|e| e.diffs.has_pending_highlights()));
    if !has_pending { return false; }
    let mut updated = false;
    for entry in app.kernel.slots.get_mut(&super::custom_diff::CUSTOM_DIFFS).entries.values_mut() {
        if entry.diffs.poll_highlights() { entry.stamp = entry.stamp.wrapping_add(1); updated = true; }
    }
    if updated { tx.instant(); }
    updated
}
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    crate::files::split::ready_module(app).is_some_and(|m| (m.key_files)(app, ev, tx))
}
