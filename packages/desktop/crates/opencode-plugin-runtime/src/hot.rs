//! Save-to-reload: a watcher over every PsychoScript plugin folder (`.js`, `.jsx`, `.ts`, `.tsx`, `.toml`,
//! `.json`, `.svg`). Its thread rereads the folder through the same checked snapshot reader used at
//! cold start (`sources::read_files_checked`), validates `plugin.toml`, and compiles the modules off
//! the UI thread; meanwhile the UI thread builds the next VM's base (`Script::prewarm`), and the
//! poll after the compile only swaps the VM.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::{Receiver, channel};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use notify::{RecursiveMode, Watcher as _};
use opencode_plugin_spec::Manifest;
use rune::time::Instant;
use rune_psychoscript::{Compiled, Sources};

use crate::catalogs::Catalogs;
use crate::machines::HotEvent;
use crate::sources::{self, Origin};

/// A plugin compiled off the UI thread, ready to swap in.
pub struct Prepared {
    pub sources: Sources,
    pub compiled: Compiled,
    pub compile: Duration,
    /// Validated candidate manifest parsed from `files`'s `plugin.toml` (when read from disk).
    pub manifest: Option<Manifest>,
    /// Its message catalogs, read off the UI thread too.
    pub catalogs: Catalogs,
    /// The files it was compiled from, and their SHA-256 (what a trust OK is for).
    pub files: Vec<(String, String)>,
    pub hash: String,
}

/// What the watcher's thread saw, in order: a save, then what compiling it gave, keyed by
/// `(plugin_id, watched_dir)` so dynamic removal or tier replacement never routes events to a
/// different plugin sharing the same ID.
#[cfg(not(target_arch = "wasm32"))]
type Ready = Arc<Mutex<Vec<(String, PathBuf, HotEvent)>>>;

pub struct Watcher {
    #[cfg(not(target_arch = "wasm32"))]
    _watcher: notify::RecommendedWatcher,
    #[cfg(not(target_arch = "wasm32"))]
    ready: Ready,
    /// Lock-free hint set under `ready` on push and cleared under `ready` when drained empty.
    #[cfg(not(target_arch = "wasm32"))]
    has_ready: Arc<AtomicBool>,
    #[cfg(target_arch = "wasm32")]
    _private: (),
}

impl Watcher {
    /// Watches `dirs` (`(plugin_id, folder)`) for `.js`, `.jsx`, `.ts`, `.tsx`, `.toml`, `.json`, and `.svg` saves.
    pub fn spawn(dirs: Vec<(String, PathBuf)>, waker: Option<rune::Waker>) -> Option<Watcher> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (dirs, waker);
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if dirs.is_empty() {
                return None;
            }
            let ready: Ready = Arc::default();
            let has_ready = Arc::new(AtomicBool::new(false));
            let (saves, saved) = channel::<(String, PathBuf)>();
            let watched = dirs.clone();
            let mut watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    let Ok(event) = event else { return };
                    if !(event.kind.is_modify()
                        || event.kind.is_create()
                        || event.kind.is_remove())
                    {
                        return;
                    }
                    for path in event.paths {
                        if let Some((id, _)) = watched.iter().find(|(_, dir)| path.starts_with(dir)) {
                            saves.send((id.clone(), path)).ok();
                        }
                    }
                })
                .ok()?;
            let slot = ready.clone();
            let flag = has_ready.clone();
            let folders = dirs.clone();
            std::thread::Builder::new()
                .name("js-hot".to_owned())
                .spawn(move || compile_saves(&folders, &saved, &slot, &flag, waker.as_ref()))
                .ok()?;
            for (_, dir) in &dirs {
                watcher.watch(dir, RecursiveMode::Recursive).ok();
            }
            Some(Watcher {
                _watcher: watcher,
                ready,
                has_ready,
            })
        }
    }

    /// Lock-free check for whether the watcher thread queued any reload event since the last `take`.
    pub fn has_ready(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.has_ready.load(Ordering::Acquire)
        }
    }

    /// What the watcher's thread saw since the last call, keyed by `(plugin_id, watched_dir)`.
    pub fn take(&self) -> Vec<(String, PathBuf, HotEvent)> {
        #[cfg(target_arch = "wasm32")]
        {
            Vec::new()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.has_ready.load(Ordering::Acquire) {
                return Vec::new();
            }
            let mut r = self.ready.lock().unwrap_or_else(|e| e.into_inner());
            let out = std::mem::take(&mut *r);
            self.has_ready.store(false, Ordering::Release);
            out
        }
    }
}

/// Parses and validates `plugin.toml` inside `files`, optionally asserting it matches `expected_id`.
#[cfg(not(target_arch = "wasm32"))]
pub fn parse_manifest_from_files(
    files: &[(String, String)],
    expected_id: Option<&str>,
) -> Result<Manifest, String> {
    let (_, src) = files
        .iter()
        .find(|(p, _)| p == "plugin.toml")
        .ok_or_else(|| "plugin.toml is missing".to_owned())?;
    let manifest = sources::parse(src).map_err(|e| format!("plugin.toml: {e}"))?;
    if let Some(want) = expected_id
        && manifest.id != want
    {
        return Err(format!(
            "plugin.toml: id changed from {want:?} to {:?} (restart to load under a new id)",
            manifest.id
        ));
    }
    Ok(manifest)
}

