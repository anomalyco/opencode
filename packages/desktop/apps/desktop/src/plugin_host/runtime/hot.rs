//! Desktop hot-reload wrapper delegating to `opencode_plugin_runtime::hot`.

pub use opencode_plugin_runtime::hot::{Prepared, Watcher};
#[cfg(not(all(bundle_assets, not(disk_builtins))))]
pub use opencode_plugin_runtime::hot::prepare;

use std::path::PathBuf;

/// Prepares a reload bundle for `origin` and `manifest`, attaching the built-in plugin's
/// lazily mapped `.psbcpack` when `cfg(bundle_assets)` externalized its bytecode.
#[cfg(all(bundle_assets, not(disk_builtins)))]
pub fn prepare(
    origin: &opencode_plugin_runtime::sources::Origin,
    manifest: &opencode_plugin_spec::Manifest,
) -> Result<Prepared, String> {
    let resolved = super::sources::resolve_bundled_origin(&manifest.id, origin)?;
    opencode_plugin_runtime::hot::prepare(&resolved, manifest)
}

/// Watches `dirs` (`(plugin_id, folder)`) for `.js`, `.jsx`, `.ts`, `.tsx`, `.toml`, `.json`, and `.svg` saves.
pub fn spawn(dirs: Vec<(String, PathBuf)>, waker: Option<rune::Waker>) -> Option<Watcher> {
    Watcher::spawn(dirs, waker)
}
