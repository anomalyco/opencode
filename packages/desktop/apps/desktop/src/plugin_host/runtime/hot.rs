//! Desktop hot-reload wrapper delegating to `opencode_plugin_runtime::hot`.

pub use opencode_plugin_runtime::hot::{Prepared, Watcher, prepare};

use std::path::PathBuf;

/// Watches `dirs` (`(plugin_id, folder)`) for `.js`, `.jsx`, `.ts`, `.tsx`, `.toml`, `.json`, and `.svg` saves.
pub fn spawn(dirs: Vec<(String, PathBuf)>, waker: Option<rune::Waker>) -> Option<Watcher> {
    Watcher::spawn(dirs, waker)
}
