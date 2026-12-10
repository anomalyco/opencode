//! Save-to-reload: a watcher over every PsychoScript plugin folder (`.js`, `.jsx`, `.ts`, `.tsx`, `.toml`,
//! `.json`, `.svg`). Its thread rereads the files a save changed and validates/compiles the modules among
//! them off the UI thread; meanwhile the UI thread builds the next VM's base (`Script::prewarm`),
//! and the poll after the compile only swaps the VM.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{BTreeMap, HashMap};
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
    /// Its message catalogs, read off the UI thread too.
    pub catalogs: Catalogs,
    /// The files it was compiled from, and their SHA-256 (what a trust OK is for).
    pub files: Vec<(String, String)>,
    pub hash: String,
}

/// What the watcher's thread saw, in order: a save, then what compiling it gave.
#[cfg(not(target_arch = "wasm32"))]
type Ready = Arc<Mutex<Vec<(usize, HotEvent)>>>;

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
    /// Watches `dirs` (plugin index, folder) for `.js`, `.jsx`, `.ts`, `.tsx`, `.toml`, `.json`, and `.svg` saves.
    pub fn spawn(dirs: Vec<(usize, PathBuf)>, waker: Option<rune::Waker>) -> Option<Watcher> {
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
            let (saves, saved) = channel::<(usize, PathBuf)>();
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
                        if let Some((i, _)) = watched.iter().find(|(_, dir)| path.starts_with(dir)) {
                            saves.send((*i, path)).ok();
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

    /// What the watcher's thread saw since the last call.
    pub fn take(&self) -> Vec<(usize, HotEvent)> {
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

/// The watcher's thread: one save is several file events (an editor truncates, writes,
/// renames), so it waits until the folder is quiet for a moment, rereads the files those events
/// named, and compiles once, unless the files read as they did at the last compile.
#[cfg(not(target_arch = "wasm32"))]
fn compile_saves(
    folders: &[(usize, PathBuf)],
    saved: &Receiver<(usize, PathBuf)>,
    slot: &Ready,
    has_ready: &AtomicBool,
    waker: Option<&rune::Waker>,
) {
    let mut files: HashMap<usize, BTreeMap<String, String>> = folders
        .iter()
        .map(|(i, dir)| (*i, sources::read_files(dir).into_iter().collect()))
        .collect();
    // What each folder compiled to last, so a save recompiles only the modules it changed. The
    // first compile happens here, before any save.
    let mut last: HashMap<usize, (String, Compiled)> = folders
        .iter()
        .filter_map(|(i, dir)| {
            let list: Vec<(String, String)> = files
                .get(i)?
                .iter()
                .map(|(p, t)| (p.clone(), t.clone()))
                .collect();
            let prepared = compile_folder(dir, &list, None).ok()?;
            Some((*i, (sources::content_hash(&list), prepared.compiled)))
        })
        .collect();
    let push = |events: Vec<(usize, HotEvent)>| {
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
        for (i, dir) in folders {
            let paths: Vec<&PathBuf> = changed
                .iter()
                .filter(|(j, _)| j == i)
                .map(|(_, p)| p)
                .collect();
            if paths.is_empty() {
                continue;
            }
            let Some(current) = files.get_mut(i) else {
                continue;
            };
            reread(dir, current, &paths);
            let list: Vec<(String, String)> = current
                .iter()
                .map(|(p, t)| (p.clone(), t.clone()))
                .collect();
            let hash = sources::content_hash(&list);
            if last.get(i).is_some_and(|(h, _)| *h == hash) {
                continue;
            }
            push(vec![(*i, HotEvent::Changed)]);
            let prepared = compile_folder(dir, &list, last.get(i).map(|(_, c)| c));
            if let Ok(p) = &prepared {
                last.insert(*i, (hash, p.compiled.clone()));
            }
            push(vec![(*i, HotEvent::Compiled(prepared.map(Box::new)))]);
        }
    }
}

/// Compiles plugin folder `dir`'s window half from its `files`, reusing `previous`'s compiled
/// modules for the files that didn't change.
#[cfg(not(target_arch = "wasm32"))]
fn compile_folder(
    dir: &std::path::Path,
    files: &[(String, String)],
    previous: Option<&Compiled>,
) -> Result<Prepared, String> {
    let start = Instant::now();
    let m = files
        .iter()
        .find(|(p, _)| p == "plugin.toml")
        .and_then(|(_, t)| sources::parse(t).ok())
        .ok_or("plugin.toml doesn't read")?;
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
        catalogs: Catalogs::folder(files),
        files: files.to_vec(),
        hash: sources::content_hash(files),
    })
}

/// Brings plugin folder `dir`'s `files` up to date with what happened to `paths`: a file read
/// again or gone, or, for a folder, the whole plugin read again.
#[cfg(not(target_arch = "wasm32"))]
fn reread(dir: &std::path::Path, files: &mut BTreeMap<String, String>, paths: &[&PathBuf]) {
    for path in paths {
        if path.is_dir() || *path == dir {
            *files = sources::read_files(dir).into_iter().collect();
            return;
        }
        let Some(rel) = sources::relative(dir, path).filter(|r| sources::kept(r)) else {
            continue;
        };
        match std::fs::read_to_string(path) {
            Ok(text) => files.insert(rel, text),
            Err(_) => files.remove(&rel),
        };
    }
}

/// Compiles `files` into a [`Prepared`] plugin half using `build_sources` and `catalogs`.
pub fn prepare_files(
    files: Vec<(String, String)>,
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
        catalogs,
        hash: sources::content_hash(&files),
        files,
    })
}

/// Reads plugin `m`'s files again (a folder's from the disk: call it off the app's thread) and
/// compiles its window half.
pub fn prepare(origin: &Origin, m: &opencode_plugin_spec::Manifest) -> Result<Prepared, String> {
    let files = origin
        .dir()
        .map_or_else(|| origin.files(), sources::read_files);
    let folder = origin
        .dir()
        .and_then(|d| d.file_name())
        .map_or_else(|| m.id.clone(), |n| n.to_string_lossy().into_owned());
    let catalogs = origin.catalogs(&files);
    prepare_files(files, catalogs, |f| origin.scripts(f, &folder, &m.entry))
}
