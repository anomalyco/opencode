//! Hot-reload folder watcher for live non-package plugins plus parent plugin root discovery
//! (`--plugin-hot` / debug builds) so newly added or fixed `plugin.toml` folders adopt on save.

#![forbid(unsafe_code)]

use std::collections::HashSet;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::hot::DirResyncWatcher;
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::sources::Found;
use opencode_plugin_runtime::sources::Tier;
#[cfg(not(target_arch = "wasm32"))]
use rune::Tx;

#[cfg(not(target_arch = "wasm32"))]
use super::core::adopt_one;
#[cfg(not(target_arch = "wasm32"))]
use super::host::{FolderScan, PluginLifeKind, ReadMode};
use super::host::{BootAction, HostQuery, PluginBootHost};

/// Per-window watcher state over parent plugin root directories (`--plugin-hot` / debug).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ScanState {
    #[default]
    Idle,
    Scanning { rescan_pending: bool },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanEvent {
    Dirty,
    Finished { dirty: bool },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanEffect {
    None,
    StartScan,
}

#[cfg(not(target_arch = "wasm32"))]
fn step_scan(state: &mut ScanState, event: ScanEvent) -> ScanEffect {
    match (*state, event) {
        (ScanState::Idle, ScanEvent::Dirty) => {
            *state = ScanState::Scanning { rescan_pending: false };
            ScanEffect::StartScan
        }
        (ScanState::Scanning { .. }, ScanEvent::Dirty) => {
            *state = ScanState::Scanning { rescan_pending: true };
            ScanEffect::None
        }
        (ScanState::Scanning { rescan_pending }, ScanEvent::Finished { dirty })
            if rescan_pending || dirty =>
        {
            *state = ScanState::Scanning { rescan_pending: false };
            ScanEffect::StartScan
        }
        (ScanState::Idle, ScanEvent::Finished { dirty: true }) => {
            *state = ScanState::Scanning { rescan_pending: false };
            ScanEffect::StartScan
        }
        (_, ScanEvent::Finished { .. }) => {
            *state = ScanState::Idle;
            ScanEffect::None
        }
    }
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

#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
impl PluginRootWatcher {
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self.roots.capacity().saturating_mul(std::mem::size_of::<PathBuf>());
        for r in &self.roots {
            total = total.saturating_add(r.capacity());
        }
        total
    }
}

/// Rebuilds the folder hot-reload watcher keyed by `plugin_id` over only the live non-refused
/// non-package owner of each plugin ID (`Tier::Package` directories—including failed reads—are
/// watched by the coordinator's resync-only watcher in `runtime::sidecar`), and refreshes parent
/// plugin-root directory watching for newly added or previously `Refused` folders.
pub fn refresh_watcher(host: &mut dyn PluginBootHost) {
    if !host.query(HostQuery::HotEnabled) {
        host.run(BootAction::SetFolderWatcher(None));
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(slot) = host.root_watcher_mut() {
            slot.watcher = None;
            slot.roots.clear();
        }
        return;
    }
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    host.visit_plugins(&mut |p| {
        if p.refused || !seen.insert(p.id.to_owned()) || p.tier == Tier::Package {
            return;
        }
        if let Some(dir) = p.dir {
            dirs.push((p.id.to_owned(), dir.to_owned()));
        }
    });
    host.run(BootAction::SetFolderWatcher(Some(dirs)));
    #[cfg(not(target_arch = "wasm32"))]
    refresh_root_watcher(host);
}

#[cfg(not(target_arch = "wasm32"))]
fn refresh_root_watcher(host: &mut dyn PluginBootHost) {
    let (scan_roots, waker) = host.root_watch_config();
    let mut roots: Vec<PathBuf> = scan_roots
        .into_iter()
        .map(|(_, dir)| dir)
        .filter(|dir| !dir.join("plugin.toml").is_file() && dir.is_dir())
        .collect();
    roots.sort();
    roots.dedup();
    let Some(slot) = host.root_watcher_mut() else {
        return;
    };
    if slot.roots == roots && slot.watcher.is_some() {
        return;
    }
    slot.roots = roots.clone();
    slot.watcher = waker.and_then(|w| DirResyncWatcher::spawn(roots, Some(w)));
}

/// Applies one completed off-thread parent plugin-root rescan on the window thread.
#[cfg(not(target_arch = "wasm32"))]
pub fn finish_root_scan(host: &mut dyn PluginBootHost, found: Vec<Found>, tx: &mut Tx) {
    let rescan = host.root_watcher_mut().is_some_and(|slot| {
        let dirty = !matches!(slot.state, ScanState::Scanning { rescan_pending: true })
            && slot.watcher.as_ref().is_some_and(DirResyncWatcher::take_dirty);
        step_scan(&mut slot.state, ScanEvent::Finished { dirty }) == ScanEffect::StartScan
    });
    if adopt_rescanned(host, found) {
        refresh_watcher(host);
        tx.instant();
    }
    if rescan {
        host.spawn_folder_scan(FolderScan::RootWatcher);
    }
}

/// Polls parent plugin-root watcher; when dirty, schedules an off-thread rescan to pick up
/// newly dropped plugin folders or previously `Refused` folders whose manifest was fixed.
#[cfg(not(target_arch = "wasm32"))]
pub fn poll_root_watcher(host: &mut dyn PluginBootHost) -> bool {
    let has_dirty = host
        .root_watcher_untracked()
        .is_some_and(|s| s.watcher.as_ref().is_some_and(DirResyncWatcher::has_dirty));
    if !has_dirty {
        return false;
    }
    let start = {
        let Some(slot) = host.root_watcher_mut() else {
            return false;
        };
        if !slot.watcher.as_ref().is_some_and(DirResyncWatcher::take_dirty) {
            return false;
        }
        step_scan(&mut slot.state, ScanEvent::Dirty) == ScanEffect::StartScan
    };
    if start {
        host.spawn_folder_scan(FolderScan::RootWatcher);
    }
    start
}

#[cfg(not(target_arch = "wasm32"))]
fn adopt_rescanned(host: &mut dyn PluginBootHost, found: Vec<Found>) -> bool {
    let mut changed = false;
    for candidate in found {
        let existing = host.plugin_entry(&candidate.manifest.id, ReadMode::Tracked);
        let should_adopt = match existing {
            None => true,
            Some(cur) => {
                cur.kind == PluginLifeKind::Refused
                    && cur.tier == candidate.tier
                    && host.query(HostQuery::PluginDirMatches {
                        index: cur.index,
                        dir: candidate.origin.dir(),
                    })
                    && candidate.error.is_none()
            }
        };
        if !should_adopt {
            continue;
        }
        if let Some(cur) = existing {
            host.run(BootAction::RemovePlugin(cur.index));
        }
        adopt_one(host, candidate, None, None);
        changed = true;
    }
    changed
}