/// Returns `false` for events inside ignored directories (`node_modules`, `target`, or dot-directories
/// in ancestor components) while still letting kept dotfiles such as `.config.json` trigger reloads.
#[cfg(not(target_arch = "wasm32"))]
fn path_may_affect_snapshot(dir: &std::path::Path, path: &std::path::Path) -> bool {
    if path == dir {
        return true;
    }
    let Some(rel) = sources::relative(dir, path) else {
        return false;
    };
    let mut parts = rel.split('/');
    let Some(leaf) = parts.next_back() else {
        return false;
    };
    if parts.any(|seg| seg.starts_with('.') || matches!(seg, "node_modules" | "target")) {
        return false;
    }
    if matches!(leaf, "node_modules" | "target") {
        return false;
    }
    !leaf.starts_with('.') || sources::kept(&rel)
}

/// The watcher's thread: one save is several file events (an editor truncates, writes,
/// renames), so it waits until the folder is quiet for a moment, rereads the folder via the same
/// checked snapshot reader (`sources::read_files_checked`) used on cold start, and compiles once,
/// unless the files read as they did at the last accepted compile.
#[cfg(not(target_arch = "wasm32"))]
fn compile_saves(
    folders: &[(String, PathBuf)],
    saved: &Receiver<(String, PathBuf)>,
    slot: &Ready,
    has_ready: &AtomicBool,
    waker: Option<&rune::Waker>,
) {
    // What each folder compiled to last (`(hash, expected_id, compiled)`), so a save recompiles
    // only the modules it changed and rejects manifest ID drift or cap violations while keeping
    // the previous accepted snapshot intact.
    let mut last: HashMap<String, (String, String, Compiled)> = folders
        .iter()
        .filter_map(|(plugin_id, dir)| {
            let list = sources::read_files_checked(dir).ok()?;
            let prepared = compile_folder(dir, &list, Some(plugin_id.as_str()), None).ok()?;
            let id = prepared.manifest.as_ref()?.id.clone();
            Some((plugin_id.clone(), (prepared.hash, id, prepared.compiled)))
        })
        .collect();
    let push = |events: Vec<(String, PathBuf, HotEvent)>| {
        {
            let mut r = slot.lock().unwrap_or_else(|e| e.into_inner());
            r.extend(events);
            if !r.is_empty() {
                has_ready.store(true, Ordering::Release);
            }
        }
        if let Some(w) = waker {
            w();
        }
    };
    while let Ok(first) = saved.recv() {
        let mut changed = vec![first];
        while let Ok(more) = saved.recv_timeout(Duration::from_millis(40)) {
            changed.push(more);
        }
        for (plugin_id, dir) in folders {
            let relevant = changed
                .iter()
                .filter(|(id, _)| id == plugin_id)
                .any(|(_, p)| path_may_affect_snapshot(dir, p));
            if !relevant {
                continue;
            }
            let list = match sources::read_files_checked(dir) {
                Ok(list) => list,
                Err(e) => {
                    push(vec![
                        (plugin_id.clone(), dir.clone(), HotEvent::Changed),
                        (plugin_id.clone(), dir.clone(), HotEvent::Compiled(Err(e))),
                    ]);
                    continue;
                }
            };
            let hash = sources::content_hash(&list);
            if last.get(plugin_id).is_some_and(|(h, _, _)| *h == hash) {
                continue;
            }
            push(vec![(plugin_id.clone(), dir.clone(), HotEvent::Changed)]);
            let expected_id = last
                .get(plugin_id)
                .map(|(_, id, _)| id.as_str())
                .or(Some(plugin_id.as_str()));
            let prev = last.get(plugin_id).map(|(_, _, c)| c);
            let prepared = compile_folder(dir, &list, expected_id, prev);
            if let Ok(p) = &prepared
                && let Some(m) = &p.manifest
            {
                last.insert(plugin_id.clone(), (hash, m.id.clone(), p.compiled.clone()));
            }
            push(vec![(
                plugin_id.clone(),
                dir.clone(),
                HotEvent::Compiled(prepared.map(Box::new)),
            )]);
        }
    }
}

/// Compiles plugin folder `dir`'s window half from its `files`, validating `plugin.toml` (and
/// `expected_id` when known) and reusing `previous`'s compiled modules for unchanged files.
#[cfg(not(target_arch = "wasm32"))]
fn compile_folder(
    dir: &std::path::Path,
    files: &[(String, String)],
    expected_id: Option<&str>,
    previous: Option<&Compiled>,
) -> Result<Prepared, String> {
    let start = Instant::now();
    let m = parse_manifest_from_files(files, expected_id)?;
    let folder = dir
        .file_name()
        .map_or_else(|| m.id.clone(), |n| n.to_string_lossy().into_owned());
    let script = sources::script_sources(files, &folder, &m.entry);
    let compiled = match previous {
        Some(previous) => script.compile_from(previous),
        None => script.compile(),
    }
    .map_err(|e| e.message)?;
    Ok(Prepared {
        sources: script,
        compiled,
        compile: start.elapsed(),
        manifest: Some(m),
        catalogs: Catalogs::folder(files),
        files: files.to_vec(),
        hash: sources::content_hash(files),
    })
}

