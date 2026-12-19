//! Synchronous, bounded pending custom-diff buffer held while `workspace_code` downloads.
//!
//! Enforces the exact 64-document / 16-MiB per-plugin cap synchronously inside `Diff.FromFiles`
//! / `Diff.FromPatch` (no `app.later` race with immediate `Close()` or plugin reap) and preserves
//! accurate metadata (`Totals`, `Files`, `Version`, `Active`) while reporting `"loading"` (or
//! `"error"` when the split load failed) until materialized inside `CUSTOM_DIFFS`.

use std::cell::RefCell;

use rune_kit::diff::FileDiff;

use super::{CustomDiffFileRow, WORKSPACE_CODE_SPLIT};
use crate::App;

const MAX_DOCS_PER_PLUGIN: usize = 64;
const MAX_RETAINED_BYTES_PER_PLUGIN: usize = 16 * 1024 * 1024;

/// Queued `Diff.FromFiles` / `Diff.FromPatch` payload buffered while `workspace_code` downloads.
pub(crate) struct PendingCustomDiff {
    pub(crate) id: u64,
    pub(crate) plugin: String,
    pub(crate) vm: u64,
    pub(crate) file_diffs: Vec<FileDiff>,
    pub(crate) active_path: Option<String>,
    pub(crate) focused_path: Option<String>,
    pub(crate) input_bytes: usize,
    pub(crate) approx_bytes: usize,
    pub(crate) stamp: u64,
}

#[derive(Default)]
pub(super) struct PendingCustomDiffStore {
    entries: RefCell<Vec<PendingCustomDiff>>,
    /// Handles whose pending payload was discarded when `workspace_code` failed to load:
    /// `(plugin, id, vm)`, capped at `MAX_DOCS_PER_PLUGIN` per plugin so retries never report them `"ready"`.
    failed: RefCell<Vec<(String, u64, u64)>>,
}

impl PendingCustomDiffStore {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.borrow().is_empty()
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) fn take_all(&self) -> Vec<PendingCustomDiff> {
        std::mem::take(&mut *self.entries.borrow_mut())
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) fn mark_all_failed(&self) {
        let dropped = std::mem::take(&mut *self.entries.borrow_mut());
        if dropped.is_empty() { return; }
        let mut failed = self.failed.borrow_mut();
        for item in dropped {
            failed.retain(|(p, id, _)| !(p == &item.plugin && *id == item.id));
            while failed.iter().filter(|(p, _, _)| p == &item.plugin).count() >= MAX_DOCS_PER_PLUGIN {
                if let Some(idx) = failed.iter().position(|(p, _, _)| p == &item.plugin) {
                    failed.remove(idx);
                } else {
                    break;
                }
            }
            failed.push((item.plugin, item.id, item.vm));
        }
    }
}

pub(crate) fn is_failed_custom_diff(app: &App, plugin: &str, id: u64) -> bool {
    app.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT).is_some_and(|st| {
        st.pending_custom_diffs.failed.borrow().iter().any(|(p, i, _)| p == plugin && *i == id)
    })
}

fn clear_failed_entry(app: &App, mut drop_if: impl FnMut(&str, u64, u64) -> bool) {
    let Some(st) = app.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT) else { return; };
    let mut failed = st.pending_custom_diffs.failed.borrow_mut();
    let before = failed.len();
    failed.retain(|(p, id, vm)| !drop_if(p, *id, *vm));
    if failed.len() != before && failed.is_empty() { failed.shrink_to_fit(); }
}

/// Renders an explicit themed error state for a custom diff handle discarded on split-load failure.
pub(crate) fn render_custom_diff_failed(p: &session_view::palette::Pal, id: u64) -> rune::El {
    use opencode_ui::virtual_key::with_u64_key;
    use rune::{col, text};
    with_u64_key("custom-diff-failed-", id, |k| col().key(k))
        .w_full().h_full().grow(1.0).shrink().min_h(0.0).center().padding(16.0).fill(p.bg_base)
        .child(
            col().w_full().max_w(360.0).padding(18.0).gap(8.0).radius(10.0).fill(p.layer1).border(0.5, p.border_muted)
                .child(text("Couldn't load Diff").font(crate::widgets::BODY_MED).color(p.text).wrap().w_full())
                .child(text("This diff could not be loaded. Recreate or reopen it to try again.").font(crate::widgets::BODY).color(p.muted).wrap().w_full()),
        )
}

