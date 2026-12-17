//! `Diff` and `ui.diffView`: a session's changes as the review engine (`crate::review`) reads
//! them, drawn by the code view's diff (`code_view::DiffViewer`). One `DiffDocument` per session:
//! its source (`git`, `branch`, `turn`), its read, its files in the server's order and the file
//! the preview shows. `ui.diffView` previews that one file, under its header, as Desktop's
//! `SessionReviewFilePreviewV2`, or with `list` lists every file as the narrow Changes view.

mod keys;
mod state;
mod ui_view;
mod versions;

use std::rc::Rc;

use opencode_plugin_runtime::bindings::{
    EncodeVal as _, Encoded, HostHandle, services::diff as binding,
};
use opencode_plugin_runtime::js::{
    Data, HostCtx, JsError, JsResult, Val, arg_opt_str, arg_str, data_to_val, map, method,
};
use opencode_plugin_spec as spec;
use rune::Tx;
use rune_kit::diff::DiffMode;

use super::super::cx::{self, Dep};
use super::super::services::{lazy_signals, signal, spec_half, with_app};
use super::super::vm::Vmx;
use super::{opt_str_val, set_str_field};
use crate::App;
use crate::review::ChangeMode;
use state::{ServerOrigin, files, review_totals, sources};
pub(crate) use state::{session_review, with_review_mut};

pub use keys::key;
pub use state::status;
pub(crate) use state::{open_review, prepare_route, stored_review_mode};
pub use ui_view::view;
pub use versions::{meta_version, narrow_version, totals_version, tree_version, version, view_version};

fn defer_review_action(what: &str, f: impl FnOnce(&mut App, &mut Tx) + Send + 'static) -> JsResult<()> {
    with_app(what, |app| {
        let origin = ServerOrigin::capture(app);
        app.later(Box::new(move |s, tx| {
            if origin.matches(s) {
                f(s, tx);
            }
        }));
        Ok(())
    })
}

fn resolve_diff_session<R>(
    what: &str,
    session_id: Option<String>,
    f: impl FnOnce(&App, &str) -> JsResult<R>,
) -> JsResult<R> {
    if session_id.is_none() {
        cx::read(Dep::Routed);
    }
    with_app(what, |app| {
        let sid = session_id.as_deref().or_else(|| app.active_session_id()).unwrap_or_default();
        f(app, sid)
    })
}

/// `Diff` service registration (`Open`, `Mode`, `SetMode`, `Summary`, `Files`, `FromFiles`, `FromPatch`).
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(DiffServiceHost { vmx: vmx.clone() }))?;
    // Handwritten opt-out (`rust: false`): maps any non-`"unified"` string to `DiffMode::Split`.
    method(ctx, obj, binding::KEY_SET_MODE.as_str(), |ctx, args| {
        let mode = if arg_str(ctx, args, 0)? == "unified" { DiffMode::Unified } else { DiffMode::Split };
        defer_review_action("Diff.SetMode", move |s, tx| {
            if s.kernel.slots.untracked(&crate::review::REVIEW).diff_mode != mode {
                tx.instant();
                s.set_review_diff_mode(mode);
            }
        })?;
        Ok(Val::UNDEFINED)
    });
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}

struct DiffServiceHost {
    vmx: Rc<Vmx>,
}