/// Compiles `files` into a [`Prepared`] plugin half using `build_sources` and `catalogs`.
pub fn prepare_files(
    files: Vec<(String, String)>,
    manifest: Option<Manifest>,
    catalogs: Catalogs,
    build_sources: impl FnOnce(&[(String, String)]) -> Sources,
) -> Result<Prepared, String> {
    let start = Instant::now();
    let sources = build_sources(&files);
    let compiled = sources.compile().map_err(|e| e.message)?;
    Ok(Prepared {
        sources,
        compiled,
        compile: start.elapsed(),
        manifest,
        catalogs,
        hash: sources::content_hash(&files),
        files,
    })
}

/// Reads plugin `m`'s files again (a folder's via `sources::read_files_checked`, off the app's
/// thread), validates the candidate `plugin.toml` and ID, and compiles its candidate `entry`.
pub fn prepare(origin: &Origin, m: &Manifest) -> Result<Prepared, String> {
    #[cfg(not(target_arch = "wasm32"))]
    let (files, next_manifest) = match origin.dir() {
        Some(dir) => {
            let files = sources::read_files_checked(dir)?;
            let parsed = parse_manifest_from_files(&files, Some(&m.id))?;
            (files, parsed)
        }
        None => (origin.files(), m.clone()),
    };
    #[cfg(target_arch = "wasm32")]
    let (files, next_manifest) = (origin.files(), m.clone());
    let folder = origin
        .dir()
        .and_then(|d| d.file_name())
        .map_or_else(|| next_manifest.id.clone(), |n| n.to_string_lossy().into_owned());
    let catalogs = origin.catalogs(&files);
    let entry = next_manifest.entry.clone();
    prepare_files(files, Some(next_manifest), catalogs, |f| {
        origin.scripts(f, &folder, &entry)
    })
}

/// Resync-only recursive watcher over discovered package plugin directories (including folders
/// whose previous read failed or produced a refused entry). Fires a coalesced dirty flag without
/// compiling or hot-swapping VMs directly so the host coordinator re-reads and re-verifies trust
/// uniformly across all windows.
pub struct DirResyncWatcher {
    #[cfg(not(target_arch = "wasm32"))]
    _watcher: notify::RecommendedWatcher,
    #[cfg(not(target_arch = "wasm32"))]
    dirty: Arc<AtomicBool>,
    #[cfg(target_arch = "wasm32")]
    _private: (),
}

impl DirResyncWatcher {
    /// Watches `dirs` for filesystem changes affecting snapshots, invoking `waker` after a brief
    /// debounce whenever any relevant path changes.
    pub fn spawn(dirs: Vec<PathBuf>, waker: Option<rune::Waker>) -> Option<Self> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (dirs, waker);
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if dirs.is_empty() {
                return None;
            }
            let dirty = Arc::new(AtomicBool::new(false));
            let (tx, rx) = channel::<PathBuf>();
            let watched = dirs.clone();
            let mut watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    let Ok(event) = event else { return };
                    if !(event.kind.is_modify()
                        || event.kind.is_create()
                        || event.kind.is_remove())
                    {
                        return;
                    }
                    for path in event.paths {
                        if watched.iter().any(|dir| path.starts_with(dir)) {
                            tx.send(path).ok();
                        }
                    }
                })
                .ok()?;
            let flag = dirty.clone();
            let folders = dirs.clone();
            std::thread::Builder::new()
                .name("pkg-dir-watch".to_owned())
                .spawn(move || {
                    while let Ok(first) = rx.recv() {
                        let mut changed = vec![first];
                        while let Ok(more) = rx.recv_timeout(Duration::from_millis(40)) {
                            changed.push(more);
                        }
                        let relevant = changed.iter().any(|p| {
                            folders
                                .iter()
                                .any(|dir| p.starts_with(dir) && path_may_affect_snapshot(dir, p))
                        });
                        if relevant {
                            flag.store(true, Ordering::Release);
                            if let Some(w) = &waker {
                                w();
                            }
                        }
                    }
                })
                .ok()?;
            for dir in &dirs {
                watcher.watch(dir, RecursiveMode::Recursive).ok();
            }
            Some(Self {
                _watcher: watcher,
                dirty,
            })
        }
    }

    /// Lock-free check for whether any watched package directory changed since the last `take_dirty`.
    pub fn has_dirty(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.dirty.load(Ordering::Acquire)
        }
    }

    /// Consumes and returns the dirty flag.
    pub fn take_dirty(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.dirty.swap(false, Ordering::AcqRel)
        }
    }
}