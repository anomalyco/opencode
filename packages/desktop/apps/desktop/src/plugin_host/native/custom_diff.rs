//! Custom in-memory `DiffDocument`s created via `Diff:FromFiles` and `Diff:FromPatch`,
//! rendered natively inside `ui.diffView` using `opencode_code_view::DiffViewer` and reaped on
//! plugin reload or stop.

use std::cell::RefCell;

use opencode_kernel::Slot;
use rune_kit::diff::DiffMode;
use rustc_hash::FxHashMap;

use super::super::cx::{self, Dep};
use crate::App;
use crate::code_view::{DiffDocState, ExpandMode};

mod create;
mod document;
mod render;

pub(crate) use self::create::create_impl;
pub(super) use self::create::{from_files_spec, from_patch_spec};
pub use self::render::view;
pub(crate) use self::render::render_impl;

const MAX_DOCS_PER_PLUGIN: usize = 64;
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
    pub entries: FxHashMap<u64, CustomDiffEntry>,
    /// Newly created entries waiting for `flush_pending` at the end of the VM turn.
    pub pending: RefCell<Vec<CustomDiffEntry>>,
    pub empty: DiffDocState,
}

/// Kernel-registered slot owning all plugin-created custom diff documents.
pub(crate) static CUSTOM_DIFFS: Slot<CustomDiffStore> = Slot::new();

impl CustomDiffStore {
    /// Approximate heap bytes retained by all active and pending custom plugin diff documents.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        fn entry_bytes(e: &CustomDiffEntry, seen: &mut std::collections::HashSet<usize>) -> usize {
            let applied = e
                .applied_props
                .as_ref()
                .and_then(|(_, _, p)| p.as_ref())
                .map_or(0, String::capacity);
            e.plugin
                .capacity()
                .saturating_add(e.active_path.as_ref().map_or(0, String::capacity))
                .saturating_add(applied)
                .saturating_add(e.diffs.estimated_bytes_dedup(seen))
        }
        let mut seen = std::collections::HashSet::new();
        let mut total = self
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(u64, CustomDiffEntry)>() + 1)
            .saturating_add(self.empty.estimated_bytes_dedup(&mut seen));
        for e in self.entries.values() {
            total = total.saturating_add(entry_bytes(e, &mut seen));
        }
        if let Ok(pending) = self.pending.try_borrow() {
            total = total.saturating_add(
                pending
                    .capacity()
                    .saturating_mul(std::mem::size_of::<CustomDiffEntry>()),
            );
            for e in pending.iter() {
                total = total.saturating_add(entry_bytes(e, &mut seen));
            }
        }
        total
    }
}

impl CustomDiffEntry {
    fn into_send_drop(self) -> Box<dyn Send + 'static> {
        Box::new((self.plugin, self.active_path, self.diffs.into_send_drop()))
    }
}

pub(super) fn drop_entries_off_ui(entries: Vec<CustomDiffEntry>) {
    if entries.is_empty() {
        return;
    }
    let payloads: Vec<Box<dyn Send + 'static>> =
        entries.into_iter().map(CustomDiffEntry::into_send_drop).collect();
    opencode_code_view::prepared::drop_off_ui(payloads);
}

fn shrink_entries_map(entries: &mut FxHashMap<u64, CustomDiffEntry>) {
    if entries.is_empty() {
        entries.shrink_to_fit();
    } else if entries.capacity() > entries.len().max(4).saturating_mul(2) {
        let len = entries.len();
        entries.shrink_to(len);
    }
}

pub(super) fn shrink_pending_vec(pending: &mut Vec<CustomDiffEntry>) {
    if pending.is_empty() {
        pending.shrink_to_fit();
    } else if pending.capacity() > pending.len().max(4).saturating_mul(2) {
        let len = pending.len();
        pending.shrink_to(len);
    }
}

fn remove_signal(app: &App, plugin: &str, id: u64) {
    let Some(half) = app.plugins.half(plugin) else { return };
    let name = format!("Diff.custom.{id}.Changed");
    if half.remove_signal_all_vms(&name) {
        crate::plugin_host::bump_signal_epoch();
    }
    half.recompute_signal_mask(half.adopted_vm.get());
    half.seen.borrow_mut().remove(&name);
}

/// Moves any custom diff documents created during a VM turn into `CUSTOM_DIFFS.entries`,
/// enforcing per-plugin document count and retained byte caps.
pub fn flush_pending(app: &mut App) {
    if let Some(m) = crate::files::split::ready_module(app) { (m.custom_diff_flush)(app); }
}

