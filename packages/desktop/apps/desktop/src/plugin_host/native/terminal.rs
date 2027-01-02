//! `Terminal`, `ui.terminalSurface` and `ui.terminalTabLabel`: a session's terminals as the
//! app's terminal engine (`crate::terminal`) runs them, which starts and streams their shells,
//! parses and draws their screens and takes their keys and IME. The terminal plugin lists them
//! as tabs and says what each is called; the engine does the rest.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use opencode_plugin_runtime::bindings::{Encoded, HostHandle, TypedCompleter, services::terminal as binding};
use opencode_plugin_runtime::js::{HostCtx, JsError, JsObj, JsResult, Session, Val, arg_str, method};
use opencode_plugin_spec as spec;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Ime, KeyEvent, Tx};
use rune_psychoscript::NodeArgs;

use super::super::cx::{self, Dep};
use super::super::services::{spec_half, with_app};
use super::super::vm::Vmx;
use super::{handle_field, p, set_str_field};
use crate::App;

struct TerminalServiceHost {
    /// The opening VM's view of its half: the stream registry and the signal factory live there.
    #[cfg(not(target_arch = "wasm32"))]
    vmx: Rc<Vmx>,
}

impl binding::Service for TerminalServiceHost {
    fn create(
        &self,
        ctx: &mut HostCtx<'_>,
        spec: spec::TerminalSpec,
    ) -> JsResult<HostHandle<spec::PtySession>> {
        // A terminal of the routed session, on its server, running the spec's program in its folder;
        // its tab joins the session's others.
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
            let origin = crate::surfaces::split::ActionOrigin::capture_for_session(app, Some(&sid));
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if origin.matches_target_session(s, &owner) { tx.instant(); s.adopt_terminal(&owner, info); }
            }));
            Ok((sid, id))
        })?;
        Ok(HostHandle::new(session(ctx, &sid, &id)))
    }

    fn attach(
        &self,
        ctx: &mut HostCtx<'_>,
        id: String,
    ) -> JsResult<Option<HostHandle<spec::PtySession>>> {
        let Some(sid) = with_app("Terminal.Attach", |app| {
            Ok(app.active_session_id().map(str::to_owned))
        })?
        else {
            return Ok(None);
        };
        Ok(Some(HostHandle::new(session(ctx, &sid, &id))))
    }

    fn list(
        &self,
        _ctx: &mut HostCtx<'_>,
        session_id: String,
        open: Option<Vec<String>>,
    ) -> JsResult<Encoded<Vec<spec::TerminalInfo>>> {
        let open = open.unwrap_or_default();
        cx::read(Dep::Terminals(session_id.clone()));
        let rows: Vec<spec::TerminalInfo> = with_app("Terminal.List", |app| {
            if let Some(m) = crate::terminal::split::ready_module(app) {
                return Ok((m.list_terminals)(app, &session_id, &open));
            }
            Ok(open
                .iter()
                .map(|id| spec::TerminalInfo { id: id.clone(), title: String::new(), number: 0, hidden: true })
                .collect())
        })?;
        Ok(Encoded::Value(rows))
    }

    fn available(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        Ok(!crate::flag("--read-only"))
    }

    fn new(&self, _ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<()> {
        // The terminal's pane opens on SIDE_SPRING; `show_pane_tab` lands a tab switch at once.
        with_app("Terminal.New", |app| {
            let origin = crate::surfaces::split::ActionOrigin::capture_for_session(app, session_id.as_deref());
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if origin.matches_foreground(s) && session_id.as_deref().is_none_or(|id| s.active_session_id() == Some(id)) {
                    crate::terminal::split::create_tab_with_origin(s, None, origin, tx);
                }
            }));
            Ok(())
        })
    }

    fn toggle(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        with_app("Terminal.Toggle", |app| {
            let origin = crate::surfaces::split::ActionOrigin::capture(app);
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if origin.matches_foreground(s) {
                    crate::terminal::split::toggle_with_origin(s, origin, tx);
                }
            }));
            Ok(())
        })
    }

    fn select(&self, _ctx: &mut HostCtx<'_>, session_id: String, id: String, focus: bool) -> JsResult<()> {
        with_app("Terminal.Select", |app| {
            let origin = crate::surfaces::split::ActionOrigin::capture_for_session(app, Some(&session_id));
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                if origin.matches_target_session(s, &session_id) {
                    crate::terminal::split::select_session_with_origin(s, &session_id, &id, focus, origin);
                }
            }));
            Ok(())
        })
    }

    fn open_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        session_id: String,
        new_terminal: Option<bool>,
        done: TypedCompleter<spec::TerminalOpened>,
    ) -> JsResult<()> {
        with_app("Terminal.OpenAsync", |app| {
            let origin = crate::surfaces::split::ActionOrigin::capture_for_session(app, Some(&session_id));
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !origin.matches_target_session(s, &session_id) {
                    done.reject("Terminal request cancelled: session or server changed");
                    return;
                }
                tx.instant();
                crate::terminal::split::open_async_with_origin(
                    s,
                    session_id,
                    new_terminal.unwrap_or(false),
                    origin,
                    tx,
                    Box::new(move |res| match res {
                        Ok((id, placement)) => done.resolve(spec::TerminalOpened { id, placement }),
                        Err(err) => done.reject(err),
                    }),
                );
            }));
            Ok(())
        })
    }

    fn open_stream(
        &self,
        ctx: &mut HostCtx<'_>,
        spec: spec::TerminalStreamSpec,
    ) -> JsResult<HostHandle<spec::TerminalStream>> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (ctx, spec);
            Err(JsError::runtime(
                "Terminal.OpenStream needs the desktop: streams run where the app draws terminals natively",
            ))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            super::terminal_streams::open_stream(&self.vmx, ctx, spec)
        }
    }
}

