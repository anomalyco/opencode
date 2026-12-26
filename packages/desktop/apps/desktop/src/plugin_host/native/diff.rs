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
use state::ServerOrigin;
pub(crate) use state::{session_review, with_review_mut};

pub use keys::key;
pub(crate) use keys::key_impl;
pub(crate) use state::{open_review, open_review_impl, prepare_route, prepare_route_impl, stored_review_mode};
pub use ui_view::view;
pub(crate) use ui_view::view_impl;
pub use versions::{meta_version, narrow_version, totals_version, tree_version, version, view_version};
pub(crate) use versions::{
    DiffVersion, meta_version_impl, narrow_version_impl, totals_version_impl, tree_version_impl,
    version_impl, view_version_impl,
};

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

fn defer_session_review_action(what: &str, f: impl FnOnce(&mut App, &mut Tx) + Send + 'static) -> JsResult<()> {
    with_app(what, |app| {
        let origin = ServerOrigin::capture(app);
        app.later(Box::new(move |s, tx| {
            origin.run_on_server(s, tx, f);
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
    let set_mode_server = vmx.half.server.clone();
    method(ctx, obj, binding::KEY_SET_MODE.as_str(), move |ctx, args| {
        super::super::services::require_active_server(set_mode_server.as_deref(), "Diff.SetMode")?;
        let mode = if arg_str(ctx, args, 0)? == "unified" { DiffMode::Unified } else { DiffMode::Split };
        defer_review_action("Diff.SetMode", move |s, tx| {
            if crate::files::split::diff_mode(s) != mode {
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
        super::super::services::require_active_server(self.vmx.half.server.as_deref(), "Diff.Open")?;
        let mode = ChangeMode::parse(s.source.as_str()).unwrap_or_default();
        let sid = s.session_id;
        with_app("Diff.Open", |app| {
            let full = app.review_surface_visible();
            let ready = crate::files::split::ready_module(app);
            let needs = match ready {
                Some(m) => !(m.diff_has_read_scope)(app, &sid, mode, full),
                None => !crate::files::split::is_failed(app),
            };
            if needs {
                let id = sid.clone();
                let origin = ServerOrigin::capture(app);
                let unlisted = app.live() && app.session(&sid).is_none_or(|s| s.directory.is_empty());
                app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                    origin.run_on_server(s, tx, |s, _| {
                        crate::files::split::set_session_change_mode_bg(s, &id, mode, unlisted);
                    });
                }));
            }
            Ok(())
        })?;
        document(ctx, &self.vmx, &sid).map(HostHandle::new)
    }

    fn mode(&self, _ctx: &mut HostCtx<'_>) -> JsResult<spec::DiffMode> {
        read_dep(Dep::DiffMode, "Diff.Mode", |app| {
            if crate::files::split::diff_mode(app) == DiffMode::Split {
                spec::DiffMode::Split
            } else {
                spec::DiffMode::Unified
            }
        })
    }

    fn summary(&self, _ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<spec::DiffSummary>> {
        resolve_diff_session("Diff.Summary", session_id, |app, sid| {
            let sid = if super::super::services::origin_matches_app(self.vmx.half.server.as_deref(), app) { sid } else { "" };
            if !sid.is_empty() {
                cx::read(Dep::DiffTotals(sid.to_owned()));
                cx::read(Dep::DiffMeta(sid.to_owned()));
                ensure_loaded_for_summary(app, sid);
            }
            let ready = crate::files::split::ready_module(app);
            let (count, added, removed) = (!sid.is_empty())
                .then(|| ready.map(|m| (m.diff_totals)(app, sid)))
                .flatten()
                .unwrap_or((0, 0, 0));
            let st = if sid.is_empty() {
                spec::DiffStatus::Ready
            } else {
                let fallback = if crate::files::split::is_failed(app) { "error" } else { "loading" };
                let raw = ready.map_or(fallback, |m| (m.diff_status)(app, sid));
                spec::DiffStatus::parse(raw).unwrap_or(spec::DiffStatus::Loading)
            };
            let src = (!sid.is_empty())
                .then(|| ready.map(|m| (m.diff_source)(app, sid)))
                .flatten()
                .unwrap_or(ChangeMode::Git);
            let source = match src {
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
            if sid.is_empty() || !super::super::services::origin_matches_app(self.vmx.half.server.as_deref(), app) {
                return Ok(Encoded::Value(Vec::new()));
            }
            cx::read(Dep::DiffTree(sid.to_owned()));
            cx::read(Dep::DiffTotals(sid.to_owned()));
            ensure_loaded_for_summary(app, sid);
            Ok(crate::files::split::ready_module(app)
                .map_or_else(Vec::new, |m| (m.diff_files)(app, sid))
                .into())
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
    let should = match crate::files::split::ready_module(app) {
        Some(m) => !(m.diff_has_session)(app, sid),
        None => !crate::files::split::is_failed(app),
    };
    if app.session(sid).is_some() && should {
        let id = sid.to_owned();
        let origin = ServerOrigin::capture(app);
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            if origin.matches(s) {
                crate::files::split::ensure_session_review_bg(s, &id);
            }
        }));
    }
}

pub(crate) fn has_read_scope_impl(app: &App, sid: &str, mode: ChangeMode, full: bool) -> bool {
    let scope = if full { crate::review::data::ReviewFetchScope::Full } else { crate::review::data::ReviewFetchScope::SummaryOnly };
    let base = app.live_server_ref().map_or("", |s| s.base.as_str());
    app.kernel.slots.get(&crate::review::REVIEW).has_read_scope(sid, base, mode, scope)
}
pub(crate) fn totals_impl(app: &App, sid: &str) -> (usize, u32, u32) { state::review_totals(session_review(app, sid)) }
pub(crate) fn files_impl(app: &App, sid: &str) -> Vec<spec::DiffFile> { session_review(app, sid).map_or_else(Vec::new, state::files) }
pub(crate) fn source_impl(app: &App, sid: &str) -> ChangeMode { session_review(app, sid).map_or(ChangeMode::Git, |r| r.mode) }
pub(crate) fn sources_impl(app: &App, sid: &str) -> &'static [ChangeMode] { state::sources(app, sid) }
pub(crate) fn status_impl(app: &App, sid: &str) -> &'static str { state::status(session_review(app, sid)) }
pub(crate) fn error_impl(app: &App, sid: &str) -> Option<String> { session_review(app, sid).and_then(|r| r.load.failed().map(str::to_owned)) }
pub(crate) fn stamp_impl(app: &App, sid: &str) -> u64 { session_review(app, sid).map_or(0, |r| r.stamp) }
pub(crate) fn active_impl(app: &App, sid: &str) -> Option<String> { session_review(app, sid).and_then(|r| r.active_path.clone()) }
pub(crate) fn has_session_impl(app: &App, sid: &str) -> bool { session_review(app, sid).is_some() }
pub(crate) fn filtered_paths_impl(app: &App, sid: &str, query: &str) -> Vec<String> {
    session_review(app, sid).map(|r| r.filtered_paths_cached(query).0.to_vec()).unwrap_or_default()
}
pub(crate) fn focus_impl(s: &mut App, id: &str, path: &str, tx: &mut Tx) {
    if !s.is_checked_out_server_routed() {
        let live_base = state::live_review_base_of(&s.source).unwrap_or_default().to_owned();
        let review = s.kernel.slots.get_mut(&crate::review::REVIEW);
        let sr = review.sessions.entry(id.to_owned()).or_default();
        if !live_base.is_empty() {
            sr.bind_server(&live_base);
        }
        sr.show(path);
        return;
    }
    tx.instant();
    with_review_mut(s, id, |sr| {
        sr.show(path);
        if sr.tree.reveal(path, tx) { sr.bump_tree_rev(); }
    });
    crate::review::request_missing_file_texts(s, id);
}
pub(crate) fn retry_impl(s: &mut App, id: &str) {
    s.kernel.slots.get_mut(&crate::review::REVIEW).revision += 1;
    s.ensure_session_review(id);
}

fn check_ctx(ctx: &HostCtx<'_>, what: &str) -> JsResult<()> {
    let vmx = super::super::runtime::vm::vmx_of(ctx);
    super::super::services::require_active_server(vmx.as_ref().and_then(|v| v.half.server.as_deref()), what)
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
        check_ctx(ctx, &what)?;
        let val = read_dep(dep(id.clone()), &what, |app| read(app, &id))?;
        Ok(encode(ctx, val))
    });
}

fn document(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, sid: &str) -> JsResult<Val> {
    let obj = ctx.new_object(16);
    set_str_field(ctx, obj, "sessionId", sid);

    doc_get(ctx, obj, sid, "Totals", Dep::DiffTotals, |app, id| crate::files::split::ready_module(app).map_or((0, 0, 0), |m| (m.diff_totals)(app, id)), |ctx, (files, added, removed)| {
        data_to_val(ctx, &map([
            ("files", Data::Integer(files as i64)),
            ("added", Data::Integer(i64::from(added))),
            ("removed", Data::Integer(i64::from(removed))),
        ]))
    });
    doc_get(ctx, obj, sid, "Files", Dep::Diff, |app, id| crate::files::split::ready_module(app).map_or_else(Vec::new, |m| (m.diff_files)(app, id)), |ctx, list| list.encode_val(ctx));
    doc_get(ctx, obj, sid, "Source", Dep::DiffMeta, |app, id| crate::files::split::ready_module(app).map_or(ChangeMode::Git, |m| (m.diff_source)(app, id)).name(), |ctx, s| ctx.new_str(s));
    doc_get(ctx, obj, sid, "Sources", Dep::DiffMeta, |app, id| crate::files::split::ready_module(app).map_or(&[] as &[ChangeMode], |m| (m.diff_sources)(app, id)), |ctx, modes| {
        let list: Vec<Data> = modes.iter().map(|m| Data::String(m.name().into())).collect();
        data_to_val(ctx, &Data::List(list))
    });
    doc_get(ctx, obj, sid, "Status", Dep::DiffMeta, |app, id| crate::files::split::ready_module(app).map_or(if crate::files::split::is_failed(app) { "error" } else { "loading" }, |m| (m.diff_status)(app, id)), |ctx, s| ctx.new_str(s));
    doc_get(ctx, obj, sid, "Error", Dep::DiffMeta, |app, id| crate::files::split::ready_module(app).and_then(|m| (m.diff_error)(app, id)), |ctx, err| opt_str_val(ctx, err.as_deref()));
    doc_get(ctx, obj, sid, "Loading", Dep::DiffMeta, |app, id| crate::files::split::ready_module(app).map_or(if crate::files::split::is_failed(app) { "error" } else { "loading" }, |m| (m.diff_status)(app, id)) == "loading", |_, b| Val::bool(b));
    doc_get(ctx, obj, sid, "Version", Dep::Diff, |app, id| crate::files::split::ready_module(app).map_or(0, |m| (m.diff_stamp)(app, id)) as f64, |_, v| Val::num(v));
    doc_get(ctx, obj, sid, "Active", Dep::DiffMeta, |app, id| crate::files::split::ready_module(app).and_then(|m| (m.diff_active)(app, id)), |ctx, a| opt_str_val(ctx, a.as_deref()));

    let id = sid.to_owned();
    method(ctx, obj, "Focus", move |ctx, args| {
        check_ctx(ctx, "DiffDocument.Focus")?;
        let path = arg_str(ctx, args, 0)?;
        let id = id.clone();
        defer_session_review_action("DiffDocument.Focus", move |s, tx| {
            crate::files::split::diff_focus(s, &id, &path, tx);
        })?;
        Ok(Val::UNDEFINED)
    });

    let id = sid.to_owned();
    method(ctx, obj, "SetSource", move |ctx, args| {
        check_ctx(ctx, "DiffDocument.SetSource")?;
        let source = arg_str(ctx, args, 0)?;
        let _message = arg_opt_str(ctx, args, 1)?;
        let mode = ChangeMode::parse(&source).ok_or_else(|| {
            JsError::runtime(format!("DiffDocument.SetSource: no source {source:?}"))
        })?;
        let id = id.clone();
        defer_session_review_action("DiffDocument.SetSource", move |s, tx| {
            if s.is_checked_out_server_routed() {
                tx.instant();
            }
            s.set_session_change_mode(&id, mode);
        })?;
        Ok(Val::UNDEFINED)
    });

    let id = sid.to_owned();
    method(ctx, obj, "Retry", move |ctx, _| {
        check_ctx(ctx, "DiffDocument.Retry")?;
        let id = id.clone();
        defer_review_action("DiffDocument.Retry", move |s, _| {
            crate::files::split::diff_retry(s, &id);
        })?;
        Ok(Val::UNDEFINED)
    });

    let id = sid.to_owned();
    method(ctx, obj, "Tree", move |ctx, _| {
        check_ctx(ctx, "DiffDocument.Tree")?;
        Ok(super::tree::make_model(ctx, super::tree::TreeKind::Diff { sid: id.clone() }, None))
    });

    method(ctx, obj, "Close", |_, _| Ok(Val::UNDEFINED));

    let changed = signal(ctx, vmx, &format!("Diff.{sid}.Changed"))?;
    let k_changed = ctx.key("Changed");
    ctx.obj_set(obj, k_changed, changed);
    Ok(obj)
}

pub(crate) use super::{has_visible_diff_view, visible_diff_session_ids};
