//! Process-wide pinned local workspace root cache shared across windows.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Hard ceiling on distinct entries in [`PINNED_ROOTS`]. Past this limit, uncached roots fail
/// closed (`None`, matching `#294`) rather than falling open to live alias re-resolution.
const MAX_PINNED_ROOTS: usize = 4096;

#[derive(Clone)]
enum PinnedRoot {
    Safe(String),
    Home(Option<String>),
    Broad(Option<String>),
    Unsafe,
}

impl PinnedRoot {
    fn status(&self) -> browser_policy::LocalWorkspaceRoot {
        match self {
            Self::Safe(path) => browser_policy::LocalWorkspaceRoot::Safe(path.clone()),
            Self::Home(_) => browser_policy::LocalWorkspaceRoot::Home,
            Self::Broad(_) => browser_policy::LocalWorkspaceRoot::Broad,
            Self::Unsafe => browser_policy::LocalWorkspaceRoot::Unsafe,
        }
    }

    fn open_in_path(&self) -> Option<String> {
        match self {
            Self::Safe(path) => Some(path.clone()),
            Self::Home(path) | Self::Broad(path) => path.clone(),
            Self::Unsafe => None,
        }
    }
}

/// Process-wide immutable table of pinned local workspace roots shared across all windows:
/// lazily populated on first use (never re-resolved for the life of the process) and bounded by
/// `MAX_PINNED_ROOTS` (fail-closed). `Home`/`Broad` entries pin their verified physical path once
/// for explicit "Open in" clicks while keeping [`pinned_local_root`] returning `None` for browser
/// HTML previews; restart the app to follow a re-pointed workspace symlink/junction.
static PINNED_ROOTS: OnceLock<Mutex<HashMap<String, PinnedRoot>>> = OnceLock::new();

pub(crate) fn pin_key(raw: &str) -> String {
    let mut norm = raw.trim().replace('\\', "/");
    while norm.len() > 1 && norm.ends_with('/') && !(norm.len() == 3 && norm.as_bytes()[1] == b':') {
        norm.pop();
    }
    if cfg!(any(windows, target_os = "macos")) {
        norm.to_ascii_lowercase()
    } else {
        norm
    }
}

/// Returns the already-cached local workspace root pin status for `raw_dir` without touching
/// disk or network, or `None` if `raw_dir` has not been pinned yet in this process.
pub fn cached_pinned_local_root_status(raw_dir: &str) -> Option<browser_policy::LocalWorkspaceRoot> {
    let key = pin_key(raw_dir);
    if key.is_empty() {
        return Some(browser_policy::LocalWorkspaceRoot::Unsafe);
    }
    let map = PINNED_ROOTS.get()?.lock().unwrap_or_else(|e| e.into_inner());
    map.get(&key).map(PinnedRoot::status)
}

fn pin_local_root_entry(raw_dir: &str, home: Option<&str>) -> PinnedRoot {
    let key = pin_key(raw_dir);
    if key.is_empty() {
        return PinnedRoot::Unsafe;
    }
    let lock = PINNED_ROOTS.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let map = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = map.get(&key) {
            return cached.clone();
        }
        if map.len() >= MAX_PINNED_ROOTS {
            return PinnedRoot::Unsafe;
        }
    }
    let resolved = match browser_policy::resolve_local_workspace_root_status(raw_dir, home) {
        browser_policy::LocalWorkspaceRoot::Safe(path) => PinnedRoot::Safe(path),
        browser_policy::LocalWorkspaceRoot::Home => {
            PinnedRoot::Home(browser_policy::resolve_local_root(raw_dir).ok().map(|v| v.path))
        }
        browser_policy::LocalWorkspaceRoot::Broad => {
            PinnedRoot::Broad(browser_policy::resolve_local_root(raw_dir).ok().map(|v| v.path))
        }
        browser_policy::LocalWorkspaceRoot::Unsafe => PinnedRoot::Unsafe,
    };
    let mut map = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = map.get(&key) {
        return cached.clone();
    }
    if map.len() >= MAX_PINNED_ROOTS {
        return PinnedRoot::Unsafe;
    }
    if let PinnedRoot::Safe(ref physical) = resolved {
        let phys_key = pin_key(physical);
        if !phys_key.is_empty() && phys_key != key && map.len() + 1 < MAX_PINNED_ROOTS {
            map.entry(phys_key).or_insert_with(|| PinnedRoot::Safe(physical.clone()));
        }
    }
    map.insert(key, resolved.clone());
    resolved
}

/// Resolves and pins a local workspace root once per normalized raw path across the whole process,
/// preserving whether a refusal was due to `$HOME` or another broad directory.
pub fn pinned_local_root_status(raw_dir: &str, home: Option<&str>) -> browser_policy::LocalWorkspaceRoot {
    pin_local_root_entry(raw_dir, home).status()
}

/// Resolves and pins a local workspace root once per normalized raw path across the whole process,
/// returning the verified physical directory (never the raw symlink/junction alias) or `None` if
/// refused or past [`MAX_PINNED_ROOTS`] (fail-closed).
pub fn pinned_local_root(raw_dir: &str, home: Option<&str>) -> Option<String> {
    match pin_local_root_entry(raw_dir, home) {
        PinnedRoot::Safe(path) => Some(path),
        _ => None,
    }
}

/// Resolves and pins a local workspace root once per normalized raw path for "Open in" actions and
/// isolated browser previews, permitting verified local `$HOME`/broad directories while keeping
/// [`pinned_local_root`] narrowed for callers such as plugin local-FS confinement.
pub fn pinned_open_in_root(raw_dir: &str, home: Option<&str>) -> Option<String> {
    pin_local_root_entry(raw_dir, home).open_in_path()
}
