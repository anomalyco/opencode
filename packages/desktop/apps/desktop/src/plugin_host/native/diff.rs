//! `Diff` and `ui.diffView`: a session's changes as the review engine (`crate::review`) reads
//! them, drawn by the code view's diff (`code_view::DiffViewer`). One `DiffDocument` per session:
//! its source (`git`, `branch`, `turn`), its read, its files in the server's order and the file
//! the preview shows. `ui.diffView` previews that one file, under its header, as Desktop's
//! `SessionReviewFilePreviewV2`, or with `list` lists every file as the narrow Changes view.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_runtime::bindings::{
    EncodeVal as _, Encoded, HostHandle, services::diff as binding,
};
use opencode_plugin_runtime::js::{
    Data, HostCtx, JsError, JsResult, Val, arg_opt_str, arg_str, data_to_val, map, method,
};
use opencode_plugin_spec as spec;
use rune::{El, KeyEvent, Tx, col};
use rune_kit::diff::{DiffMode, FileStatus};
use rune_psychoscript::NodeArgs;

use super::super::cx::{self, Dep};
use super::super::services::{lazy_signals, signal, spec_half, with_app};
use super::super::vm::Vmx;
use super::{handle_field, opt_str_val, p, set_str_field};
use crate::App;
use crate::code_view::find_bar::{FindBar, find_bar, over};
use crate::code_view::{DiffViewer, ExpandMode};
use crate::review::{ChangeMode, SessionReview};

fn bundled_review_running(app: &App) -> bool {
    app.plugins
        .running()
        .any(|(_, p)| p.tier == super::super::Tier::Bundled && p.manifest.id == "review")
}

/// Whether the bundled `review` plugin is active (running or dormant, not disabled or shadowed
/// by a third-party plugin), so cold sessions read its saved change mode even while it sleeps.
fn bundled_review_listed(app: &App) -> bool {
    app.plugins
        .listed()
        .any(|(_, p)| p.tier == super::super::Tier::Bundled && p.manifest.id == "review")
}

fn session_review<'a>(app: &'a App, sid: &str) -> Option<&'a SessionReview> {
    app.kernel.slots.get(&crate::review::REVIEW).sessions.get(sid)
}

fn with_review_mut(app: &mut App, sid: &str, f: impl FnOnce(&mut SessionReview)) {
    if let Some(sr) = app.kernel.slots.get_mut(&crate::review::REVIEW).sessions.get_mut(sid) {
        f(sr);
    }
}

fn review_totals(sr: Option<&SessionReview>) -> (usize, u32, u32) {
    sr.map_or((0, 0, 0), |r| {
        let (a, d) = r.totals();
        (r.root_count, a, d)
    })
}

fn saved_review_mode(app: &App, sid: &str) -> ChangeMode {
    if let Some(sr) = session_review(app, sid) {
        return sr.mode;
    }
    stored_mode(app, sid).unwrap_or_default()
}

/// The source the bundled Review keeps for session `sid` in its store, when it kept one.
fn stored_mode(app: &App, sid: &str) -> Option<ChangeMode> {
    use crate::plugin_host::{services::store, stores};
    let ns = opencode_storage::plugin_namespace("review");
    let key = stores::key("session", &store::scope_session(app, sid));
    store::session_text("review", &ns, "session", sid, &key)
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| ChangeMode::parse(v.get("mode")?.as_str()?))
}

/// [`stored_mode`] for the review engine (`ReviewHost::saved_mode`): reads the bundled Review's
/// saved change mode even while `review` is dormant (never for disabled or third-party panels).
pub(crate) fn stored_review_mode(app: &App, sid: &str) -> Option<ChangeMode> {
    bundled_review_listed(app).then(|| stored_mode(app, sid)).flatten()
}

/// A routed session with the built-in Review already on screen needs its saved source in
/// the navigation update, before its label asks for the count. Don't start an inactive VM
/// or apply the bundled plugin's store schema to a third-party panel.
pub(crate) fn prepare_route(app: &mut App, sid: &str) {
    if !app.review_shown() {
        return;
    }
    if !bundled_review_running(app) {
        // Other providers keep their own choice of source and their existing refresh timing.
        if app.side_open() {
            app.kernel.slots.get_mut(&crate::review::REVIEW).refresh.step(crate::review::RefreshEvent::Immediate);
        }
        return;
    }
    let mode = saved_review_mode(app, sid);
    app.set_session_change_mode(sid, mode);
}

