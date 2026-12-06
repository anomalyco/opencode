//! Custom in-memory `DiffDocument`s created via `Diff:FromFiles` and `Diff:FromPatch`,
//! rendered natively inside `ui.diffView` using `opencode_code_view::DiffViewer` and reaped on
//! plugin reload or stop.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kernel::Slot;
use opencode_plugin_runtime::js::{
    Data, HostCtx, JsError, JsResult, Val, arg_opt_str, arg_str, arg_val, data_to_val, map, method,
    val_to_data,
};
use opencode_plugin_spec as spec;
use rune::{El, Tx, col};
use rune_kit::diff::{DiffMode, FileDiff, FileStatus};
use rune_psychoscript::NodeArgs;

use super::super::cx::{self, Dep, Request};
use super::super::services::{signal, with_app};
use super::super::vm::Vmx;
use super::{opt_str_val, p};
use crate::App;
use crate::code_view::{DiffDocState, DiffViewer, ExpandMode};

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CustomDiffFile {
    path: String,
    before: Option<String>,
    after: Option<String>,
    status: Option<spec::CustomDiffFileStatus>,
}

static NEXT_CUSTOM_DIFF_ID: AtomicU64 = AtomicU64::new(1);

const MAX_DOCS_PER_PLUGIN: usize = 64;
const MAX_FILES_PER_DOC: usize = 64;
const MAX_BYTES_PER_FILE: usize = 512 * 1024;
const MAX_LINES_PER_FILE: usize = 10_000;
const MAX_BYTES_PER_CALL: usize = 2 * 1024 * 1024;
const MAX_RETAINED_BYTES_PER_PLUGIN: usize = 16 * 1024 * 1024;

type AppliedProps = (Option<DiffMode>, Option<ExpandMode>, Option<String>);

pub struct CustomDiffEntry {
    pub plugin: String,
    pub vm: u64,
    pub id: u64,
    pub diffs: DiffDocState,
    pub active_path: Option<String>,
    pub stamp: u64,
    pub approx_bytes: usize,
    pub applied_props: Option<AppliedProps>,
}

#[derive(Default)]
pub struct CustomDiffStore {
    pub entries: HashMap<u64, CustomDiffEntry>,
    /// Newly created entries waiting for `flush_pending` at the end of the VM turn.
    pub pending: RefCell<Vec<CustomDiffEntry>>,
    pub empty: DiffDocState,
}

/// Kernel-registered slot owning all plugin-created custom diff documents.
pub(crate) static CUSTOM_DIFFS: Slot<CustomDiffStore> = Slot::new();

fn estimate_file_diff_bytes(f: &FileDiff) -> usize {
    let mut total = f.path().len() + 128;
    for h in &f.hunks {
        total += h.section.len() + 64;
        for l in &h.lines {
            total += l.text.len() + 32;
        }
    }
    total
}

fn remove_signal(app: &App, plugin: &str, id: u64) {
    let Some(half) = app.plugins.half(plugin) else { return };
    let name = format!("Diff.custom.{id}.Changed");
    half.signals.borrow_mut().retain(|(_, n), _| n != &name);
    half.recompute_signal_mask(half.adopted_vm.get());
    half.seen.borrow_mut().remove(&name);
}

fn enforce_pending_caps(app: &App, plugin: &str, incoming_bytes: usize) {
    let store = app.kernel.slots.untracked(&CUSTOM_DIFFS);
    let mut pending = store.pending.borrow_mut();
    loop {
        let pend_count = pending.iter().filter(|e| e.plugin == plugin).count();
        let pend_bytes: usize = pending.iter().filter(|e| e.plugin == plugin).map(|e| e.approx_bytes).sum();
        if pend_count < MAX_DOCS_PER_PLUGIN
            && pend_bytes + incoming_bytes <= MAX_RETAINED_BYTES_PER_PLUGIN
        {
            break;
        }
        let Some(idx) = pending.iter().position(|e| e.plugin == plugin) else {
            break;
        };
        let evicted = pending.remove(idx);
        remove_signal(app, plugin, evicted.id);
    }
}