pub(crate) fn flush_pending_impl(app: &mut App) {
    let drained = {
        let mut p = app.kernel.slots.untracked(&CUSTOM_DIFFS).pending.borrow_mut();
        if p.is_empty() {
            return;
        }
        std::mem::take(&mut *p)
    };
    let mut evicted: Vec<(String, u64)> = Vec::new();
    let mut dropped: Vec<CustomDiffEntry> = Vec::new();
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
                if let Some(old) = store.entries.remove(&oldest) {
                    dropped.push(old);
                }
                evicted.push((owner.clone(), oldest));
            }
            store.entries.insert(entry.id, entry);
        }
        if !dropped.is_empty() {
            shrink_entries_map(&mut store.entries);
        }
    }
    drop_entries_off_ui(dropped);
    for (owner, id) in evicted {
        remove_signal(app, &owner, id);
    }
}

/// Reaps custom diff documents owned by `plugin` whose VM id differs from `keep_vm`.
pub fn reap_plugin(app: &mut App, plugin: &str, keep_vm: Option<u64>) {
    crate::files::split::reap_pending_custom_diffs(app, plugin, keep_vm);
    if let Some(m) = crate::files::split::ready_module(app) { (m.custom_diff_reap)(app, plugin, keep_vm); }
}

pub(crate) fn reap_plugin_impl(app: &mut App, plugin: &str, keep_vm: Option<u64>) {
    let mut removed_ids = Vec::new();
    let mut dropped: Vec<CustomDiffEntry> = Vec::new();
    {
        let mut pending = app.kernel.slots.untracked(&CUSTOM_DIFFS).pending.borrow_mut();
        let mut idx = 0;
        while idx < pending.len() {
            let keep = pending[idx].plugin != plugin || Some(pending[idx].vm) == keep_vm;
            if keep {
                idx += 1;
            } else {
                let old = pending.swap_remove(idx);
                removed_ids.push(old.id);
                dropped.push(old);
            }
        }
        shrink_pending_vec(&mut pending);
    }
    let matching_ids: Vec<u64> = app
        .kernel
        .slots
        .untracked(&CUSTOM_DIFFS)
        .entries
        .values()
        .filter(|e| e.plugin == plugin && Some(e.vm) != keep_vm)
        .map(|e| e.id)
        .collect();
    if !matching_ids.is_empty() {
        let entries = &mut app.kernel.slots.get_mut(&CUSTOM_DIFFS).entries;
        for id in matching_ids {
            if let Some(old) = entries.remove(&id) {
                removed_ids.push(id);
                dropped.push(old);
            }
        }
        shrink_entries_map(entries);
    }
    drop_entries_off_ui(dropped);
    for id in removed_ids {
        remove_signal(app, plugin, id);
    }
}

pub fn focus_path(app: &mut App, plugin: &str, id: u64, path: &str) {
    crate::files::split::custom_diff_focus(app, plugin, id, path);
}

pub(crate) fn focus_path_impl(app: &mut App, plugin: &str, id: u64, path: &str) {
    flush_pending_impl(app);
    let Some(idx) = app
        .kernel
        .slots
        .untracked(&CUSTOM_DIFFS)
        .entries
        .get(&id)
        .filter(|e| e.plugin == plugin)
        .and_then(|e| e.diffs.file_index(path))
    else {
        return;
    };
    if let Some(entry) = app.kernel.slots.get_mut(&CUSTOM_DIFFS).entries.get_mut(&id) {
        entry.active_path = Some(path.to_owned());
        entry.diffs.show_only(Some(idx));
        entry.stamp += 1;
    }
}

pub fn close_doc(app: &mut App, plugin: &str, id: u64) {
    crate::files::split::close_pending_custom_diff(app, plugin, id);
    if let Some(m) = crate::files::split::ready_module(app) { (m.custom_diff_close)(app, plugin, id); }
}

pub(crate) fn close_doc_impl(app: &mut App, plugin: &str, id: u64) {
    let mut dropped: Vec<CustomDiffEntry> = Vec::new();
    {
        let mut pending = app.kernel.slots.untracked(&CUSTOM_DIFFS).pending.borrow_mut();
        let mut idx = 0;
        while idx < pending.len() {
            if pending[idx].id == id && pending[idx].plugin == plugin {
                dropped.push(pending.swap_remove(idx));
            } else {
                idx += 1;
            }
        }
        shrink_pending_vec(&mut pending);
    }
    if app
        .kernel
        .slots
        .untracked(&CUSTOM_DIFFS)
        .entries
        .get(&id)
        .is_some_and(|e| e.plugin == plugin)
    {
        let entries = &mut app.kernel.slots.get_mut(&CUSTOM_DIFFS).entries;
        if let Some(old) = entries.remove(&id) {
            dropped.push(old);
        }
        shrink_entries_map(entries);
    }
    let removed = !dropped.is_empty();
    drop_entries_off_ui(dropped);
    if removed {
        remove_signal(app, plugin, id);
    }
}