/// The `Terminal` service.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(TerminalServiceHost {
            #[cfg(not(target_arch = "wasm32"))]
            vmx: vmx.clone(),
        }),
    )
}

const MAX_CACHED_PTYS: usize = 64;
const MAX_KEY_BYTES: usize = 256;
const MAX_CACHED_BYTES: usize = 16 * 1024;

/// Total live retained bytes across all per-VM [`PtyHandles`] caches.
static PTY_HANDLES_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Owned composite key for [`PtyHandles`] (`(sid, id)`), sharing the handle's `Arc<str>` IDs and
/// enabling zero-allocation borrowed lookup via `&(sid, id)`.
#[derive(Clone, PartialEq, Eq)]
struct PtyKey {
    sid: Arc<str>,
    id: Arc<str>,
}

trait PtyKeyRef {
    fn parts(&self) -> (&str, &str);
}

impl PtyKeyRef for PtyKey {
    fn parts(&self) -> (&str, &str) {
        (&self.sid, &self.id)
    }
}

impl PtyKeyRef for (&str, &str) {
    fn parts(&self) -> (&str, &str) {
        (self.0, self.1)
    }
}

impl<'a> Borrow<dyn PtyKeyRef + 'a> for PtyKey {
    fn borrow(&self) -> &(dyn PtyKeyRef + 'a) {
        self
    }
}

impl PartialEq for dyn PtyKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn PtyKeyRef + '_ {}

impl Hash for dyn PtyKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl Hash for PtyKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

/// Logical retained bytes for one cached `(PtyKey, JsObj)` slot plus its `sid` and `id` string
/// bytes (including 1 SwissTable control byte; excludes `HashMap` bucket slack and `ArcInner`
/// headers). Always `>= 1`, so `PTY_HANDLES_BYTES == 0` iff every VM cache is empty.
#[inline]
const fn entry_bytes(sid_len: usize, id_len: usize) -> usize {
    std::mem::size_of::<(PtyKey, JsObj)>()
        .saturating_add(1)
        .saturating_add(sid_len)
        .saturating_add(id_len)
}

/// Per-VM cache of frozen `PtySession` handles keyed by server/plugin-supplied `(sid, id)` using
/// SipHash (`std::collections::HashMap`), bounded by [`MAX_CACHED_PTYS`], [`MAX_KEY_BYTES`], and
/// [`MAX_CACHED_BYTES`]. Every method reads live `App` state on invocation, and pinned roots drop
/// on close, eviction, idle trim, or VM teardown.
#[derive(Default)]
struct PtyHandles {
    map: HashMap<PtyKey, JsObj>,
    bytes: usize,
}

impl PtyHandles {
    fn sub_bytes(&mut self, n: usize) {
        let delta = self.bytes.min(n);
        self.bytes -= delta;
        if delta > 0 {
            PTY_HANDLES_BYTES.fetch_sub(delta, Ordering::Relaxed);
        }
    }