/// Moves any custom diff documents created during a VM turn into `CUSTOM_DIFFS.entries`,
/// enforcing per-plugin document count and retained byte caps.
pub fn flush_pending(app: &mut App) {
    let drained = {
        let mut p = app.kernel.slots.untracked(&CUSTOM_DIFFS).pending.borrow_mut();
        if p.is_empty() {
            return;
        }
        std::mem::take(&mut *p)
    };
    let mut evicted: Vec<(String, u64)> = Vec::new();
    {
        let store = app.kernel.slots.get_mut(&CUSTOM_DIFFS);
        for entry in drained {
            let owner = entry.plugin.clone();
            loop {
                let owned_count = store.entries.values().filter(|e| e.plugin == owner).count();
                let owned_bytes: usize = store.entries.values().filter(|e| e.plugin == owner).map(|e| e.approx_bytes).sum();
                if owned_count < MAX_DOCS_PER_PLUGIN
                    && owned_bytes + entry.approx_bytes <= MAX_RETAINED_BYTES_PER_PLUGIN
                {
                    break;
                }
                let Some(oldest) = store
                    .entries
                    .values()
                    .filter(|e| e.plugin == owner)
                    .map(|e| e.id)
                    .min()
                else {
                    break;
                };
                store.entries.remove(&oldest);
                evicted.push((owner.clone(), oldest));
            }
            store.entries.insert(entry.id, entry);
        }
    }
    for (owner, id) in evicted {
        remove_signal(app, &owner, id);
    }
}

/// Reaps custom diff documents owned by `plugin` whose VM id differs from `keep_vm`.
pub fn reap_plugin(app: &mut App, plugin: &str, keep_vm: Option<u64>) {
    let mut removed_ids = Vec::new();
    {
        let mut pending = app.kernel.slots.untracked(&CUSTOM_DIFFS).pending.borrow_mut();
        pending.retain(|e| {
            let keep = e.plugin != plugin || Some(e.vm) == keep_vm;
            if !keep {
                removed_ids.push(e.id);
            }
            keep
        });
    }
    let has_any = app
        .kernel
        .slots
        .untracked(&CUSTOM_DIFFS)
        .entries
        .values()
        .any(|e| e.plugin == plugin && Some(e.vm) != keep_vm);
    if has_any {
        app.kernel.slots.get_mut(&CUSTOM_DIFFS).entries.retain(|_, e| {
            let keep = e.plugin != plugin || Some(e.vm) == keep_vm;
            if !keep {
                removed_ids.push(e.id);
            }
            keep
        });
    }
    for id in removed_ids {
        remove_signal(app, plugin, id);
    }
}

pub fn focus_path(app: &mut App, plugin: &str, id: u64, path: &str) {
    flush_pending(app);
    if let Some(entry) = app.kernel.slots.get_mut(&CUSTOM_DIFFS).entries.get_mut(&id)
        && entry.plugin == plugin
        && let Some(idx) = entry.diffs.file_index(path)
    {
        entry.active_path = Some(path.to_owned());
        entry.diffs.show_only(Some(idx));
        entry.stamp += 1;
    }
}

pub fn close_doc(app: &mut App, plugin: &str, id: u64) {
    let mut removed = false;
    {
        let mut pending = app.kernel.slots.untracked(&CUSTOM_DIFFS).pending.borrow_mut();
        let before = pending.len();
        pending.retain(|e| !(e.id == id && e.plugin == plugin));
        removed |= pending.len() != before;
    }
    if app
        .kernel
        .slots
        .untracked(&CUSTOM_DIFFS)
        .entries
        .get(&id)
        .is_some_and(|e| e.plugin == plugin)
    {
        app.kernel.slots.get_mut(&CUSTOM_DIFFS).entries.remove(&id);
        removed = true;
    }
    if removed {
        remove_signal(app, plugin, id);
    }
}

/// Dependency version for `Dep::CustomDiff(id)`.
pub fn version(app: &App, id: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    let store = app.kernel.slots.get(&CUSTOM_DIFFS);
    if let Some(e) = store.entries.get(&id) {
        (
            e.stamp,
            e.diffs.keys_rev(),
            e.diffs.rev(),
            e.diffs.mode() == DiffMode::Split,
            e.diffs.expand_mode() == ExpandMode::Expand,
            e.diffs.only(),
            e.diffs.sticky(),
            e.active_path.as_deref(),
        )
            .hash(&mut h);
    } else if let Some(e) = store.pending.borrow().iter().find(|e| e.id == id) {
        (e.stamp, e.active_path.as_deref()).hash(&mut h);
    }
    h.finish()
}