fn shrink_slack(entries: &mut Vec<PendingCustomDiff>) {
    if entries.is_empty() {
        entries.shrink_to_fit();
    } else if entries.capacity() > entries.len().max(4).saturating_mul(2) {
        let len = entries.len();
        entries.shrink_to(len);
    }
}

fn remove_signal(app: &App, plugin: &str, id: u64) {
    let Some(half) = rune::Tracked::untracked(&app.plugins).half(plugin) else { return; };
    let name = format!("Diff.custom.{id}.Changed");
    if half.remove_signal_all_vms(&name) {
        crate::plugin_host::bump_signal_epoch();
    }
    half.recompute_signal_mask(half.adopted_vm.get());
    half.seen.borrow_mut().remove(&name);
}

fn with_store<R>(app: &App, f: impl FnOnce(&RefCell<Vec<PendingCustomDiff>>) -> R) -> Option<R> {
    Some(f(&app.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT)?.pending_custom_diffs.entries))
}

/// Inserts a pending custom diff synchronously, enforcing the 64-doc / 16-MiB per-plugin cap.
pub(crate) fn insert_pending_custom_diff(app: &App, item: PendingCustomDiff) -> Result<(), String> {
    if super::is_failed(app) {
        return Err("Diff viewer failed to load; retry or reload".to_owned());
    }
    if item.approx_bytes > MAX_RETAINED_BYTES_PER_PLUGIN {
        return Err("custom diff plugin limit exceeded".to_owned());
    }
    let plugin = item.plugin.clone();
    clear_failed_entry(app, |p, i, _| p == plugin && i == item.id);
    let incoming = item.approx_bytes;
    let evicted_ids = with_store(app, |cell| {
        let mut list = cell.borrow_mut();
        let (mut count, mut bytes) = list
            .iter()
            .filter(|e| e.plugin == plugin)
            .fold((0usize, 0usize), |(c, b), e| (c + 1, b.saturating_add(e.approx_bytes)));
        let mut evicted = Vec::new();
        while count >= MAX_DOCS_PER_PLUGIN || bytes.saturating_add(incoming) > MAX_RETAINED_BYTES_PER_PLUGIN {
            let Some(idx) = list
                .iter()
                .enumerate()
                .filter(|(_, e)| e.plugin == plugin)
                .min_by_key(|(_, e)| e.id)
                .map(|(i, _)| i)
            else {
                break;
            };
            let old = list.remove(idx);
            count -= 1;
            bytes = bytes.saturating_sub(old.approx_bytes);
            evicted.push(old.id);
        }
        list.push(item);
        evicted
    })
    .unwrap_or_default();
    for id in evicted_ids {
        remove_signal(app, &plugin, id);
    }
    // Kick off chunk load asynchronously without retrying infinitely on a failed slot.
    super::request_load_from_render(app, false);
    Ok(())
}

pub(crate) fn reap_pending_custom_diffs(app: &mut App, plugin: &str, keep_vm: Option<u64>) {
    clear_failed_entry(app, |p, _, vm| p == plugin && Some(vm) != keep_vm);
    let removed = with_store(app, |cell| {
        let mut list = cell.borrow_mut();
        let mut out = Vec::new();
        let mut i = 0;
        while i < list.len() {
            if list[i].plugin == plugin && Some(list[i].vm) != keep_vm {
                out.push(list.swap_remove(i).id);
            } else {
                i += 1;
            }
        }
        if !out.is_empty() { shrink_slack(&mut list); }
        out
    })
    .unwrap_or_default();
    for id in removed {
        remove_signal(app, plugin, id);
    }
    super::clear_requested_if_empty(app);
}

