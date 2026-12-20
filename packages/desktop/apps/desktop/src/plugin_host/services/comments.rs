//! The `Comments` window-half service: unified read/write access to inline draft line comments
//! stored in `features/annotations::line_comments` (`crate::line_comments::LINE_COMMENTS`).
//!
//! Same-turn in-flight tracking (`COMMENTS_BRIDGE`), queued `Request::Comment*` actions, and the
//! underlying `LINE_COMMENTS` store are keyed by `ServerKey` and compared via `same_peer_key`.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kernel::Slot;
use opencode_kit::model::CommentOrigin;
use opencode_kit::servers::ServerKey;
use opencode_plugin_runtime::bindings::{Encoded, services::comments as binding};
use opencode_plugin_spec as spec;
pub use opencode_plugin_spec::DraftCommentSpec;
use rune::Tx;
use rune_kit::diff::Side;
use rustc_hash::FxHashSet;

use super::{HostCtx, JsResult, Val, lazy_signals, spec_half, with_app};
use crate::App;
use crate::line_comments::{LINE_COMMENTS, Range};
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::vm::Vmx;
use crate::servers::runtime::same_peer_key;

static NEXT_COMMENT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Same-turn in-flight tracking so chained `Add` -> `Update` / `Remove` inside one entry
/// return accurate booleans before `requests::carry_out` drains.
#[derive(Default)]
pub struct CommentsBridge {
    in_flight_added: RefCell<FxHashSet<(ServerKey, String, String)>>,
    in_flight_removed: RefCell<FxHashSet<(ServerKey, String, String)>>,
}

fn has_in_flight(set: &FxHashSet<(ServerKey, String, String)>, server: &ServerKey, sid: &str, id: &str) -> bool {
    set.iter().any(|(sv, s, i)| s == sid && i == id && same_peer_key(sv, server))
}

fn remove_in_flight(set: &mut FxHashSet<(ServerKey, String, String)>, server: &ServerKey, sid: &str, id: &str) {
    set.retain(|(sv, s, i)| !(s == sid && i == id && same_peer_key(sv, server)));
}

fn active_target_ref(app: &App) -> Option<(&ServerKey, &str)> {
    let crate::Route::Session { server, id } = &*app.route else {
        return None;
    };
    same_peer_key(crate::servers::runtime::active(app), server).then_some((server, id.as_str()))
}

fn active_target(app: &App) -> Option<(ServerKey, String)> {
    active_target_ref(app).map(|(server, id)| (server.clone(), id.to_owned()))
}

fn same_server_context(app: &App, server: &ServerKey) -> bool {
    same_peer_key(crate::servers::runtime::active(app), server)
        && !matches!(&*app.route, crate::Route::Session { server: rsrv, .. } if !same_peer_key(rsrv, server))
}

/// Kernel-registered slot tracking same-turn comment mutations.
pub(crate) static COMMENTS_BRIDGE: Slot<CommentsBridge> = Slot::new();

pub fn clear_in_flight(app: &App) {
    let b = app.kernel.slots.untracked(&COMMENTS_BRIDGE);
    b.in_flight_added.borrow_mut().clear();
    b.in_flight_removed.borrow_mut().clear();
}

/// Drops same-turn in-flight add/remove tracking belonging to `server` (or an equivalent peer).
pub fn forget_server(app: &App, server: &ServerKey) {
    let Some(b) = app.kernel.slots.try_untracked(&COMMENTS_BRIDGE) else {
        return;
    };
    {
        let mut added = b.in_flight_added.borrow_mut();
        added.retain(|(sv, _, _)| !same_peer_key(sv, server));
    }
    {
        let mut removed = b.in_flight_removed.borrow_mut();
        removed.retain(|(sv, _, _)| !same_peer_key(sv, server));
    }
}

struct CommentsHost {
    plugin: Rc<str>,
    server: Option<std::sync::Arc<str>>,
}