/// Dependency version for `Dep::CustomDiff(id)`.
pub fn version(app: &App, id: u64) -> u64 {
    crate::files::split::ready_module(app).map_or_else(|| crate::files::split::pending_custom_diff_version(app, id), |m| (m.custom_diff_version)(app, id))
}

pub(crate) fn version_impl(app: &App, id: u64) -> u64 {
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
            e.diffs.sticky_file(),
            e.active_path.as_deref(),
        )
            .hash(&mut h);
    } else {
        let pending = store.pending.borrow();
        if let Some(e) = pending.iter().find(|e| e.id == id) {
            (e.stamp, e.active_path.as_deref()).hash(&mut h);
        }
    }
    h.finish()
}

/// Returns a hash of all custom diffs' stamps for `plugin_watched_stamp` when subscribed.
pub fn watched_stamp(app: &App) -> u64 {
    crate::files::split::ready_module(app).map_or_else(|| crate::files::split::pending_custom_diff_watched_stamp(app), |m| (m.custom_diff_watched_stamp)(app))
}

pub(crate) fn watched_stamp_impl(app: &App) -> u64 {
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
            e.diffs.sticky_file(),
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
    let owned = crate::files::split::ready_module(app).map_or_else(|| crate::files::split::has_pending_custom_diff(app, plugin, id), |m| (m.custom_diff_is_owned)(app, plugin, id));
    if !owned {
        return 0;
    }
    cx::read(Dep::CustomDiff(id));
    version(app, id)
}

pub(crate) fn is_owned_impl(app: &App, plugin: &str, id: u64) -> bool {
    with_owned_entry(app, plugin, id, |_| ()).is_some()
}

pub fn file_paths_owned(app: &App, plugin: &str, id: u64) -> Option<Vec<String>> {
    crate::files::split::ready_module(app).map_or_else(|| crate::files::split::pending_custom_diff_paths(app, plugin, id), |m| (m.custom_diff_file_paths_owned)(app, plugin, id))
}

pub(crate) fn file_paths_owned_impl(app: &App, plugin: &str, id: u64) -> Option<Vec<String>> {
    with_owned_entry(app, plugin, id, |e| e.diffs.files().iter().map(|f| f.path().to_owned()).collect())
}

pub(crate) fn totals_impl(app: &App, plugin: &str, id: u64) -> (usize, usize, usize) {
    with_owned_entry(app, plugin, id, |e| {
        let (mut a, mut d) = (0usize, 0usize);
        for f in e.diffs.files() { a = a.saturating_add(f.additions()); d = d.saturating_add(f.deletions()); }
        (e.diffs.files().len(), a, d)
    }).unwrap_or((0, 0, 0))
}

pub(crate) fn files_impl(app: &App, plugin: &str, id: u64) -> Vec<crate::files::split::CustomDiffFileRow> {
    with_owned_entry(app, plugin, id, |e| {
        e.diffs.files().iter().map(|f| crate::files::split::CustomDiffFileRow {
            path: f.path().to_owned(), status: f.status, additions: f.additions(), deletions: f.deletions(),
        }).collect()
    }).unwrap_or_default()
}

/// JS-safe `DiffDocument.Version` for custom diffs, including row-key and view-mode state so
/// `view.Memo` rebuilds `ui.diffView` when files collapse, expand, or switch mode. Omits
/// `sticky_file` and `rev` so scrolling and hover updates do not invalidate the memo.
pub(crate) fn stamp_impl(app: &App, plugin: &str, id: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    with_owned_entry(app, plugin, id, |e| {
        let mut h = std::hash::DefaultHasher::new();
        (
            e.stamp,
            e.diffs.keys_rev(),
            e.diffs.mode() == DiffMode::Split,
            e.diffs.expand_mode() == ExpandMode::Expand,
            e.diffs.only(),
        )
            .hash(&mut h);
        (h.finish() >> 11).max(1)
    })
    .unwrap_or(0)
}

pub(crate) fn active_path_impl(app: &App, plugin: &str, id: u64) -> Option<String> {
    with_owned_entry(app, plugin, id, |e| e.active_path.clone()).flatten()
}

/// File paths of custom diff `id` owned by `plugin` (for `ui.fileTree`).
pub fn file_paths(app: &App, plugin: &str, id: u64) -> Vec<String> {
    file_paths_owned(app, plugin, id).unwrap_or_default()
}

fn with_owned_entry<R>(app: &App, plugin: &str, id: u64, f: impl FnOnce(&CustomDiffEntry) -> R) -> Option<R> {
    let store = app.kernel.slots.get(&CUSTOM_DIFFS);
    if let Some(e) = store.entries.get(&id) {
        return (e.plugin == plugin).then(|| f(e));
    }
    store.pending.borrow().iter().find(|e| e.id == id && e.plugin == plugin).map(f)
}