    fn shrink_slack(&mut self) {
        if self.map.is_empty() {
            if self.map.capacity() > 0 {
                self.map.shrink_to_fit();
            }
        } else if self.map.capacity() > self.map.len().saturating_mul(2).max(16) {
            self.map.shrink_to(self.map.len().max(16));
        }
    }

    fn retain_running(&mut self, app: &App, is_running: fn(&App, &str, &str) -> bool) {
        let mut removed = 0usize;
        self.map.retain(|k, _| {
            if is_running(app, &k.sid, &k.id) {
                true
            } else {
                removed = removed.saturating_add(entry_bytes(k.sid.len(), k.id.len()));
                false
            }
        });
        if removed > 0 {
            self.sub_bytes(removed);
        }
    }

    fn remove(&mut self, lookup: &(dyn PtyKeyRef + '_)) {
        if let Some((old, _)) = self.map.remove_entry(lookup) {
            self.sub_bytes(entry_bytes(old.sid.len(), old.id.len()));
            self.shrink_slack();
        }
    }

    fn clear(&mut self) {
        if self.map.is_empty() {
            return;
        }
        self.map.clear();
        let all = self.bytes;
        self.sub_bytes(all);
        self.shrink_slack();
    }

    fn insert(&mut self, key: PtyKey, pin: JsObj) {
        let added = entry_bytes(key.sid.len(), key.id.len());
        if added > MAX_CACHED_BYTES {
            return;
        }
        if !self.map.contains_key(&key)
            && (self.map.len() >= MAX_CACHED_PTYS
                || self.bytes.saturating_add(added) > MAX_CACHED_BYTES)
        {
            cx::with_app(|app| {
                if let Some(m) = crate::terminal::split::ready_module(app) {
                    self.retain_running(app, m.terminal_running);
                }
            });
            while self.map.len() >= MAX_CACHED_PTYS
                || self.bytes.saturating_add(added) > MAX_CACHED_BYTES
            {
                let Some(evict) = self.map.keys().next().cloned() else {
                    break;
                };
                if self.map.remove(&evict).is_some() {
                    self.sub_bytes(entry_bytes(evict.sid.len(), evict.id.len()));
                }
            }
            self.shrink_slack();
        }
        if self.map.insert(key, pin).is_none() {
            self.bytes += added;
            PTY_HANDLES_BYTES.fetch_add(added, Ordering::Relaxed);
        }
    }
}

impl Drop for PtyHandles {
    fn drop(&mut self) {
        let all = self.bytes;
        self.sub_bytes(all);
    }
}

/// Whether any plugin VM currently caches at least one `PtySession` handle.
#[inline]
pub(crate) fn has_cached_handles() -> bool {
    PTY_HANDLES_BYTES.load(Ordering::Relaxed) != 0
}

/// Trims stale `PtySession` handles from `session`'s per-VM cache without entering JS.
///
/// For a window VM (`Some(app)`), retains only handles whose terminal is currently running (and
/// clears on `full_rest` when the split terminal chunk is unloaded). For a shared app-half VM
/// (`None`), clears all cached handles because terminals may belong to another window.
pub(crate) fn trim_session(session: &Session, app: Option<&App>, full_rest: bool) {
    session.with_user_data_mut::<PtyHandles, _>(|c| match app {
        Some(app) => {
            if let Some(m) = crate::terminal::split::ready_module(app) {
                c.retain_running(app, m.terminal_running);
                c.shrink_slack();
            } else if full_rest {
                c.clear();
            }
        }
        None => c.clear(),
    });
}

/// Approximate process-wide heap bytes retained across all per-VM `PtySession` handle caches
/// (sum of `size_of::<(PtyKey, JsObj)>() + 1 + sid.len() + id.len()`; disjoint from
/// `app.plugins.vm_*`, `app.plugins.host_tables`, off-allocator rows, and `memory.residency`).
#[cfg(feature = "perf-monitor")]
#[inline]
pub(crate) fn estimated_bytes() -> usize {
    PTY_HANDLES_BYTES.load(Ordering::Relaxed)
}

/// Returns a frozen `PtySession` for terminal `id` of session `sid`, reusing the per-VM cache when
/// present (oversized keys over [`MAX_KEY_BYTES`] are still frozen and returned uncached).
fn session(ctx: &mut HostCtx<'_>, sid: &str, id: &str) -> Val {
    let cacheable = sid.len().checked_add(id.len()).is_some_and(|n| n <= MAX_KEY_BYTES);
    if cacheable {
        let cached = {
            let lookup: &(dyn PtyKeyRef + '_) = &(sid, id);
            ctx.with_user_data::<PtyHandles, _>(|c| c.map.get(lookup).cloned())
                .flatten()
        };
        if let Some(found) = cached {
            return found.val(ctx);
        }
    }

    let obj = ctx.new_object(6);
    set_str_field(ctx, obj, "Id", id);
    set_str_field(ctx, obj, "sessionId", sid);

    let sid_arc: Arc<str> = Arc::from(sid);
    let id_arc: Arc<str> = Arc::from(id);

    let (s_title, i_title) = (Arc::clone(&sid_arc), Arc::clone(&id_arc));
    method(ctx, obj, "Title", move |ctx, _| {
        cx::read(Dep::Terminals(s_title.as_ref().to_owned()));
        let title = with_app("PtySession.Title", |app| {
            Ok(crate::terminal::split::ready_module(app)
                .map_or_else(String::new, |m| (m.terminal_title)(app, &s_title, &i_title)))
        })?;
        Ok(ctx.new_str(&title))
    });

    let (s_run, i_run) = (Arc::clone(&sid_arc), Arc::clone(&id_arc));
    method(ctx, obj, "Running", move |_, _| {
        cx::read(Dep::Terminals(s_run.as_ref().to_owned()));
        let running = with_app("PtySession.Running", |app| {
            Ok(crate::terminal::split::ready_module(app)
                .is_some_and(|m| (m.terminal_running)(app, &s_run, &i_run)))
        })?;
        Ok(Val::bool(running))
    });

    let (s_close, i_close) = (Arc::clone(&sid_arc), Arc::clone(&id_arc));
    method(ctx, obj, "Close", move |ctx, _| {
        let (sid, id) = (Arc::clone(&s_close), Arc::clone(&i_close));
        with_app("PtySession.Close", |app| {
            let origin = crate::surfaces::split::ActionOrigin::capture_for_session(app, Some(&sid));
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if origin.matches_target_session(s, &sid) {
                    crate::terminal::split::close_session_tab_with_origin(s, &sid, &id, origin, tx);
                }
            }));
            Ok(())
        })?;
        let lookup: &(dyn PtyKeyRef + '_) = &(s_close.as_ref(), i_close.as_ref());
        ctx.with_user_data_mut::<PtyHandles, _>(|c| c.remove(lookup));
        Ok(Val::UNDEFINED)
    });