/// Returns a hash of all custom diffs' stamps for `plugin_watched_stamp` when subscribed.
pub fn watched_stamp(app: &App) -> u64 {
    use std::hash::{Hash, Hasher};
    let slots = &app.kernel.slots;
    let store = slots.untracked(&CUSTOM_DIFFS);
    let mut acc = slots.version(&CUSTOM_DIFFS);
    for (id, e) in &store.entries {
        let mut h = std::hash::DefaultHasher::new();
        (
            *id,
            e.stamp,
            e.diffs.keys_rev(),
            e.diffs.rev(),
            e.diffs.mode() == DiffMode::Split,
            e.diffs.expand_mode() == ExpandMode::Expand,
            e.diffs.only(),
            e.diffs.sticky(),
            e.active_path.as_deref(),
        )
            .hash(&mut h);
        acc ^= h.finish();
    }
    acc
}

/// Dependency version for `FileTreeModel:Version`, returning `0` and skipping `Dep::CustomDiff`
/// when `id` does not belong to `plugin`.
pub fn version_owned(app: &App, plugin: &str, id: u64) -> u64 {
    if with_owned_entry(app, plugin, id, |_| ()).is_none() {
        return 0;
    }
    cx::read(Dep::CustomDiff(id));
    version(app, id)
}

/// File paths of custom diff `id` if owned by `plugin`, or `None` when unowned/closed.
pub fn file_paths_owned(app: &App, plugin: &str, id: u64) -> Option<Vec<String>> {
    with_owned_entry(app, plugin, id, |e| {
        e.diffs.files().iter().map(|f| f.path().to_owned()).collect()
    })
}

/// File paths of custom diff `id` owned by `plugin` (for `ui.fileTree`).
pub fn file_paths(app: &App, plugin: &str, id: u64) -> Vec<String> {
    file_paths_owned(app, plugin, id).unwrap_or_default()
}

/// Registers `Diff.FromFiles` and `Diff.FromPatch` on the `Diff` service object.
pub fn register(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let v_files = vmx.clone();
    method(ctx, obj, "FromFiles", move |ctx, args| {
        let data = val_to_data(ctx, arg_val(args, 0))?;
        let items: Vec<CustomDiffFile> = match data {
            Data::Map(m) if m.is_empty() => Vec::new(),
            other => other
                .decode()
                .map_err(|e| JsError::runtime(format!("Diff.FromFiles: {e}")))?,
        };
        if items.len() > MAX_FILES_PER_DOC {
            return Err(JsError::runtime(format!(
                "Diff.FromFiles: at most {MAX_FILES_PER_DOC} files allowed (got {})",
                items.len()
            )));
        }
        let mut total_bytes = 0usize;
        for item in &items {
            let b_len = item.before.as_deref().map_or(0, str::len);
            let a_len = item.after.as_deref().map_or(0, str::len);
            let file_bytes = b_len.saturating_add(a_len).saturating_add(item.path.len());
            if file_bytes > MAX_BYTES_PER_FILE {
                return Err(JsError::runtime(format!(
                    "Diff.FromFiles: file {:?} exceeds {} KiB limit",
                    item.path,
                    MAX_BYTES_PER_FILE / 1024
                )));
            }
            let b_lines = item.before.as_deref().map_or(0, |s| s.lines().count());
            let a_lines = item.after.as_deref().map_or(0, |s| s.lines().count());
            if b_lines > MAX_LINES_PER_FILE || a_lines > MAX_LINES_PER_FILE {
                return Err(JsError::runtime(format!(
                    "Diff.FromFiles: file {:?} exceeds {MAX_LINES_PER_FILE} line limit",
                    item.path
                )));
            }
            total_bytes = total_bytes.saturating_add(file_bytes);
            if total_bytes > MAX_BYTES_PER_CALL {
                return Err(JsError::runtime(format!(
                    "Diff.FromFiles: total payload exceeds {} MiB limit",
                    MAX_BYTES_PER_CALL / (1024 * 1024)
                )));
            }
        }
        let file_diffs: Vec<FileDiff> = items.into_iter().map(file_diff_from_spec).collect();
        let id = create_custom_diff(&v_files, file_diffs, total_bytes)?;
        document(ctx, &v_files, id)
    });
    let v_patch = vmx.clone();
    method(ctx, obj, "FromPatch", move |ctx, args| {
        let patch = arg_str(ctx, args, 0)?;
        if patch.len() > MAX_BYTES_PER_CALL {
            return Err(JsError::runtime(format!(
                "Diff.FromPatch: patch exceeds {} MiB limit",
                MAX_BYTES_PER_CALL / (1024 * 1024)
            )));
        }
        let patch_bytes = patch.len();
        let file_diffs = rune_kit::diff::parse(&patch);
        if file_diffs.len() > MAX_FILES_PER_DOC {
            return Err(JsError::runtime(format!(
                "Diff.FromPatch: at most {MAX_FILES_PER_DOC} files allowed (got {})",
                file_diffs.len()
            )));
        }
        for f in &file_diffs {
            let line_count: usize = f.hunks.iter().map(|h| h.lines.len()).sum();
            if line_count > MAX_LINES_PER_FILE {
                return Err(JsError::runtime(format!(
                    "Diff.FromPatch: file {:?} exceeds {MAX_LINES_PER_FILE} line limit",
                    f.path()
                )));
            }
        }
        let id = create_custom_diff(&v_patch, file_diffs, patch_bytes)?;
        document(ctx, &v_patch, id)
    });
    Ok(())
}