/// Hydrates or refreshes `sid`'s built-in Review synchronously when the Review panel opens or
/// reopens (`Request::OpenPanel`/`TogglePanel`), eliminating the one-frame delay before firing
/// `/api/vcs/diff` and refreshing cached diffs in the background as Desktop's `side.opened` does.
pub(crate) fn open_review(app: &mut App, sid: &str) {
    if !bundled_review_running(app) {
        app.refresh_review_on_open(sid);
        return;
    }
    let mode = saved_review_mode(app, sid);
    if session_review(app, sid).is_some_and(|sr| sr.mode == mode) {
        app.refresh_review_on_open(sid);
    } else {
        app.set_session_change_mode(sid, mode);
    }
}

fn defer_review_action(what: &str, f: impl FnOnce(&mut App, &mut Tx) + Send + 'static) -> JsResult<()> {
    with_app(what, |app| {
        app.later(Box::new(f));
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
            if !app.kernel.slots.get(&crate::review::REVIEW).has_read_scope(&sid, mode, scope) {
                let id = sid.clone();
                // The plugin read its saved source before the server listed the session, so under
                // a key without the session's folder: `mode` is its default, not its choice. The
                // engine waits for the listing and then reads the saved one itself, whether the
                // listing is seconds away or already in when this runs.
                let unlisted = app.live() && app.session(&sid).is_none_or(|s| s.directory.is_empty());
                app.later(Box::new(move |s: &mut App, _: &mut Tx| {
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
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            s.ensure_session_review(&id);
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
                sr.tree.reveal(&path, tx);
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

/// The sources session `id` offers (`DiffDocument:Sources`). None while the engine waits for the
/// server to list the session: its saved source can't be read yet, and naming the default would
/// name a source it may not be in (Desktop's `canReview`: "the mode picker waits for the stored
/// mode", `packages/gui-plugins/src/review/model.ts`).
fn sources(app: &App, id: &str) -> &'static [ChangeMode] {
    const GIT_TURN: &[ChangeMode] = &[ChangeMode::Git, ChangeMode::Turn];
    const GIT_BRANCH_TURN: &[ChangeMode] = &[ChangeMode::Git, ChangeMode::Branch, ChangeMode::Turn];
    let review = app.kernel.slots.get(&crate::review::REVIEW);
    // Not listed yet: also before the engine was first asked about it (the frame the panel opens in).
    if review.waits(id) || (app.live() && app.session_untracked(id).is_none_or(|s| s.directory.is_empty())) {
        return &[];
    }
    let has_branch = review.sessions.get(id).is_some_and(|sr| {
        matches!(
            (&sr.branch_current, &sr.branch_default),
            (Some(cur), Some(def)) if !cur.is_empty() && !def.is_empty() && cur != def
        )
    });
    if has_branch { GIT_BRANCH_TURN } else { GIT_TURN }
}

/// How session `sr`'s read went (`DiffStatus`).
pub fn status(sr: Option<&SessionReview>) -> &'static str {
    match sr {
        Some(sr) if sr.load.no_git() => "no-vcs",
        Some(sr) if sr.load.ready() => "ready",
        Some(sr) if sr.load.offline() => "offline",
        Some(sr) if sr.load.failed().is_some() => "error",
        _ => "loading",
    }
}

/// Its files, as the server listed them (`DiffFile`).
fn files(sr: &SessionReview) -> Vec<spec::DiffFile> {
    sr.listed
        .iter()
        .filter_map(|path| sr.tree.get(path)?.data.as_ref())
        .map(|m| {
            let status = match m.status {
                FileStatus::Added => "added",
                FileStatus::Deleted => "deleted",
                FileStatus::Renamed => "renamed",
                _ => "modified",
            };
            spec::DiffFile {
                path: m.path.clone(),
                status: status.to_owned(),
                added: i64::from(m.additions),
                removed: i64::from(m.deletions),
            }
        })
        .collect()
}

/// The version of what `Dep::DiffTotals(session)` reads (`DiffDocument:Totals`).
pub fn totals_version(app: &App, session: &str) -> (usize, u32, u32) {
    review_totals(session_review(app, session))
}

/// The version of what `Dep::DiffMeta(session)` reads: source, status, error, active path and
/// available sources, without hunk line counts or sticky headers.
pub fn meta_version(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let sr = session_review(app, session);
    (
        sr.map_or(ChangeMode::Git, |r| r.mode).name(),
        status(sr),
        sr.and_then(|r| r.load.failed()),
        sr.and_then(|r| r.active_path.as_deref()),
        sources(app, session),
    )
        .hash(&mut h);
    h.finish()
}

/// The version of what `Dep::DiffTree(session)` reads: the visible change-tree rows, their
/// folder expansion and counts, and each changed file's status kind (`add`, `del`, `mix`).
pub fn tree_version(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    if let Some(sr) = session_review(app, session) {
        let len = sr.tree.visible_len();
        len.hash(&mut h);
        for i in 0..len {
            if let Some((node, tr)) = sr.tree.row(i) {
                (tr.id, node.dir, tr.depth, node.dir && sr.tree.is_expanded(tr.id), sr.folder_label(tr.id)).hash(&mut h);
            }
        }
        sr.listed.len().hash(&mut h);
        for path in &sr.listed {
            let st = sr.tree.get(path).and_then(|n| n.data.as_ref()).map(|m| m.status);
            (path, st).hash(&mut h);
        }
        sr.highlighted_filter_path.hash(&mut h);
    }
    crate::files::view::tree_width_bits("review-tree", session).hash(&mut h);
    h.finish()
}

pub type FindVersion = (usize, usize, String, bool);
pub type DiffVersion = (u64, u64, u64, bool, bool, Option<usize>, Option<FindVersion>);

/// The version of what `Dep::Diff(session)` reads: the session stamp (kept at `.0` for
/// `Diff.Changed`), `diffs.keys_rev()` / `diffs.rev()` (bumped when header collapse, fold
/// reveal, wrap toggle, or offline text failure rebuilds rows without touching `sr.stamp`),
/// the active modes, sticky header, and find bar.
pub fn version(app: &App, session: &str) -> DiffVersion {
    let review = app.kernel.slots.get(&crate::review::REVIEW);
    let sr = review.sessions.get(session);
    // The find bar the diff draws over itself: open, its matches, its field.
    let find = sr.map(|sr| &sr.diffs).filter(|d| d.find_open()).map(|d| (d.find_count(), d.find_index(), d.find.input.text.clone(), d.find.input.focused));
    (
        sr.map_or(0, |sr| sr.stamp),
        sr.map_or(0, |sr| sr.diffs.keys_rev()),
        sr.map_or(0, |sr| sr.diffs.rev()),
        review.diff_mode == DiffMode::Split,
        review.expand_mode == ExpandMode::Expand,
        sr.and_then(|sr| sr.diffs.sticky_file()),
        find,
    )
}

/// The version of what `Dep::NarrowReview(session)` reads: the session stamp, each open
/// narrow diff's path and row/wrap revisions, and the session's line comments.
pub fn narrow_version(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    if let Some(sr) = session_review(app, session) {
        sr.stamp.hash(&mut h);
        sr.narrow.open_diffs().len().hash(&mut h);
        for (path, doc) in sr.narrow.open_diffs() {
            (path, doc.keys_rev(), doc.rev()).hash(&mut h);
        }
    }
    app.kernel.slots.get(&crate::line_comments::LINE_COMMENTS).version(session).hash(&mut h);
    h.finish()
}

/// `ui.diffView`: the preview of `file`, else every file one under another; with `list`, the
/// narrow Changes view, its children at its header's start.
pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    cx::with_app(|app| {
        if let Some(diff_val) = a.data("diff") {
            let cid = diff_val.get("customDiffId");
            if cid != &Data::Nil {
                let id = cid
                    .as_i64()
                    .or_else(|| cid.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0).map(|f| f as i64))
                    .and_then(|n| (n >= 1).then_some(n as u64))
                    .ok_or_else(|| "ui.diffView: invalid custom diff handle".to_owned())?;
                let owner = cx::rendering();
                return super::custom_diff::view(app, a, id, owner.as_deref());
            }
        }
        let pal = p(a);
        let sid = handle_field(a, "diff", "sessionId").ok_or("ui.diffView needs a diff from Diff:Open")?;
        let mode = if a.string("mode") == Some("unified") { DiffMode::Unified } else { DiffMode::Split };
        let expand = if a.flag("expand") { ExpandMode::Expand } else { ExpandMode::Collapse };
        let file = a.string("file").map(str::to_owned);
        if a.flag("list") {
            // Its rows are built here, not as they lay out: what they show is read here.
            cx::read(Dep::NarrowReview(sid.clone()));
            let title = std::mem::take(&mut a.children).into_iter().next().unwrap_or_else(rune::el);
            let notes = crate::line_comments::host::Notes::new(&sid, crate::line_comments::Surface::Narrow)
                as Rc<dyn crate::code_view::notes::LineNotes<App>>;
            return Ok(crate::review::mobile::view(app, &pal, &sid, title, Some(notes)));
        }
        cx::read(Dep::DiffView(sid.clone()));
        let review = app.kernel.slots.get(&crate::review::REVIEW);
        let sr = review.sessions.get(&sid);
        let shown = sr.and_then(|sr| sr.diffs.only().and_then(|f| sr.diffs.files().get(f)).map(|f| f.path().to_owned()));
        let stale_file = file.is_some() && file != shown && sr.is_some_and(|sr| file.as_deref().and_then(|f| sr.diffs.file_index(f)).is_some());
        if mode != review.diff_mode || expand != review.expand_mode || stale_file {
            let id = sid.clone();
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                s.set_review_diff_mode(mode);
                s.set_review_expand_mode(expand);
                if let Some(path) = file {
                    with_review_mut(s, &id, |sr| sr.show(&path));
                    crate::review::request_missing_file_texts(s, &id);
                }
            }));
        }
        let (get, get_mut) = (sid.clone(), sid.clone());
        let viewer = DiffViewer::new(
            format!("review-diff-{sid}"),
            move |s: &App| {
                let review = s.kernel.slots.get(&crate::review::REVIEW);
                review.sessions.get(&get).map_or(&review.empty_diffs, |r| &r.diffs)
            },
            move |s: &mut App| {
                let review = s.kernel.slots.get_mut(&crate::review::REVIEW);
                match review.sessions.get_mut(&get_mut) {
                    Some(r) => &mut r.diffs,
                    None => &mut review.empty_diffs,
                }
            },
        )
        .overview(true)
        .on_fetch_text(|s: &mut App, f: usize| s.request_review_file_text(f))
        .notes(crate::line_comments::host::Notes::new(&sid, crate::line_comments::Surface::Review))
        .build(app, &pal);
        let bar = sr.filter(|sr| sr.diffs.find_open()).map(|sr| {
            let d = &sr.diffs;
            let bar = FindBar {
                key: "review-find-bar",
                // Under the sticky file header (--session-title-height), 4 up.
                top: crate::code_view::HEADER_H - 4.0,
                edit: diff_find_input,
                changed: |s, sid, tx| {
                    tx.instant();
                    with_review_mut(s, sid, |sr| { sr.diffs.sync_find_query(); });
                },
                step: |s, sid, forward, tx| {
                    with_review_mut(s, sid, |sr| {
                        sr.diffs.sync_find_query();
                        sr.diffs.step_find(forward, tx);
                    });
                },
                close: |s, sid, tx| {
                    tx.instant();
                    with_review_mut(s, sid, |sr| sr.diffs.set_find_open(false));
                },
                target: sid.clone(),
            };
            find_bar(&pal, &d.find.input, d.find_count(), d.find_index(), app.settings.spellcheck, bar)
        });
        Ok(col().w_full().grow(1.0).min_h(0.0).child(over(viewer, bar)))
    })
    .ok_or_else(|| "ui.diffView draws only in a render".to_owned())?
}