impl binding::Service for CommentsHost {
    fn list(
        &self,
        _ctx: &mut HostCtx<'_>,
        file: Option<String>,
    ) -> JsResult<Encoded<Vec<spec::DraftComment>>> {
        cx::read(Dep::Routed);
        cx::read(Dep::Server);
        let list = with_app("Comments.List", |app| {
            if !super::origin_matches_app(self.server.as_deref(), app) { return Ok(Vec::new()); }
            let Some((server, sid)) = active_target_ref(app) else {
                return Ok(Vec::new());
            };
            cx::read(Dep::Comments(sid.to_owned()));
            let lc = app.kernel.slots.get(&LINE_COMMENTS);
            let to_draft = |id: &str, path: &str, sel: Range, comment: &str| {
                let (start, stop) = sel.ordered();
                let side = sel.side.map(|s| match s {
                    Side::Old => spec::CommentSide::Old,
                    Side::New => spec::CommentSide::New,
                });
                spec::DraftComment {
                    id: id.to_owned(),
                    file: path.to_owned(),
                    start_line: i64::from(start),
                    stop_line: i64::from(stop),
                    comment: comment.to_owned(),
                    side,
                }
            };
            let mut out: Vec<spec::DraftComment> = lc
                .session_matching(server, sid, same_peer_key)
                .map(|session| {
                    session
                        .list()
                        .iter()
                        .filter(|c| file.as_deref().is_none_or(|f| c.file == f))
                        .map(|c| to_draft(&c.id, &c.file, c.selection, &c.comment))
                        .collect()
                })
                .unwrap_or_default();
            let removed = app.kernel.slots.untracked(&COMMENTS_BRIDGE).in_flight_removed.borrow();
            for (id, path, sel, comment) in crate::line_comments::split::pending_comments_for(app, server, sid) {
                if has_in_flight(&removed, server, sid, &id)
                    || file.as_deref().is_some_and(|f| f != path)
                    || out.iter().any(|c| c.id == id)
                {
                    continue;
                }
                out.push(to_draft(&id, &path, sel, &comment));
            }
            Ok(out)
        })?;
        Ok(list.into())
    }

    fn add(&self, _ctx: &mut HostCtx<'_>, s: DraftCommentSpec) -> JsResult<Option<String>> {
        if s.file.trim().is_empty()
            || s.comment.trim().is_empty()
            || s.start_line < 1
            || s.stop_line < 1
        {
            return Ok(None);
        }
        with_app("Comments.Add", |app| {
            if !super::origin_matches_app(self.server.as_deref(), app) || !app.has_composer() || app.settings_open() {
                return Ok(None);
            }
            let Some(sid) = crate::quote::QuoteHost::quote_session(app).map(str::to_owned) else {
                return Ok(None);
            };
            let Some((server, _)) = active_target_ref(app) else {
                return Ok(None);
            };
            let server = server.clone();
            let seq = NEXT_COMMENT_SEQ.fetch_add(1, Ordering::Relaxed);
            let id = format!("lc-{}-{seq}", *app.now_ms);
            let bridge = app.kernel.slots.untracked(&COMMENTS_BRIDGE);
            remove_in_flight(&mut bridge.in_flight_removed.borrow_mut(), &server, &sid, &id);
            bridge.in_flight_added.borrow_mut().insert((server.clone(), sid.clone(), id.clone()));
            cx::ask(&self.plugin, Request::CommentAdd { server, sid, id: id.clone(), spec: s });
            Ok(Some(id))
        })
    }

    fn update(&self, _ctx: &mut HostCtx<'_>, id: String, comment: String) -> JsResult<bool> {
        if id.is_empty() || comment.trim().is_empty() {
            return Ok(false);
        }
        with_app("Comments.Update", |app| {
            if !super::origin_matches_app(self.server.as_deref(), app) { return Ok(false); }
            let Some((server, sid)) = active_target(app) else {
                return Ok(false);
            };
            if !comment_exists(app, &server, &sid, &id) {
                return Ok(false);
            }
            cx::ask(&self.plugin, Request::CommentUpdate { server, sid, id, comment });
            Ok(true)
        })
    }

    fn remove(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        if id.is_empty() {
            return Ok(false);
        }
        with_app("Comments.Remove", |app| {
            if !super::origin_matches_app(self.server.as_deref(), app) { return Ok(false); }
            let Some((server, sid)) = active_target(app) else {
                return Ok(false);
            };
            if !comment_exists(app, &server, &sid, &id) {
                return Ok(false);
            }
            let bridge = app.kernel.slots.untracked(&COMMENTS_BRIDGE);
            remove_in_flight(&mut bridge.in_flight_added.borrow_mut(), &server, &sid, &id);
            bridge.in_flight_removed.borrow_mut().insert((server.clone(), sid.clone(), id.clone()));
            cx::ask(&self.plugin, Request::CommentRemove { server, sid, id });
            Ok(true)
        })
    }

    fn focused(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<String>> {
        cx::read(Dep::Routed);
        cx::read(Dep::Server);
        with_app("Comments.Focused", |app| {
            if !super::origin_matches_app(self.server.as_deref(), app) { return Ok(None); }
            let Some((server, sid)) = active_target_ref(app) else {
                return Ok(None);
            };
            cx::read(Dep::Comments(sid.to_owned()));
            if let Some(pending) = crate::line_comments::split::pending_focused_comment(app, server, sid) {
                return Ok(pending);
            }
            let lc = app.kernel.slots.get(&LINE_COMMENTS);
            Ok(crate::line_comments::focused_comment_id_matching(lc, server, sid, same_peer_key).map(str::to_owned))
        })
    }

    fn set_focused(&self, _ctx: &mut HostCtx<'_>, id: Option<String>) -> JsResult<()> {
        with_app("Comments.SetFocused", |app| {
            if !super::origin_matches_app(self.server.as_deref(), app) { return Ok(()); }
            let Some((server, sid)) = active_target(app) else {
                return Ok(());
            };
            cx::ask(&self.plugin, Request::CommentSetFocused { server, sid, id });
            Ok(())
        })
    }
}

/// Builds the `Comments` JS service object.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(CommentsHost { plugin: vmx.half.id.clone(), server: vmx.half.server.clone() }),
    )?;
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}

