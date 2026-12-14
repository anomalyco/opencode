//! Reads script plugin files, parses `plugin.toml`, and compiles builds off the UI thread.

use std::collections::BTreeMap;
use std::path::Path;

/// A script plugin's manifest file.
pub const MANIFEST: &str = "plugin.toml";

/// The most a plugin's sources may hold.
pub const SOURCES: u64 = 1 << 20;

/// How deep a plugin's modules may nest in directories.
const DEPTH: usize = 8;

/// Whether `dir` holds a `plugin.toml`.
pub fn is_plugin(dir: &Path) -> bool {
    dir.join(MANIFEST).is_file()
}

/// Which carrier a `plugin.toml` directory targets, chosen by its `entry` extension or default entry file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Carrier {
    Luau,
    Script,
}

/// Picks the carrier for a directory holding `plugin.toml`:
/// - A 1.x `contract` is the desktop app's `./gui-experimental` manifest, which no carrier runs: `None`, so the
///   directory loads as a TypeScript plugin, from its TUI module if it has one.
/// - An explicit `entry = "..."` ending in `.luau` selects [`Carrier::Luau`]; anything else selects [`Carrier::Script`].
/// - Without `entry`, `init.js` or `init.ts` wins over `init.luau`; [`Manifest::parse`] then refuses a `.ts` one.
pub fn carrier(dir: &Path) -> Option<Carrier> {
    let manifest = dir.join(MANIFEST);
    if !manifest.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&manifest).unwrap_or_default();
    let desktop = manifest_value(&text, "contract")
        .and_then(|contract| contract.strip_prefix("1."))
        .is_some_and(|minor| !minor.is_empty() && minor.bytes().all(|byte| byte.is_ascii_digit()));
    if desktop {
        return None;
    }
    if let Some(entry) = manifest_value(&text, "entry") {
        return Some(if entry.ends_with(".luau") { Carrier::Luau } else { Carrier::Script });
    }
    if dir.join("init.ts").is_file() || dir.join("init.js").is_file() {
        return Some(Carrier::Script);
    }
    if dir.join("init.luau").is_file() {
        return Some(Carrier::Luau);
    }
    Some(Carrier::Script)
}

/// The top-level string `key` of a manifest, from the lines before its first table: a `"…"` or `'…'` string that only
/// a comment may follow. A string with an escaped quote reads as none, which neither key the carrier reads needs.
fn manifest_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            return None;
        }
        let Some((name, value)) = line.split_once('=') else { continue };
        if name.trim() != key {
            continue;
        }
        let value = value.trim_start();
        let quote = value.chars().next().filter(|first| matches!(first, '"' | '\''))?;
        let body = &value[1..];
        let end = body.find(quote)?;
        let rest = body[end + 1..].trim_start();
        return (rest.is_empty() || rest.starts_with('#')).then_some(&body[..end]);
    }
    None
}

/// A script plugin's files, read once: `plugin.toml`, its `.js` sources, and any `.ts` left so the refusal can name
/// it, by path with `/`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sources {
    pub(crate) files: BTreeMap<String, Vec<u8>>,
}

impl Sources {
    /// Reads the plugin in `dir`: at most [`SOURCES`] bytes, [`DEPTH`] directories deep, skipping hidden entries.
    /// Symlinks must resolve inside `dir` (`dir` itself may be a link).
    pub fn read(dir: &Path) -> Result<Self, String> {
        let root = std::fs::canonicalize(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let mut sources = Self::default();
        let mut total = 0;
        read_dir(&root, &root, "", &mut sources.files, &mut total, 0)?;
        Ok(sources)
    }

    pub fn from_files<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let files = files.into_iter().map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).collect();
        Self { files }
    }

    pub fn files(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.files.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
    }

    pub fn text(&self, path: &str) -> Result<&str, String> {
        let bytes = self.files.get(path).ok_or_else(|| format!("the plugin has no {path}"))?;
        std::str::from_utf8(bytes).map_err(|_| format!("{path} is not UTF-8"))
    }
}