impl binding::Service for DiffServiceHost {
    fn open(&self, ctx: &mut HostCtx<'_>, s: spec::DiffOpenSpec) -> JsResult<HostHandle<spec::DiffDocument>> {
        let mode = ChangeMode::parse(s.source.as_str()).unwrap_or_default();
        let sid = s.session_id;
        with_app("Diff.Open", |app| {
            let scope = if app.review_surface_visible() {
                crate::review::data::ReviewFetchScope::Full
            } else {
                crate::review::data::ReviewFetchScope::SummaryOnly
            };
            let server_base = app.live_server_ref().map_or("", |s| s.base.as_str());
            if !app.kernel.slots.get(&crate::review::REVIEW).has_read_scope(&sid, server_base, mode, scope) {
                let id = sid.clone();
                let origin = ServerOrigin::capture(app);
                // The plugin read its saved source before the server listed the session, so under
                // a key without the session's folder: `mode` is its default, not its choice. The
                // engine waits for the listing and then reads the saved one itself, whether the
                // listing is seconds away or already in when this runs.
                let unlisted = app.live() && app.session(&sid).is_none_or(|s| s.directory.is_empty());
                app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                    if !origin.matches(s) {
                        return;
                    }
                    if unlisted {
                        s.kernel.slots.get_mut(&crate::review::REVIEW).wait_for_listing(&id);
                    }
                    s.set_session_change_mode(&id, mode);
                }));
            }
            Ok(())
        })?;
        document(ctx, &self.vmx, &sid).map(HostHandle::new)
    }

    fn mode(&self, _ctx: &mut HostCtx<'_>) -> JsResult<spec::DiffMode> {
        read_dep(Dep::DiffMode, "Diff.Mode", |app| {
            if app.kernel.slots.get(&crate::review::REVIEW).diff_mode == DiffMode::Split {
                spec::DiffMode::Split
            } else {
                spec::DiffMode::Unified
            }
        })
    }

    fn summary(&self, _ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<spec::DiffSummary>> {
        resolve_diff_session("Diff.Summary", session_id, |app, sid| {
            if !sid.is_empty() {
                cx::read(Dep::DiffTotals(sid.to_owned()));
                cx::read(Dep::DiffMeta(sid.to_owned()));
                ensure_loaded_for_summary(app, sid);
            }
            let sr = (!sid.is_empty()).then(|| session_review(app, sid)).flatten();
            let (count, added, removed) = review_totals(sr);
            let st = if sid.is_empty() {
                spec::DiffStatus::Ready
            } else {
                spec::DiffStatus::parse(status(sr)).unwrap_or(spec::DiffStatus::Loading)
            };
            let source = match sr.map_or(ChangeMode::Git, |r| r.mode) {
                ChangeMode::Git => spec::DiffSource::Git,
                ChangeMode::Branch => spec::DiffSource::Branch,
                ChangeMode::Turn => spec::DiffSource::Turn,
            };
            Ok(spec::DiffSummary {
                session_id: (!sid.is_empty()).then(|| sid.to_owned()),
                status: st,
                source,
                files: count as i64,
                added: i64::from(added),
                removed: i64::from(removed),
                dirty: count > 0,
            }
            .into())
        })
    }

    fn files(&self, _ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<Vec<spec::DiffFile>>> {
        resolve_diff_session("Diff.Files", session_id, |app, sid| {
            if sid.is_empty() {
                return Ok(Encoded::Value(Vec::new()));
            }
            // Subscribe to change-tree path/status and line totals without recording `Dep::DiffView`
            // (so read-only consumers like `plugins/file` stay reactive without pinning `ReviewPane`
            // or re-rendering on Review UI-only changes such as find bar / sticky headers).
            cx::read(Dep::DiffTree(sid.to_owned()));
            cx::read(Dep::DiffTotals(sid.to_owned()));
            ensure_loaded_for_summary(app, sid);
            Ok(session_review(app, sid).map_or_else(Vec::new, files).into())
        })
    }

    fn from_files(&self, ctx: &mut HostCtx<'_>, files: Vec<spec::CustomDiffFile>) -> JsResult<HostHandle<spec::DiffDocument>> {
        super::custom_diff::from_files_spec(ctx, &self.vmx, files).map(HostHandle::new)
    }

    fn from_patch(&self, ctx: &mut HostCtx<'_>, patch: String) -> JsResult<HostHandle<spec::DiffDocument>> {
        super::custom_diff::from_patch_spec(ctx, &self.vmx, patch).map(HostHandle::new)
    }
}

fn ensure_loaded_for_summary(app: &App, sid: &str) {
    if app.session(sid).is_some() && session_review(app, sid).is_none() {
        let id = sid.to_owned();
        let origin = ServerOrigin::capture(app);
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            if origin.matches(s) {
                s.ensure_session_review(&id);
            }
        }));
    }
}

fn read_dep<R>(dep: Dep, what: &str, f: impl FnOnce(&App) -> R) -> JsResult<R> {
    cx::read(dep);
    with_app(what, |app| Ok(f(app)))
}

