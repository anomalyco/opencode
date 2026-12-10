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

pub(super) use self::create::{from_files_spec, from_patch_spec};
pub use self::render::view;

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

fn remove_signal(app: &App, plugin: &str, id: u64) {
    let Some(half) = app.plugins.half(plugin) else { return };
    let name = format!("Diff.custom.{id}.Changed");
    let before = half.signals.borrow().len();
    half.signals.borrow_mut().retain(|(_, n), _| n != &name);
    if half.signals.borrow().len() != before {
        crate::plugin_host::bump_signal_epoch();
    }
    half.recompute_signal_mask(half.adopted_vm.get());
    half.seen.borrow_mut().remove(&name);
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

fn with_owned_entry<R>(app: &App, plugin: &str, id: u64, f: impl FnOnce(&CustomDiffEntry) -> R) -> Option<R> {
    let store = app.kernel.slots.get(&CUSTOM_DIFFS);
    if let Some(e) = store.entries.get(&id) {
        return (e.plugin == plugin).then(|| f(e));
    }
    store.pending.borrow().iter().find(|e| e.id == id && e.plugin == plugin).map(f)
}