fn file_diff_from_spec(item: CustomDiffFile) -> FileDiff {
    let before = item.before.as_deref().unwrap_or("");
    let after = item.after.as_deref().unwrap_or("");
    let status = item.status.unwrap_or_else(|| match (item.before.is_some(), item.after.is_some()) {
        (false, true) => spec::CustomDiffFileStatus::Added,
        (true, false) => spec::CustomDiffFileStatus::Deleted,
        _ => spec::CustomDiffFileStatus::Modified,
    });
    match status {
        spec::CustomDiffFileStatus::Added => FileDiff::between(None, Some(item.path), "", after),
        spec::CustomDiffFileStatus::Deleted => FileDiff::between(Some(item.path), None, before, ""),
        spec::CustomDiffFileStatus::Renamed => {
            let mut f = FileDiff::between(Some(item.path.clone()), Some(item.path), before, after);
            f.status = FileStatus::Renamed;
            f
        }
        spec::CustomDiffFileStatus::Modified => FileDiff::between(Some(item.path.clone()), Some(item.path), before, after),
    }
}

fn create_custom_diff(vmx: &Rc<Vmx>, file_diffs: Vec<FileDiff>, input_bytes: usize) -> JsResult<u64> {
    let id = NEXT_CUSTOM_DIFF_ID.fetch_add(1, Ordering::Relaxed);
    let plugin = vmx.half.id.to_string();
    let vm = vmx.vm.get();
    let parsed_bytes: usize = file_diffs.iter().map(estimate_file_diff_bytes).sum();
    let approx_bytes = input_bytes.max(parsed_bytes).max(256);
    with_app("Diff.FromFiles", |app| {
        enforce_pending_caps(app, &plugin, approx_bytes);
        let mode = app.kernel.slots.get(&crate::review::REVIEW).diff_mode;
        let active_path = file_diffs.first().map(|f| f.path().to_owned());
        let mut diffs = DiffDocState::new(file_diffs);
        diffs.set_mode(mode);
        let entry = CustomDiffEntry {
            plugin,
            vm,
            id,
            diffs,
            active_path,
            stamp: 1,
            approx_bytes,
            applied_props: None,
        };
        app.kernel.slots.untracked(&CUSTOM_DIFFS).pending.borrow_mut().push(entry);
        cx::ask(&vmx.half.id, Request::CustomDiffFlush);
        Ok(())
    })?;
    Ok(id)
}

