//! The `Comments` window-half service: unified read/write access to inline draft line comments
//! stored in `features/annotations::line_comments` (`crate::line_comments::LINE_COMMENTS`).

use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kernel::Slot;
use opencode_kit::model::CommentOrigin;
use opencode_plugin_spec as spec;
use rune::Tx;
use rune_kit::diff::Side;

use super::{
    HostCtx, JsResult, Val, arg_decode, arg_opt_str, arg_str, lazy_signals, method, record,
    with_app,
};
use crate::App;
use crate::line_comments::{LINE_COMMENTS, Range};
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::vm::Vmx;

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftCommentSpec {
    pub file: String,
    pub start_line: i64,
    pub stop_line: i64,
    pub comment: String,
    pub side: Option<spec::CommentSide>,
}

struct DraftComment {
    id: String,
    file: String,
    start_line: i64,
    stop_line: i64,
    comment: String,
    side: Option<spec::CommentSide>,
}

static NEXT_COMMENT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Same-turn in-flight tracking so chained `Add` -> `Update` / `Remove` inside one entry
/// return accurate booleans before `requests::carry_out` drains.
#[derive(Default)]
pub struct CommentsBridge {
    in_flight_added: RefCell<HashSet<(String, String)>>,
    in_flight_removed: RefCell<HashSet<(String, String)>>,
}

/// Kernel-registered slot tracking same-turn comment mutations.
pub(crate) static COMMENTS_BRIDGE: Slot<CommentsBridge> = Slot::new();

pub fn clear_in_flight(app: &App) {
    let b = app.kernel.slots.untracked(&COMMENTS_BRIDGE);
    b.in_flight_added.borrow_mut().clear();
    b.in_flight_removed.borrow_mut().clear();
}

/// Builds the `Comments` JS service object.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "List", |ctx, args| {
        let file = arg_opt_str(ctx, args, 0)?;
        cx::read(Dep::Routed);
        let list = with_app("Comments.List", |app| {
            let Some(sid) = app.active_session_id() else {
                return Ok(Vec::new());
            };
            cx::read(Dep::Comments(sid.to_owned()));
            let lc = app.kernel.slots.get(&LINE_COMMENTS);
            let Some(session) = lc.session(sid) else {
                return Ok(Vec::new());
            };
            let out: Vec<DraftComment> = session
                .list
                .iter()
                .filter(|c| file.as_deref().is_none_or(|f| c.file == f))
                .map(|c| {
                    let (start, stop) = c.selection.ordered();
                    let side = c.selection.side.map(|s| match s {
                        Side::Old => spec::CommentSide::Old,
                        Side::New => spec::CommentSide::New,
                    });
                    DraftComment {
                        id: c.id.clone(),
                        file: c.file.clone(),
                        start_line: i64::from(start),
                        stop_line: i64::from(stop),
                        comment: c.comment.clone(),
                        side,
                    }
                })
                .collect();
            Ok(out)
        })?;
        let rows: Vec<Val> = list
            .into_iter()
            .map(|c| {
                record(ctx, 6, |r| {
                    r.str("id", &c.id);
                    r.str("file", &c.file);
                    r.int("startLine", c.start_line);
                    r.int("stopLine", c.stop_line);
                    r.str("comment", &c.comment);
                    if let Some(side) = c.side {
                        r.str("side", side.as_str());
                    }
                })
            })
            .collect();
        Ok(ctx.new_array_from(&rows))
    });
    let p_add = plugin.clone();
    method(ctx, obj, "Add", move |ctx, args| {
        let s: DraftCommentSpec = arg_decode(ctx, args, 0, "DraftCommentSpec")?;
        if s.file.trim().is_empty()
            || s.comment.trim().is_empty()
            || s.start_line < 1
            || s.stop_line < 1
        {
            return Ok(Val::NULL);
        }
        let added = with_app("Comments.Add", |app| {
            if !app.has_composer() || app.settings_open() {
                return Ok(None);
            }
            let Some(sid) = crate::quote::QuoteHost::quote_session(app).map(str::to_owned) else {
                return Ok(None);
            };
            let seq = NEXT_COMMENT_SEQ.fetch_add(1, Ordering::Relaxed);
            let id = format!("lc-{}-{seq}", *app.now_ms);
            let bridge = app.kernel.slots.untracked(&COMMENTS_BRIDGE);
            let pair = (sid.clone(), id.clone());
            bridge.in_flight_removed.borrow_mut().remove(&pair);
            bridge.in_flight_added.borrow_mut().insert(pair);
            cx::ask(&p_add, Request::CommentAdd { sid, id: id.clone(), spec: s });
            Ok(Some(id))
        })?;
        Ok(match added {
            Some(id) => ctx.new_str(&id),
            None => Val::NULL,
        })
    });
    let p_upd = plugin.clone();
    method(ctx, obj, "Update", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        let comment = arg_str(ctx, args, 1)?;
        if id.is_empty() || comment.trim().is_empty() {
            return Ok(Val::bool(false));
        }
        let ok = with_app("Comments.Update", |app| {
            let Some(sid) = app.active_session_id().map(str::to_owned) else {
                return Ok(false);
            };
            if !comment_exists(app, &sid, &id) {
                return Ok(false);
            }
            cx::ask(&p_upd, Request::CommentUpdate { sid, id, comment });
            Ok(true)
        })?;
        Ok(Val::bool(ok))
    });
    let p_rem = plugin.clone();
    method(ctx, obj, "Remove", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        if id.is_empty() {
            return Ok(Val::bool(false));
        }
        let ok = with_app("Comments.Remove", |app| {
            let Some(sid) = app.active_session_id().map(str::to_owned) else {
                return Ok(false);
            };
            if !comment_exists(app, &sid, &id) {
                return Ok(false);
            }
            let bridge = app.kernel.slots.untracked(&COMMENTS_BRIDGE);
            let pair = (sid.clone(), id.clone());
            bridge.in_flight_added.borrow_mut().remove(&pair);
            bridge.in_flight_removed.borrow_mut().insert(pair);
            cx::ask(&p_rem, Request::CommentRemove { sid, id });
            Ok(true)
        })?;
        Ok(Val::bool(ok))
    });
    method(ctx, obj, "Focused", |ctx, _| {
        cx::read(Dep::Routed);
        let focused = with_app("Comments.Focused", |app| {
            let Some(sid) = app.active_session_id() else {
                return Ok(None);
            };
            cx::read(Dep::Comments(sid.to_owned()));
            let lc = app.kernel.slots.get(&LINE_COMMENTS);
            Ok(crate::line_comments::focused_comment_id(lc, sid).map(str::to_owned))
        })?;
        Ok(match focused {
            Some(id) => ctx.new_str(&id),
            None => Val::NULL,
        })
    });
    let p_foc = plugin;
    method(ctx, obj, "SetFocused", move |ctx, args| {
        let id = arg_opt_str(ctx, args, 0)?;
        with_app("Comments.SetFocused", |app| {
            let Some(sid) = app.active_session_id().map(str::to_owned) else {
                return Ok(Val::UNDEFINED);
            };
            cx::ask(&p_foc, Request::CommentSetFocused { sid, id });
            Ok(Val::UNDEFINED)
        })
    });
    lazy_signals(ctx, vmx, obj, "Comments", &["Changed"])
}