fn read_dir(
    root: &Path,
    dir: &Path,
    relative: &str,
    files: &mut BTreeMap<String, Vec<u8>>,
    total: &mut u64,
    depth: usize,
) -> Result<(), String> {
    if depth > DEPTH {
        return Err(format!("{}: nested deeper than {DEPTH} directories", dir.display()));
    }
    let error = |error: std::io::Error| format!("{}: {error}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(error)? {
        let entry = entry.map_err(error)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = format!("{relative}{name}");
        let real = std::fs::canonicalize(entry.path()).map_err(error)?;
        if !real.starts_with(root) {
            return Err(format!(
                "{}: a link out of the plugin directory, to {}",
                entry.path().display(),
                real.display()
            ));
        }
        let metadata = std::fs::metadata(&real).map_err(error)?;
        if metadata.is_dir() {
            read_dir(root, &real, &format!("{path}/"), files, total, depth + 1)?;
            continue;
        }
        let kept = path == MANIFEST || ((name.ends_with(".ts") || name.ends_with(".js")) && !name.ends_with(".d.ts"));
        if !kept {
            continue;
        }
        *total += metadata.len();
        if *total > SOURCES {
            return Err(format!("{}: sources larger than {} MiB", dir.display(), SOURCES >> 20));
        }
        files.insert(path, std::fs::read(&real).map_err(error)?);
    }
    Ok(())
}

/// What a script plugin is refused with when it names TypeScript: script plugins are JavaScript, so `path` is
/// renamed to the `.js` module the carrier compiles.
pub(crate) fn javascript_only(path: &str) -> String {
    let js = path.strip_suffix(".ts").unwrap_or(path);
    format!("script plugins are JavaScript: rename {path} to {js}.js and remove its types")
}

/// Flat `key = "string"` manifest parsed from `plugin.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub entry: String,
}

impl Manifest {
    /// Parses `plugin.toml` from `sources`, defaulting `entry` to `init.js`. Script plugins are JavaScript: a `.ts` entry
    /// is refused, naming the `.js` to rename it to.
    pub fn parse(sources: &Sources) -> Result<Self, String> {
        let mut fields = BTreeMap::new();
        for (number, line) in sources.text(MANIFEST)?.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let unsupported = || format!("plugin.toml:{}: only `key = \"string\"` lines are read", number + 1);
            let (key, value) = line.split_once('=').ok_or_else(unsupported)?;
            let value = value.trim().strip_prefix('"').and_then(|v| v.strip_suffix('"')).ok_or_else(unsupported)?;
            if value.contains(['"', '\\']) {
                return Err(unsupported());
            }
            fields.insert(key.trim().to_owned(), value.to_owned());
        }
        let id = fields.remove("id").filter(|id| !id.is_empty()).ok_or("plugin.toml names no id")?;
        if let Some(contract) = fields.get("contract").filter(|c| c.split('.').next() != Some("2")) {
            return Err(format!("plugin.toml asks for contract {contract}; this opencode-native serves 2.x"));
        }
        // `init.js` is the entry; `init.ts` is only selected so the refusal below can name it.
        let default =
            if sources.text("init.js").is_ok() || sources.text("init.ts").is_err() { "init.js" } else { "init.ts" };
        let entry = fields.remove("entry").unwrap_or_else(|| default.to_owned());
        if entry.ends_with(".d.ts") {
            return Err(format!("plugin.toml's entry {entry:?} is a declaration file, not a script entry"));
        }
        if entry.split('/').any(|part| part.is_empty() || part == "..")
            || !(entry.ends_with(".js") || entry.ends_with(".ts"))
        {
            return Err(format!("plugin.toml's entry {entry:?} is not a .js file of the plugin"));
        }
        if entry.ends_with(".ts") {
            return Err(javascript_only(&entry));
        }
        Ok(Self {
            id,
            name: fields.remove("name"),
            version: fields.remove("version"),
            description: fields.remove("description"),
            entry,
        })
    }
}

#[cfg(script)]
pub(crate) use builds::Builds;
#[cfg(all(script, test))]
pub(crate) use builds::read_wanted_with;

#[cfg(script)]
mod builds {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use super::Sources;
    use crate::script::Built;

    const STACK: usize = 8 << 20;
    const READS: u32 = 20;
    const IDLE: Duration = Duration::from_millis(100);

    /// Compiles script plugins off the UI thread on one on-demand worker; newer saves supersede pending builds.
    pub(crate) struct Builds {
        state: Arc<Mutex<HashMap<String, Entry>>>,
        wake: Arc<dyn Fn() + Send + Sync>,
        running: Arc<AtomicUsize>,
        worker: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    }

    impl Drop for Builds {
        fn drop(&mut self) {
            *lock(&self.worker) = None;
        }
    }

    #[derive(Clone, PartialEq, Eq)]
    struct Wanted {
        from: PathBuf,
        key: u64,
        check: bool,
    }