fn with_owned_entry<R>(app: &App, plugin: &str, id: u64, f: impl FnOnce(&CustomDiffEntry) -> R) -> Option<R> {
    let store = app.kernel.slots.get(&CUSTOM_DIFFS);
    if let Some(e) = store.entries.get(&id) {
        return (e.plugin == plugin).then(|| f(e));
    }
    store.pending.borrow().iter().find(|e| e.id == id && e.plugin == plugin).map(f)
}

fn file_status_str(status: FileStatus) -> &'static str {
    match status {
        FileStatus::Added => "added",
        FileStatus::Deleted => "deleted",
        FileStatus::Renamed => "renamed",
        _ => "modified",
    }
}

fn document(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, id: u64) -> JsResult<Val> {
    let obj = ctx.new_object(16);
    let k_id = ctx.key("customDiffId");
    ctx.obj_set(obj, k_id, Val::from(id as i64));

    let plugin = vmx.half.id.clone();
    let p_tot = plugin.clone();
    method(ctx, obj, "Totals", move |ctx, _| {
        cx::read(Dep::CustomDiff(id));
        let (files, added, removed) = with_app("DiffDocument.Totals", |app| {
            Ok(with_owned_entry(app, &p_tot, id, |e| {
                let mut a = 0usize;
                let mut d = 0usize;
                for f in e.diffs.files() {
                    a = a.saturating_add(f.additions());
                    d = d.saturating_add(f.deletions());
                }
                (e.diffs.files().len(), a, d)
            })
            .unwrap_or((0, 0, 0)))
        })?;
        Ok(data_to_val(
            ctx,
            &map([
                ("files", Data::Integer(files as i64)),
                ("added", Data::Integer(added as i64)),
                ("removed", Data::Integer(removed as i64)),
            ]),
        ))
    });

    let p_files = plugin.clone();
    method(ctx, obj, "Files", move |ctx, _| {
        cx::read(Dep::CustomDiff(id));
        let list = with_app("DiffDocument.Files", |app| {
            Ok(with_owned_entry(app, &p_files, id, |e| {
                e.diffs
                    .files()
                    .iter()
                    .map(|f| {
                        map([
                            ("path", Data::String(f.path().to_owned())),
                            ("status", Data::String(file_status_str(f.status).into())),
                            ("added", Data::Integer(f.additions() as i64)),
                            ("removed", Data::Integer(f.deletions() as i64)),
                        ])
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default())
        })?;
        Ok(data_to_val(ctx, &Data::List(list)))
    });

    method(ctx, obj, "Source", |ctx, _| {
        Ok(ctx.new_str(spec::DiffSource::Custom.as_str()))
    });
    method(ctx, obj, "Sources", |ctx, _| Ok(ctx.new_array(0)));
    method(ctx, obj, "Status", |ctx, _| Ok(ctx.new_str("ready")));
    method(ctx, obj, "Error", |_, _| Ok(Val::NULL));
    method(ctx, obj, "Loading", |_, _| Ok(Val::bool(false)));

    let p_ver = plugin.clone();
    method(ctx, obj, "Version", move |_, _| {
        cx::read(Dep::CustomDiff(id));
        let v = with_app("DiffDocument.Version", |app| {
            Ok(with_owned_entry(app, &p_ver, id, |e| e.stamp).unwrap_or(0) as f64)
        })?;
        Ok(Val::num(v))
    });

    let p_act = plugin.clone();
    method(ctx, obj, "Active", move |ctx, _| {
        cx::read(Dep::CustomDiff(id));
        let active = with_app("DiffDocument.Active", |app| {
            Ok(with_owned_entry(app, &p_act, id, |e| e.active_path.clone()).flatten())
        })?;
        Ok(opt_str_val(ctx, active.as_deref()))
    });

    let p_foc = plugin.clone();
    method(ctx, obj, "Focus", move |ctx, args| {
        let path = arg_str(ctx, args, 0)?;
        cx::ask(&p_foc, Request::CustomDiffFocus { id, path });
        Ok(Val::UNDEFINED)
    });

    method(ctx, obj, "SetSource", |ctx, args| {
        let _source = arg_str(ctx, args, 0)?;
        let _message = arg_opt_str(ctx, args, 1)?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Retry", |_, _| Ok(Val::UNDEFINED));

    method(ctx, obj, "Tree", move |ctx, _| {
        Ok(super::tree::make_model(ctx, super::tree::TreeKind::CustomDiff { id }, None))
    });

    let p_close = plugin;
    method(ctx, obj, "Close", move |_, _| {
        cx::ask(&p_close, Request::CustomDiffClose(id));
        Ok(Val::UNDEFINED)
    });

    let changed = signal(ctx, vmx, &format!("Diff.custom.{id}.Changed"))?;
    let k_changed = ctx.key("Changed");
    ctx.obj_set(obj, k_changed, changed);
    Ok(obj)
}

/// Renders a custom in-memory `DiffDocument` inside `ui.diffView`, verifying plugin ownership
/// and syncing only explicit prop changes without clobbering `DiffDocument:Focus`.
pub fn view(app: &App, a: &mut NodeArgs, id: u64, plugin: Option<&str>) -> Result<El, String> {
    let Some(plugin) = plugin else {
        return Err("ui.diffView: custom diff requires an owning plugin render context".into());
    };
    cx::read(Dep::CustomDiff(id));
    let pal = p(a);
    let mode_prop = a.string("mode").map(|m| if m == "unified" { DiffMode::Unified } else { DiffMode::Split });
    let expand_prop = a.get("expand").is_some().then(|| if a.flag("expand") { ExpandMode::Expand } else { ExpandMode::Collapse });
    let file_prop = a.string("file").map(str::to_owned);
    let wanted: AppliedProps = (mode_prop, expand_prop, file_prop.clone());

    let store = app.kernel.slots.get(&CUSTOM_DIFFS);
    let owned_in_entries = store.entries.get(&id).filter(|e| e.plugin == plugin);
    let in_pending = owned_in_entries.is_none()
        && store.pending.borrow().iter().any(|e| e.id == id && e.plugin == plugin);
    if owned_in_entries.is_none() && !in_pending {
        return Err("ui.diffView: custom diff handle is closed or belongs to another plugin".into());
    }
    let needs_sync = in_pending
        || owned_in_entries.is_some_and(|e| e.applied_props.as_ref() != Some(&wanted));
    if needs_sync {
        let owner = plugin.to_owned();
        app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            flush_pending(s);
            if let Some(e) = s.kernel.slots.get_mut(&CUSTOM_DIFFS).entries.get_mut(&id)
                && e.plugin == owner
            {
                let mut mutated = false;
                if let Some(mode) = mode_prop
                    && e.diffs.mode() != mode
                {
                    e.diffs.set_mode(mode);
                    mutated = true;
                }
                if let Some(expand) = expand_prop
                    && e.diffs.expand_mode() != expand
                {
                    e.diffs.set_expand_mode(expand);
                    mutated = true;
                }
                if let Some(path) = file_prop.as_deref()
                    && let Some(idx) = e.diffs.file_index(path)
                {
                    if e.diffs.only() != Some(idx) {
                        e.diffs.show_only(Some(idx));
                        mutated = true;
                    }
                    if e.active_path.as_deref() != Some(path) {
                        e.active_path = Some(path.to_owned());
                        mutated = true;
                    }
                } else if file_prop.is_none()
                    && e.applied_props.as_ref().is_some_and(|(_, _, prev)| prev.is_some())
                {
                    e.diffs.show_only(None);
                    mutated = true;
                }
                e.applied_props = Some(wanted);
                if mutated {
                    e.stamp += 1;
                }
            }
        }));
    }
    let owner_r = plugin.to_owned();
    let owner_w = plugin.to_owned();
    let viewer = DiffViewer::new(
        format!("custom-diff-{id}"),
        move |s: &App| {
            let st = s.kernel.slots.get(&CUSTOM_DIFFS);
            st.entries.get(&id).filter(|e| e.plugin == owner_r).map_or(&st.empty, |e| &e.diffs)
        },
        move |s: &mut App| {
            let st = s.kernel.slots.get_mut(&CUSTOM_DIFFS);
            match st.entries.get_mut(&id).filter(|e| e.plugin == owner_w) {
                Some(e) => &mut e.diffs,
                None => &mut st.empty,
            }
        },
    )
    .build(app, &pal);
    Ok(col().w_full().grow(1.0).min_h(0.0).child(viewer))
}