/// Session `sid`'s diff find field.
fn diff_find_input<'a>(s: &'a mut App, sid: &str) -> &'a mut rune::TextEdit {
    let review = s.kernel.slots.get_mut(&crate::review::REVIEW);
    match review.sessions.get_mut(sid) {
        Some(sr) => &mut sr.diffs.find.input,
        None => &mut review.empty_diffs.find.input,
    }
}

/// Depth-first changed-file order with subfolders before sibling files, matching
/// `plugins/review/kinds.js` and Desktop's `packages/gui-plugins/src/review/kinds.ts`.
fn sorted_review_paths(paths: &[String]) -> Vec<String> {
    use std::collections::{BTreeMap, HashMap};
    let mut children: HashMap<String, BTreeMap<(bool, String), String>> = HashMap::new();
    for p in paths {
        let mut cur = String::new();
        let parts: Vec<&str> = p.split('/').collect();
        for (i, name) in parts.iter().enumerate() {
            let parent = cur.clone();
            if !cur.is_empty() {
                cur.push('/');
            }
            cur.push_str(name);
            let is_file = i + 1 == parts.len();
            children.entry(parent).or_default().entry((is_file, (*name).to_owned())).or_insert_with(|| cur.clone());
        }
    }
    fn walk(parent: &str, children: &HashMap<String, BTreeMap<(bool, String), String>>, out: &mut Vec<String>) {
        if let Some(entries) = children.get(parent) {
            for ((is_file, _), path) in entries {
                if *is_file {
                    out.push(path.clone());
                } else {
                    walk(path, children, out);
                }
            }
        }
    }
    let mut out = Vec::with_capacity(paths.len());
    walk("", &children, &mut out);
    out
}

