//! Hot-reload folder watcher setup for live non-package plugins.

use crate::App;
use crate::plugin_host::runtime::hot;
use crate::plugin_host::{Life, Tier};

/// Rebuilds the folder hot-reload watcher keyed by `plugin_id` over only the live non-refused
/// non-package owner of each plugin ID (`Tier::Package` directories—including failed reads—are
/// watched by the coordinator's resync-only watcher in `runtime::sidecar`).
pub(in crate::plugin_host::runtime) fn refresh_watcher(app: &mut App) {
    if !(crate::flag("--plugin-hot") || (cfg!(debug_assertions) && !crate::headless())) {
        app.plugins.watcher = None;
        return;
    }
    let mut seen = std::collections::HashSet::new();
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
}
