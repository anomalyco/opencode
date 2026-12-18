//! Hot-reload folder watcher for live non-package plugins plus parent plugin root discovery
//! (`--plugin-hot` / debug builds) so newly added or fixed `plugin.toml` folders adopt on save.

use std::collections::HashSet;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::hot::DirResyncWatcher;

use crate::App;
use crate::plugin_host::runtime::hot;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::runtime::sources;
use crate::plugin_host::{Life, Tier};
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::{services, tasks};

/// Per-window watcher state over parent plugin root directories (`--plugin-hot` / debug).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ScanState {
    #[default]
    Idle,
    Scanning { rescan_pending: bool },
}

#[derive(Default)]
pub struct PluginRootWatcher {
    #[cfg(not(target_arch = "wasm32"))]
    roots: Vec<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    watcher: Option<DirResyncWatcher>,
    #[cfg(not(target_arch = "wasm32"))]
    state: ScanState,
}

pub(crate) fn estimated_bytes(app: &App) -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        0
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_ROOT_WATCHER) else { return 0 };
        let mut total = slot.roots.capacity().saturating_mul(std::mem::size_of::<PathBuf>());
        for r in &slot.roots {
            total = total.saturating_add(r.capacity());
        }
        total
    }
}

/// Kernel state slot for parent plugin-root directory watching (zero `struct App` fields).
pub static PLUGIN_ROOT_WATCHER: opencode_kernel::Slot<PluginRootWatcher> =
    opencode_kernel::Slot::new();

fn hot_enabled() -> bool {
    crate::flag("--plugin-hot") || (cfg!(debug_assertions) && !crate::headless())
}

/// Rebuilds the folder hot-reload watcher keyed by `plugin_id` over only the live non-refused
/// non-package owner of each plugin ID (`Tier::Package` directories—including failed reads—are
/// watched by the coordinator's resync-only watcher in `runtime::sidecar`), and refreshes parent
/// plugin-root directory watching for newly added or previously `Refused` folders.
pub(in crate::plugin_host::runtime) fn refresh_watcher(app: &mut App) {
    if !hot_enabled() {
        app.plugins.watcher = None;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(slot) = app.kernel.slots.try_get_mut(&PLUGIN_ROOT_WATCHER) {
            slot.watcher = None;
            slot.roots.clear();
        }
        return;
    }
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for p in &app.plugins.list {
        if matches!(p.life, Life::Refused(_)) {
            continue;
        }
        if !seen.insert(p.manifest.id.as_str()) {
            continue;
        }
        if p.tier == Tier::Package {
            continue;
        }
        if let Some(dir) = p.origin.dir() {
            dirs.push((p.manifest.id.clone(), dir.to_owned()));
        }
    }
    app.plugins.watcher = hot::spawn(dirs, app.plugins.waker.clone());
    #[cfg(not(target_arch = "wasm32"))]
    refresh_root_watcher(app);
}

#[cfg(not(target_arch = "wasm32"))]
fn refresh_root_watcher(app: &mut App) {
    let mut roots: Vec<PathBuf> = sources::scan_roots()
        .into_iter()
        .map(|(_, dir)| dir)
        .filter(|dir| !dir.join("plugin.toml").is_file() && dir.is_dir())
        .collect();
    roots.sort();
    roots.dedup();
    let waker = app.plugins.waker.clone();
    let Some(slot) = app.kernel.slots.try_get_mut(&PLUGIN_ROOT_WATCHER) else {
        return;
    };
    if slot.roots == roots && slot.watcher.is_some() {
        return;
    }
    slot.roots = roots.clone();
    slot.watcher = waker.and_then(|w| DirResyncWatcher::spawn(roots, Some(w)));
}

/// Polls parent plugin-root watcher; when dirty, schedules an off-thread rescan to pick up
/// newly dropped plugin folders or previously `Refused` folders whose manifest was fixed.
#[cfg(not(target_arch = "wasm32"))]
fn start_root_scan(app: &mut App) {
    services::app_meta::invalidate_local_options();
    let deliver = app.deliverer();
    tasks::run(move || {
        let found = sources::folders();
        deliver(Box::new(move |app: &mut App, tx: &mut rune::Tx| {
            let rescan = if let Some(slot) = app.kernel.slots.try_get_mut(&PLUGIN_ROOT_WATCHER) {
                let pending = matches!(slot.state, ScanState::Scanning { rescan_pending: true })
                    || slot.watcher.as_ref().is_some_and(DirResyncWatcher::take_dirty);
                if pending {
                    slot.state = ScanState::Scanning { rescan_pending: false };
                    true
                } else {
                    slot.state = ScanState::Idle;
                    false
                }
            } else {
                false
            };
            if adopt_rescanned(app, found) {
                refresh_watcher(app);
                tx.instant();
            }
            if rescan {
                start_root_scan(app);
            }
        }));
    });
}

#[cfg(not(target_arch = "wasm32"))]
pub(in crate::plugin_host::runtime) fn poll_root_watcher(app: &mut App) -> bool {
    let has_dirty = app
        .kernel
        .slots
        .try_untracked(&PLUGIN_ROOT_WATCHER)
        .is_some_and(|s| s.watcher.as_ref().is_some_and(DirResyncWatcher::has_dirty));
    if !has_dirty {
        return false;
    }
    let Some(slot) = app.kernel.slots.try_get_mut(&PLUGIN_ROOT_WATCHER) else {
        return false;
    };
    if !slot.watcher.as_ref().is_some_and(DirResyncWatcher::take_dirty) {
        return false;
    }
    match slot.state {
        ScanState::Scanning { .. } => {
            slot.state = ScanState::Scanning { rescan_pending: true };
            false
        }
        ScanState::Idle => {
            slot.state = ScanState::Scanning { rescan_pending: false };
            start_root_scan(app);
            true
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn adopt_rescanned(app: &mut App, found: Vec<sources::Found>) -> bool {
    let mut changed = false;
    for candidate in found {
        let id = candidate.manifest.id.as_str();
        let cand_dir = candidate.origin.dir().map(Path::to_path_buf);
        let existing_idx = app.plugins.list.iter().position(|p| p.manifest.id == id);
        let should_adopt = match existing_idx {
            None => true,
            Some(i) => {
                let cur = &app.plugins.list[i];
                matches!(cur.life, Life::Refused(_))
                    && cur.tier == candidate.tier
                    && cur.origin.dir() == cand_dir.as_deref()
                    && candidate.error.is_none()
            }
        };
        if !should_adopt {
            continue;
        }
        if let Some(i) = existing_idx {
            app.plugins.list.remove(i);
        }
        super::adopt_one(app, candidate, None, None);
        changed = true;
    }
    changed
}