/// Cycles to the next (`forward == true`) or previous changed file in Review's single-file preview,
/// matching `SessionReviewV2` (`packages/session-ui/src/v2/components/session-review-v2.tsx:215-262`).
fn step_review_file(app: &mut App, sid: &str, forward: bool, tx: &mut Tx) -> bool {
    let target = {
        let Some(sr) = session_review(app, sid).filter(|sr| !sr.listed.is_empty()) else {
            return false;
        };
        let order = sorted_review_paths(&sr.listed);
        if order.is_empty() {
            return false;
        }
        let at = sr.active_path.as_deref().and_then(|a| order.iter().position(|p| p == a)).unwrap_or(0);
        let len = order.len();
        order[if forward { (at + 1) % len } else { (at + len - 1) % len }].clone()
    };
    tx.instant();
    with_review_mut(app, sid, |sr| {
        sr.show(&target);
        sr.tree.reveal(&target, tx);
    });
    crate::review::request_missing_file_texts(app, sid);
    super::super::bump();
    if matches!(tx.focused(), Some("review-prev-file" | "review-next-file")) {
        tx.focus(if forward { "review-next-file" } else { "review-prev-file" }, false);
    }
    true
}

/// Keys for the routed session's review while its tab shows:
/// - Bare Left/Right cycles previous/next changed file anywhere outside editable inputs and tree
///   rows (`packages/session-ui/src/v2/components/session-review-v2.tsx:228-262`).
/// - With the side pane focused, the diff viewer's own keys (hunks, `[`/`]`, copy, find).
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !app.is_review_active() {
        return false;
    }
    let Some(sid) = app.active_session_id().map(str::to_owned) else { return false };
    let unmodified = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.shift;
    if unmodified && matches!(ev.key, rune::Key::Left | rune::Key::Right) {
        let diff_find_focused =
            session_review(app, &sid).is_some_and(|sr| sr.diffs.find_open() && sr.diffs.find.input.focused);
        let in_tree = tx.focused().is_some_and(|k| k.starts_with("rt:") || k.starts_with("ft:"));
        let in_comment = {
            let lc = app.kernel.slots.get(&crate::line_comments::LINE_COMMENTS);
            lc.active_card.is_some() || lc.any_draft_focused(&sid)
        };
        if !app.composer.focused
            && !crate::plugin_host::field_focused(app)
            && !app.kernel.slots.get(&crate::find::FIND).input.focused
            && !diff_find_focused
            && !in_tree
            && !in_comment
        {
            let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
            let forward = (ev.key == rune::Key::Right) ^ rtl;
            if step_review_file(app, &sid, forward, tx) {
                return true;
            }
        }
    }
    if app.composer.focused || !app.kernel.slots.get(&crate::panels::SIDE).focus.is_focused() {
        return false;
    }
    if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && tx.focused().is_none()
        && let rune::Key::Text(ref t) = ev.key
        && matches!(t.as_str(), "[" | "]")
        && session_review(app, &sid).is_some_and(|sr| sr.diffs.only().is_some())
    {
        return step_review_file(app, &sid, t == "]", tx);
    }
    app.kernel.slots.get_mut(&crate::review::REVIEW).sessions.get_mut(&sid).is_some_and(|sr| sr.diffs.handle_key(ev, tx, &crate::code_view::DesktopKeys))
}

pub(crate) use super::{has_visible_diff_view, visible_diff_session_ids};