fn doc_get<R>(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    sid: &str,
    name: &'static str,
    dep: fn(String) -> Dep,
    read: impl Fn(&App, &str) -> R + 'static,
    encode: impl Fn(&mut HostCtx<'_>, R) -> Val + 'static,
) {
    let id = sid.to_owned();
    let what = format!("DiffDocument.{name}");
    method(ctx, obj, name, move |ctx, _| {
        let val = read_dep(dep(id.clone()), &what, |app| read(app, &id))?;
        Ok(encode(ctx, val))
    });
}

fn document(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, sid: &str) -> JsResult<Val> {
    let obj = ctx.new_object(16);
    set_str_field(ctx, obj, "sessionId", sid);

    doc_get(ctx, obj, sid, "Totals", Dep::DiffTotals, |app, id| review_totals(session_review(app, id)), |ctx, (files, added, removed)| {
        data_to_val(ctx, &map([
            ("files", Data::Integer(files as i64)),
            ("added", Data::Integer(i64::from(added))),
            ("removed", Data::Integer(i64::from(removed))),
        ]))
    });
    doc_get(ctx, obj, sid, "Files", Dep::Diff, |app, id| session_review(app, id).map_or_else(Vec::new, files), |ctx, list| list.encode_val(ctx));
    doc_get(ctx, obj, sid, "Source", Dep::DiffMeta, |app, id| session_review(app, id).map_or(ChangeMode::Git, |sr| sr.mode).name(), |ctx, s| ctx.new_str(s));
    doc_get(ctx, obj, sid, "Sources", Dep::DiffMeta, sources, |ctx, modes| {
        let list: Vec<Data> = modes.iter().map(|m| Data::String(m.name().into())).collect();
        data_to_val(ctx, &Data::List(list))
    });
    doc_get(ctx, obj, sid, "Status", Dep::DiffMeta, |app, id| status(session_review(app, id)), |ctx, s| ctx.new_str(s));
    doc_get(ctx, obj, sid, "Error", Dep::DiffMeta, |app, id| session_review(app, id).and_then(|sr| sr.load.failed().map(str::to_owned)), |ctx, err| opt_str_val(ctx, err.as_deref()));
    doc_get(ctx, obj, sid, "Loading", Dep::DiffMeta, |app, id| status(session_review(app, id)) == "loading", |_, b| Val::bool(b));
    doc_get(ctx, obj, sid, "Version", Dep::Diff, |app, id| session_review(app, id).map_or(0, |sr| sr.stamp) as f64, |_, v| Val::num(v));
    doc_get(ctx, obj, sid, "Active", Dep::DiffMeta, |app, id| session_review(app, id).and_then(|sr| sr.active_path.clone()), |ctx, a| opt_str_val(ctx, a.as_deref()));

    let id = sid.to_owned();
    method(ctx, obj, "Focus", move |ctx, args| {
        let path = arg_str(ctx, args, 0)?;
        let id = id.clone();
        defer_review_action("DiffDocument.Focus", move |s, tx| {
            tx.instant();
            with_review_mut(s, &id, |sr| {
                sr.show(&path);
                if sr.tree.reveal(&path, tx) {
                    sr.bump_tree_rev();
                }
            });
            crate::review::request_missing_file_texts(s, &id);
        })?;
        Ok(Val::UNDEFINED)
    });

    let id = sid.to_owned();
    method(ctx, obj, "SetSource", move |ctx, args| {
        let source = arg_str(ctx, args, 0)?;
        let _message = arg_opt_str(ctx, args, 1)?;
        let mode = ChangeMode::parse(&source).ok_or_else(|| {
            JsError::runtime(format!("DiffDocument.SetSource: no source {source:?}"))
        })?;
        let id = id.clone();
        defer_review_action("DiffDocument.SetSource", move |s, tx| {
            tx.instant();
            s.set_session_change_mode(&id, mode);
        })?;
        Ok(Val::UNDEFINED)
    });

    let id = sid.to_owned();
    method(ctx, obj, "Retry", move |_, _| {
        let id = id.clone();
        defer_review_action("DiffDocument.Retry", move |s, _| {
            s.kernel.slots.get_mut(&crate::review::REVIEW).revision += 1;
            s.ensure_session_review(&id);
        })?;
        Ok(Val::UNDEFINED)
    });

    let id = sid.to_owned();
    method(ctx, obj, "Tree", move |ctx, _| {
        Ok(super::tree::make_model(ctx, super::tree::TreeKind::Diff { sid: id.clone() }, None))
    });

    method(ctx, obj, "Close", |_, _| Ok(Val::UNDEFINED));

    let changed = signal(ctx, vmx, &format!("Diff.{sid}.Changed"))?;
    let k_changed = ctx.key("Changed");
    ctx.obj_set(obj, k_changed, changed);
    Ok(obj)
}

pub(crate) use super::{has_visible_diff_view, visible_diff_session_ids};