pub(crate) fn close_pending_custom_diff(app: &mut App, plugin: &str, id: u64) {
    clear_failed_entry(app, |p, i, _| p == plugin && i == id);
    let removed = with_store(app, |cell| {
        let mut list = cell.borrow_mut();
        let Some(idx) = list.iter().position(|e| e.plugin == plugin && e.id == id) else { return false; };
        list.swap_remove(idx);
        shrink_slack(&mut list);
        true
    })
    .unwrap_or(false);
    if removed {
        remove_signal(app, plugin, id);
        super::clear_requested_if_empty(app);
    }
}

pub(crate) fn focus_pending_custom_diff(app: &App, plugin: &str, id: u64, path: &str) -> bool {
    with_store(app, |cell| {
        let mut list = cell.borrow_mut();
        let Some(e) = list.iter_mut().find(|e| e.plugin == plugin && e.id == id) else { return false; };
        if e.file_diffs.iter().any(|f| f.path() == path) {
            e.active_path = Some(path.to_owned());
            e.focused_path = Some(path.to_owned());
            e.stamp = e.stamp.wrapping_add(1);
        }
        true
    })
    .unwrap_or(false)
}

pub(crate) fn has_pending_custom_diff(app: &App, plugin: &str, id: u64) -> bool {
    with_store(app, |cell| cell.borrow().iter().any(|e| e.plugin == plugin && e.id == id)).unwrap_or(false)
}

pub(crate) fn pending_custom_diff_totals(app: &App, plugin: &str, id: u64) -> Option<(usize, usize, usize)> {
    with_store(app, |cell| {
        let list = cell.borrow();
        let e = list.iter().find(|e| e.plugin == plugin && e.id == id)?;
        let (mut a, mut d) = (0usize, 0usize);
        for f in &e.file_diffs {
            a = a.saturating_add(f.additions());
            d = d.saturating_add(f.deletions());
        }
        Some((e.file_diffs.len(), a, d))
    })
    .flatten()
}

pub(crate) fn pending_custom_diff_files(app: &App, plugin: &str, id: u64) -> Option<Vec<CustomDiffFileRow>> {
    with_store(app, |cell| {
        let list = cell.borrow();
        let e = list.iter().find(|e| e.plugin == plugin && e.id == id)?;
        Some(
            e.file_diffs
                .iter()
                .map(|f| CustomDiffFileRow {
                    path: f.path().to_owned(),
                    status: f.status,
                    additions: f.additions(),
                    deletions: f.deletions(),
                })
                .collect(),
        )
    })
    .flatten()
}

pub(crate) fn pending_custom_diff_paths(app: &App, plugin: &str, id: u64) -> Option<Vec<String>> {
    with_store(app, |cell| {
        let list = cell.borrow();
        let e = list.iter().find(|e| e.plugin == plugin && e.id == id)?;
        Some(e.file_diffs.iter().map(|f| f.path().to_owned()).collect())
    })
    .flatten()
}

pub(crate) fn pending_custom_diff_stamp(app: &App, plugin: &str, id: u64) -> Option<u64> {
    with_store(app, |cell| cell.borrow().iter().find(|e| e.plugin == plugin && e.id == id).map(|e| e.stamp)).flatten()
}

pub(crate) fn pending_custom_diff_active(app: &App, plugin: &str, id: u64) -> Option<Option<String>> {
    with_store(app, |cell| cell.borrow().iter().find(|e| e.plugin == plugin && e.id == id).map(|e| e.active_path.clone())).flatten()
}

pub(crate) fn pending_custom_diff_version(app: &App, id: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    super::split_version(app).hash(&mut h);
    let _ = with_store(app, |cell| {
        if let Some(e) = cell.borrow().iter().find(|e| e.id == id) {
            (e.stamp, e.active_path.as_deref()).hash(&mut h);
        }
    });
    h.finish()
}

pub(crate) fn pending_custom_diff_watched_stamp(app: &App) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut acc = super::split_version(app);
    let _ = with_store(app, |cell| {
        for e in cell.borrow().iter() {
            let mut h = std::hash::DefaultHasher::new();
            (e.id, e.stamp, e.active_path.as_deref()).hash(&mut h);
            acc ^= h.finish();
        }
    });
    acc
}