fn comment_exists(app: &App, server: &ServerKey, sid: &str, id: &str) -> bool {
    let bridge = app.kernel.slots.untracked(&COMMENTS_BRIDGE);
    if has_in_flight(&bridge.in_flight_removed.borrow(), server, sid, id) {
        return false;
    }
    if has_in_flight(&bridge.in_flight_added.borrow(), server, sid, id)
        || crate::line_comments::split::has_pending_comment(app, server, sid, id)
    {
        return true;
    }
    app.kernel
        .slots
        .get(&LINE_COMMENTS)
        .session_matching(server, sid, same_peer_key)
        .is_some_and(|s| s.list().iter().any(|c| c.id == id))
}

/// Version hash for `Dep::Comments` and `Comments.Changed`: hashes only saved comment rows and
/// focused comment id (omitting inline draft box keystrokes in `session.modes`).
pub fn version(app: &App, sid: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let active = crate::servers::runtime::active(app);
    active.hash(&mut h);
    let server = app.comment_server_for_session(sid);
    server.hash(&mut h);
    if matches!(&*app.route, crate::Route::Session { server: rsrv, id } if id == sid && !same_peer_key(rsrv, active)) {
        return h.finish();
    }
    let lc = app.kernel.slots.get(&LINE_COMMENTS);
    if let Some(s) = lc.session_matching(&server, sid, same_peer_key) {
        s.list().len().hash(&mut h);
        for c in s.list() {
            (&c.id, &c.file, c.selection, &c.comment).hash(&mut h);
        }
    }
    crate::line_comments::focused_comment_id_matching(lc, &server, sid, same_peer_key).hash(&mut h);
    let pending_ver = crate::line_comments::split::pending_comments_version(app, &server, sid);
    if pending_ver != 0 {
        pending_ver.hash(&mut h);
    }
    h.finish()
}

pub fn apply_add(app: &mut App, server: ServerKey, sid: String, id: String, spec: DraftCommentSpec, tx: &mut Tx) {
    remove_in_flight(&mut app.kernel.slots.untracked(&COMMENTS_BRIDGE).in_flight_added.borrow_mut(), &server, &sid, &id);
    if !app.has_composer()
        || app.settings_open()
        || !same_server_context(app, &server)
        || crate::quote::QuoteHost::quote_session(app) != Some(sid.as_str())
    {
        return;
    }
    let side = spec.side.map(|s| match s {
        spec::CommentSide::Old => Side::Old,
        spec::CommentSide::New => Side::New,
    });
    let a = spec.start_line.clamp(1, i64::from(u32::MAX)) as u32;
    let b = spec.stop_line.clamp(1, i64::from(u32::MAX)) as u32;
    let selection = Range { start: a.min(b), end: a.max(b), side, end_side: None };
    let origin =
        if side.is_some() { Some(CommentOrigin::Review) } else { Some(CommentOrigin::File) };
    tx.instant();
    crate::line_comments::add_comment_with_id(app, &server, &sid, id, spec.file, selection, spec.comment, origin, tx);
}

pub fn apply_update(app: &mut App, server: ServerKey, sid: String, id: String, comment: String, tx: &mut Tx) {
    if !same_server_context(app, &server) {
        return;
    }
    if crate::line_comments::update_comment_by_id(app, &server, &sid, &id, comment) {
        tx.instant();
    }
}

pub fn apply_remove(app: &mut App, server: ServerKey, sid: String, id: String, tx: &mut Tx) {
    remove_in_flight(&mut app.kernel.slots.untracked(&COMMENTS_BRIDGE).in_flight_removed.borrow_mut(), &server, &sid, &id);
    if !same_server_context(app, &server) {
        return;
    }
    tx.instant();
    crate::line_comments::remove_line_comment(app, &server, &sid, &id);
}

pub fn apply_set_focused(app: &mut App, server: ServerKey, sid: String, id: Option<String>, tx: &mut Tx) {
    if !same_server_context(app, &server) {
        return;
    }
    tx.instant();
    crate::line_comments::set_focused_comment(app, &server, &sid, id.as_deref(), tx);
}