fn comment_exists(app: &App, sid: &str, id: &str) -> bool {
    let bridge = app.kernel.slots.untracked(&COMMENTS_BRIDGE);
    let pair = (sid.to_owned(), id.to_owned());
    if bridge.in_flight_removed.borrow().contains(&pair) {
        return false;
    }
    if bridge.in_flight_added.borrow().contains(&pair) {
        return true;
    }
    app.kernel
        .slots
        .get(&LINE_COMMENTS)
        .session(sid)
        .is_some_and(|s| s.list.iter().any(|c| c.id == id))
}

/// Version hash for `Dep::Comments` and `Comments.Changed`: hashes only saved comment rows and
/// focused comment id (omitting inline draft box keystrokes in `session.modes`).
pub fn version(app: &App, sid: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let lc = app.kernel.slots.get(&LINE_COMMENTS);
    if let Some(s) = lc.session(sid) {
        s.list.len().hash(&mut h);
        for c in &s.list {
            (&c.id, &c.file, c.selection, &c.comment).hash(&mut h);
        }
    }
    crate::line_comments::focused_comment_id(lc, sid).hash(&mut h);
    h.finish()
}

pub fn apply_add(app: &mut App, sid: String, id: String, spec: DraftCommentSpec, tx: &mut Tx) {
    app.kernel
        .slots
        .untracked(&COMMENTS_BRIDGE)
        .in_flight_added
        .borrow_mut()
        .remove(&(sid.clone(), id.clone()));
    if !app.has_composer()
        || app.settings_open()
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
    crate::line_comments::add_comment_with_id(app, &sid, id, spec.file, selection, spec.comment, origin, tx);
}

pub fn apply_update(app: &mut App, sid: String, id: String, comment: String, tx: &mut Tx) {
    if crate::line_comments::update_comment_by_id(app, &sid, &id, comment) {
        tx.instant();
    }
}

pub fn apply_remove(app: &mut App, sid: String, id: String, tx: &mut Tx) {
    app.kernel
        .slots
        .untracked(&COMMENTS_BRIDGE)
        .in_flight_removed
        .borrow_mut()
        .remove(&(sid.clone(), id.clone()));
    tx.instant();
    crate::line_comments::remove_line_comment(app, &sid, &id);
}

pub fn apply_set_focused(app: &mut App, sid: String, id: Option<String>, tx: &mut Tx) {
    tx.instant();
    crate::line_comments::set_focused_comment(app, &sid, id.as_deref(), tx);
}