    let (s_write, i_write) = (Arc::clone(&sid_arc), Arc::clone(&id_arc));
    method(ctx, obj, "Write", move |ctx, args| {
        let text = arg_str(ctx, args, 0)?;
        let (sid, id) = (Arc::clone(&s_write), Arc::clone(&i_write));
        with_app("PtySession.Write", |app| {
            let origin = crate::surfaces::split::ActionOrigin::capture_for_session(app, Some(&sid));
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                if origin.matches_target_session(s, &sid) {
                    crate::terminal::split::write_session(s, &sid, &id, text.into_bytes());
                }
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });

    if ctx.obj_freeze(obj)
        && cacheable
        && let Some(pin) = JsObj::pin(ctx, obj)
    {
        ctx.with_user_data_or_default::<PtyHandles, _>(|c| {
            c.insert(PtyKey { sid: sid_arc, id: id_arc }, pin);
        });
    }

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

pub(crate) fn list_impl(app: &App, session_id: &str, open: &[String]) -> Vec<spec::TerminalInfo> {
    let row = |id: &str, title: String, number: usize, hidden: bool| spec::TerminalInfo {
        id: id.to_owned(),
        title,
        number: number as i64,
        hidden,
    };
    let ws = workspace_for_session(app, &app.kernel.slots.get(&crate::terminal::TERMINAL).workspaces, session_id);
    match ws {
        Some(ws) if ws.plugin_stream => open.iter().map(|id| row(id, String::new(), 0, true)).collect(),
        Some(ws) if ws.call == crate::terminal::calls::Call::Listing => {
            open.iter().map(|id| row(id, String::new(), 0, true)).collect()
        }
        Some(ws) if !ws.tabs.is_empty() || ws.failure.is_none() => {
            ws.tabs.iter().map(|t| row(&t.id, t.title.trim().to_owned(), t.title_number, false)).collect()
        }
        Some(_) => open.iter().map(|id| row(id, String::new(), 0, false)).collect(),
        None => open.iter().map(|id| row(id, String::new(), 0, true)).collect(),
    }
}

pub(crate) fn title_impl(app: &App, sid: &str, id: &str) -> String {
    workspace_for_session(app, &app.kernel.slots.get(&crate::terminal::TERMINAL).workspaces, sid)
        .and_then(|w| w.tabs.iter().find(|t| t.id == id))
        .map(|t| t.title.clone())
        .unwrap_or_default()
}

pub(crate) fn running_impl(app: &App, sid: &str, id: &str) -> bool {
    workspace_for_session(app, &app.kernel.slots.get(&crate::terminal::TERMINAL).workspaces, sid)
        .is_some_and(|w| w.tabs.iter().any(|t| t.id == id))
}

/// The version of what `Dep::Terminals(session)` reads: its terminals, their titles, the active
/// one and why a list failed.
pub fn version(app: &App, session: &str) -> u64 {
    crate::terminal::split::ready_module(app)
        .map_or_else(|| crate::terminal::split::split_version(app), |m| (m.version)(app, session))
}

pub(crate) fn version_impl(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let term = app.kernel.slots.get(&crate::terminal::TERMINAL);
    hash_workspace_meta(workspace_for_session(app, &term.workspaces, session), &mut h);
    h.finish()
}

/// Narrow structural version of what `Dep::TerminalScreen(session)` mounts OUTSIDE each tab's
/// isolated `RetainedRegion` (`screen` + `scrollbar`).
pub fn screen_version(app: &App, session: &str) -> u64 {
    crate::terminal::split::ready_module(app)
        .map_or_else(|| crate::terminal::split::split_version(app), |m| (m.screen_version)(app, session))
}

pub(crate) fn screen_version_impl(app: &App, session: &str) -> u64 {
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
    let now = *app.clock;
    let side = app.kernel.slots.get(&crate::panels::SIDE);
    (
        a11y,
        term.bell.is_ringing(now),
        rune::Tracked::untracked(&app.plugins).window_blurred.get(),
        a11y && term.cursor_lit(now),
        rune::Tracked::untracked(&app.composer).focused,
        side.focus.is_focused(),
        side.active_pane_focus,
        app.settings.terminal_font_size,
        app.settings.terminal_line_height,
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
            crate::terminal::split::request_load_from_render(app);
            let el = crate::terminal::split::render_lazy(app, &pal, "terminal-narrow-split", |m| {
                (m.render_narrow)(app, &pal, &sid)
            });
            cx::read(Dep::TerminalScreen(sid));
            return Ok(el);
        }
        let sid = handle_field(a, "session", "sessionId")
            .ok_or("ui.terminalSurface needs a session from Terminal.Attach")?;
        let id = handle_field(a, "session", "Id").unwrap_or_default();
        let size = (
            a.number("width").unwrap_or(0.0) as f32,
            a.number("height").unwrap_or(0.0) as f32,
        );
        let scale = rune::Tracked::untracked(&app.plugins).panel_scale.get();
        let focused = a.flag("focused");
        crate::terminal::split::request_load_from_render(app);
        let el = with_prefixed_key("terminal-split-", &id, |key| {
            crate::terminal::split::render_lazy(app, &pal, key, |m| {
                (m.render_surface)(app, &pal, &sid, &id, size, scale, focused)
            })
        });
        cx::read(Dep::TerminalScreen(sid));
        Ok(el)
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
        let selected = a.flag("selected");
        if let Some(m) = crate::terminal::split::ready_module(app) {
            return Ok((m.render_tab_label)(app, &pal, &id, &title, selected));
        }
        Ok(rune::text(title).font(crate::view::UI_SMALL).color(if selected { pal.text } else { pal.muted }).truncate())
    })
    .ok_or_else(|| "ui.terminalTabLabel draws only in a render".to_owned())?
}

/// Lands what the terminals' streams and the rename did.
#[allow(dead_code)]
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    crate::terminal::split::poll_system(app, tx)
}

/// Keys for the terminal that has the keyboard.
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    crate::terminal::split::key_terminal(app, ev, tx)
}

/// IME for the terminal that has the keyboard.
pub fn ime(app: &mut App, ime: &Ime) -> bool {
    crate::terminal::split::ime_terminal(app, ime)
}
