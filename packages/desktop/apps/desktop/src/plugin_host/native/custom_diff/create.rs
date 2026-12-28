//! Creates plugin-owned custom diff documents for `Diff.FromFiles` and `Diff.FromPatch`,
//! enforcing the per-call, per-file and per-plugin size caps.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_plugin_runtime::js::{HostCtx, JsError, JsResult, Val};
use opencode_plugin_spec as spec;
use rune_kit::diff::{FileDiff, FileStatus};

use super::document::document;
use super::{
    CUSTOM_DIFFS, CustomDiffEntry, MAX_DOCS_PER_PLUGIN, MAX_RETAINED_BYTES_PER_PLUGIN,
    drop_entries_off_ui, remove_signal, shrink_pending_vec,
};
use crate::App;
use crate::code_view::DiffDocState;
use super::super::super::cx::{self, Request};
use super::super::super::services::with_app;
use super::super::super::vm::Vmx;

static NEXT_CUSTOM_DIFF_ID: AtomicU64 = AtomicU64::new(1);

const MAX_FILES_PER_DOC: usize = 64;
const MAX_BYTES_PER_FILE: usize = 512 * 1024;
const MAX_LINES_PER_FILE: usize = 10_000;
const MAX_BYTES_PER_CALL: usize = 2 * 1024 * 1024;

fn estimate_file_diff_bytes(f: &FileDiff) -> usize {
    let mut total = f.path().len().saturating_add(128);
    for h in &f.hunks {
        total = total.saturating_add(h.lines.len().saturating_mul(32));
        for l in &h.lines { total = total.saturating_add(l.text.len()); }
    }
    total
}

fn enforce_pending_caps(app: &App, plugin: &str, incoming_bytes: usize) -> Result<(), JsError> {
    if incoming_bytes > MAX_RETAINED_BYTES_PER_PLUGIN {
        return Err(JsError::runtime("custom diff plugin limit exceeded"));
    }
    // `with_app` only grants `&App`, and `render::view` borrows `&DiffDocState` directly from
    // `store.entries`, so stored entries cannot be removed here. Bound `store.pending` alone so
    // same-turn docs are not evicted before older stored docs and steady-state plugins keep
    // working without calling `Close()`; `flush_pending` evicts the oldest `store.entries`
    // entries (lowest `id`, dropped off-UI) when draining `pending` with `&mut App`.
    let store = app.kernel.slots.untracked(&CUSTOM_DIFFS);
    let mut evicted: Vec<CustomDiffEntry> = Vec::new();
    let mut evicted_ids: Vec<u64> = Vec::new();
    {
        let mut pending = store.pending.borrow_mut();
        let (mut pend_count, mut pend_bytes) = pending
            .iter()
            .filter(|e| e.plugin == plugin)
            .fold((0usize, 0usize), |(c, b), e| (c + 1, b.saturating_add(e.approx_bytes)));
        while pend_count >= MAX_DOCS_PER_PLUGIN
            || pend_bytes.saturating_add(incoming_bytes) > MAX_RETAINED_BYTES_PER_PLUGIN
        {
            let Some(idx) = pending
                .iter()
                .enumerate()
                .filter(|(_, e)| e.plugin == plugin)
                .min_by_key(|(_, e)| e.id)
                .map(|(i, _)| i)
            else {
                break;
            };
            let old = pending.remove(idx);
            pend_count -= 1;
            pend_bytes = pend_bytes.saturating_sub(old.approx_bytes);
            evicted_ids.push(old.id);
            evicted.push(old);
        }
        if !evicted.is_empty() {
            shrink_pending_vec(&mut pending);
        }
    }
    drop_entries_off_ui(evicted);
    for id in evicted_ids {
        remove_signal(app, plugin, id);
    }
    Ok(())
}

/// Contract-bound body of `Diff.FromFiles(files)`.
pub(in super::super) fn from_files_spec(
    ctx: &mut HostCtx<'_>,
    vmx: &Rc<Vmx>,
    items: Vec<spec::CustomDiffFile>,
) -> JsResult<Val> {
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
    let id = create_custom_diff(vmx, file_diffs, total_bytes)?;
    document(ctx, vmx, id)
}

pub(in super::super) fn from_patch_spec(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, patch: String) -> JsResult<Val> {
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
    let mut total_parsed_bytes = 0usize;
    for f in &file_diffs {
        let line_count: usize = f.hunks.iter().map(|h| h.lines.len()).sum();
        if line_count > MAX_LINES_PER_FILE {
            return Err(JsError::runtime(format!(
                "Diff.FromPatch: file {:?} exceeds {MAX_LINES_PER_FILE} line limit",
                f.path()
            )));
        }
        let file_bytes = estimate_file_diff_bytes(f);
        if file_bytes > MAX_BYTES_PER_CALL {
            return Err(JsError::runtime(format!(
                "Diff.FromPatch: parsed file {:?} exceeds {} MiB limit",
                f.path(),
                MAX_BYTES_PER_CALL / (1024 * 1024)
            )));
        }
        total_parsed_bytes = total_parsed_bytes.saturating_add(file_bytes);
        if total_parsed_bytes > MAX_RETAINED_BYTES_PER_PLUGIN {
            return Err(JsError::runtime(format!(
                "Diff.FromPatch: parsed patch exceeds {} MiB limit",
                MAX_RETAINED_BYTES_PER_PLUGIN / (1024 * 1024)
            )));
        }
    }
    let id = create_custom_diff(vmx, file_diffs, patch_bytes)?;
    document(ctx, vmx, id)
}

fn file_diff_from_spec(item: spec::CustomDiffFile) -> FileDiff {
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
    with_app("Diff.FromFiles", |app| {
        if let Some(m) = crate::files::split::ready_module(app) {
            (m.custom_diff_create)(app, plugin, vm, id, file_diffs, input_bytes).map_err(JsError::runtime)?;
            cx::ask(&vmx.half.id, Request::CustomDiffFlush);
            return Ok(());
        }
        let parsed_bytes: usize = file_diffs.iter().fold(0usize, |acc, f| acc.saturating_add(estimate_file_diff_bytes(f)));
        let approx_bytes = input_bytes.max(parsed_bytes).max(256);
        let active_path = file_diffs.first().map(|f| f.path().to_owned());
        crate::files::split::insert_pending_custom_diff(
            app,
            crate::files::split::PendingCustomDiff {
                id, plugin, vm, file_diffs, active_path, focused_path: None, input_bytes, approx_bytes, stamp: 1,
            },
        )
        .map_err(JsError::runtime)
    })?;
    Ok(id)
}

pub(crate) fn create_impl(
    app: &App,
    plugin: String,
    vm: u64,
    id: u64,
    file_diffs: Vec<FileDiff>,
    input_bytes: usize,
) -> Result<(), String> {
    let parsed_bytes: usize = file_diffs.iter().fold(0usize, |acc, f| acc.saturating_add(estimate_file_diff_bytes(f)));
    let approx_bytes = input_bytes.max(parsed_bytes).max(256);
    enforce_pending_caps(app, &plugin, approx_bytes).map_err(|e| e.to_string())?;
    let mode = app.kernel.slots.get(&crate::review::REVIEW).diff_mode;
    let active_path = file_diffs.first().map(|f| f.path().to_owned());
    let mut diffs = DiffDocState::new(file_diffs);
    diffs.set_mode(mode);
    app.kernel.slots.untracked(&CUSTOM_DIFFS).pending.borrow_mut().push(CustomDiffEntry {
        plugin, vm, id, diffs, active_path, stamp: 1, approx_bytes, applied_props: None,
    });
    Ok(())
}