    struct Entry {
        wanted: Wanted,
        running: bool,
        built: Option<Result<Built, String>>,
    }

    impl Builds {
        pub(crate) fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
            Self { state: Arc::default(), wake, running: Arc::default(), worker: Arc::default() }
        }

        /// Returns the compiled build for `target` at `key`, or `None` while the compile thread builds it.
        pub(crate) fn built(&self, target: &str, from: &Path, key: u64, check: bool) -> Option<Result<Built, String>> {
            let wanted = Wanted { from: from.to_owned(), key, check };
            let mut state = lock(&self.state);
            if let Some(build) = state.get_mut(target) {
                if build.wanted == wanted {
                    return build.built.take();
                }
                build.wanted = wanted;
                build.built = None;
                if build.running {
                    return None;
                }
                build.running = true;
            } else {
                state.insert(target.to_owned(), Entry { wanted, running: true, built: None });
            }
            drop(state);
            self.running.fetch_add(1, Ordering::SeqCst);
            if !self.queue(target.to_owned()) {
                self.running.fetch_sub(1, Ordering::SeqCst);
                compile(&self.state, target);
                return lock(&self.state).get_mut(target).and_then(|build| build.built.take());
            }
            None
        }

        fn queue(&self, target: String) -> bool {
            let mut worker = lock(&self.worker);
            let target = match worker.as_ref() {
                Some(tx) => match tx.send(target) {
                    Ok(()) => return true,
                    Err(unsent) => unsent.0,
                },
                None => target,
            };
            let (tx, rx) = mpsc::channel::<String>();
            let (state, wake, running, slot) =
                (self.state.clone(), self.wake.clone(), self.running.clone(), self.worker.clone());
            let spawned =
                std::thread::Builder::new().name("script-compile".to_owned()).stack_size(STACK).spawn(move || {
                    loop {
                        let target = match rx.recv_timeout(IDLE) {
                            Ok(target) => target,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                // Clear under the lock so no build is sent to an exiting thread.
                                let mut slot = lock(&slot);
                                match rx.try_recv() {
                                    Ok(target) => target,
                                    Err(_) => {
                                        *slot = None;
                                        break;
                                    }
                                }
                            }
                        };
                        compile(&state, &target);
                        wake();
                        running.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            if spawned.is_err() {
                return false;
            }
            let _ = tx.send(target);
            *worker = Some(tx);
            true
        }

        pub(crate) fn retain(&self, mut keep: impl FnMut(&str) -> bool) {
            lock(&self.state).retain(|target, _| keep(target));
        }

        pub(crate) fn running(&self) -> bool {
            self.running.load(Ordering::SeqCst) > 0
        }

        #[cfg(test)]
        pub(crate) fn threads(&self) -> usize {
            usize::from(lock(&self.worker).is_some())
        }

        pub(crate) fn ready(&self) -> bool {
            lock(&self.state).values().any(|build| build.built.is_some())
        }
    }

    fn compile(state: &Mutex<HashMap<String, Entry>>, target: &str) {
        loop {
            let Some(wanted) = lock(state).get(target).map(|build| build.wanted.clone()) else { return };
            let current = || lock(state).get(target).is_some_and(|build| build.wanted == wanted);
            let Some(sources) = read_wanted(&wanted, current) else { continue };
            let built = sources.and_then(|sources| Built::new(&sources));
            let mut state = lock(state);
            let Some(build) = state.get_mut(target) else { return };
            if build.wanted == wanted {
                build.built = Some(built);
                build.running = false;
                return;
            }
        }
    }

    fn read_wanted(wanted: &Wanted, current: impl Fn() -> bool) -> Option<Result<Sources, String>> {
        read_wanted_with(&wanted.from, wanted.key, wanted.check, current, || {
            std::thread::sleep(std::time::Duration::from_millis(25));
        })
    }

    pub(crate) fn read_wanted_with(
        from: &Path,
        key: u64,
        check: bool,
        current: impl Fn() -> bool,
        mut pause: impl FnMut(),
    ) -> Option<Result<Sources, String>> {
        if !check {
            return Some(Sources::read(from));
        }
        for _ in 0..READS {
            let before = crate::pipe::tree::light(from);
            let sources = Sources::read(from);
            if before == Ok(key) && crate::pipe::tree::light(from) == Ok(key) {
                return Some(sources);
            }
            if !current() {
                return None;
            }
            pause();
        }
        Some(Err(format!("{}: its files changed while they were read", from.display())))
    }

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
