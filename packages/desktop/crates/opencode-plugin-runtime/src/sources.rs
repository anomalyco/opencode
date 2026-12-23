//! Plugin source origins, manifest validation, folder walking, content hashing, and PsychoScript
//! `Sources` assembly.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use opencode_plugin_spec::{Compat, ContractVersion, Manifest};
use rune_sha::Sha256;

mod memory;
pub use memory::{from_files, record_key, secret_owner};

use crate::catalogs::{Catalogs, LazyCatalog};

/// Where a plugin comes from, highest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Dev,
    Override,
    Bundled,
    User,
    Package,
}

impl Tier {
    /// Whether it waits for the user's OK before it first runs: anything that isn't shipped with
    /// the app or named on the command line.
    pub fn needs_trust(self) -> bool {
        matches!(self, Self::Override | Self::User | Self::Package)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dev => "Dev",
            Self::Override => "Override",
            Self::Bundled => "Built-in",
            Self::User => "Installed",
            Self::Package => "Package",
        }
    }
}

/// One embedded built-in plugin record `(plugin_id, files, psbc, catalog_table)`.
pub type BuiltinEntry<'a> = (
    &'a str,
    &'a [(&'a str, &'a str)],
    &'a [(&'a str, &'static [u8])],
    &'static [u8],
);

/// A plugin's files: a folder, or the copy built into the binary.
#[derive(Clone, Debug)]
pub enum Origin {
    /// A folder, with its files as they were read: what runs, and what a trust OK was for.
    Dir { dir: PathBuf, files: Arc<[(String, String)]> },
    /// Non-script metadata/asset files (`plugin.manifest.json`, `icons/*.svg`; `locales/` are packed into
    /// `catalogs` and precompiled scripts live exclusively in `psbc`), build-time precompiled
    /// `.psbc` bytecode, and its catalogs' table.
    Embedded {
        files: &'static [(&'static str, &'static str)],
        psbc: &'static [(&'static str, &'static [u8])],
        catalogs: &'static [u8],
        lazy_catalog: Option<&'static LazyCatalog>,
    },
}

/// A plugin folder, or why it doesn't read as one.
#[derive(Clone)]
pub struct Found {
    pub manifest: Manifest,
    pub origin: Origin,
    pub tier: Tier,
    pub error: Option<String>,
    /// The SHA-256 of its files, when it asks for trust.
    pub hash: Option<String>,
    /// Optional user/package configuration options exposed on `ctx.options`.
    pub options: Option<serde_json::Value>,
    /// Optional provenance label (e.g. npm package name & version) shown in trust UI and Settings.
    pub provenance: Option<String>,
    /// Originating server key for remote package plugins (None for local or built-in plugins).
    pub server: Option<String>,
}



/// Build-time JSON form of `plugin.toml` embedded for built-in plugins so startup avoids
/// `rune-toml` parsing on native targets (and `wasm32` omits `rune-toml` entirely).
pub const MANIFEST_JSON: &str = "plugin.manifest.json";

fn validate_manifest(m: Manifest) -> Result<Manifest, String> {
    let id_ok = !m.id.is_empty()
        && m.id.len() <= 64
        && m.id.starts_with(|c: char| c.is_ascii_lowercase())
        && m.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !id_ok {
        return Err(format!(
            "`id` must be lowercase letters, digits and hyphens, starting with a letter (got {:?})",
            m.id
        ));
    }
    let version = ContractVersion::parse(&m.contract)
        .ok_or_else(|| format!("`contract` must be MAJOR.MINOR (got {:?})", m.contract))?;
    if ContractVersion::HOST.runs(version) == Compat::Unsupported {
        return Err(format!(
            "targets contract {version}; this app implements {}",
            ContractVersion::HOST
        ));
    }
    for path in std::iter::once(&m.entry).chain(&m.app) {
        if path.contains("..") || path.starts_with(['/', '\\']) {
            return Err(format!("{path:?} must be a path inside the plugin folder"));
        }
    }
    Ok(m)
}

fn unsupported_toml_value() -> serde_json::Value {
    // Private 1-key object (not `Null`, which `Option<T>` accepts as `None`) so Serde's
    // `IgnoredAny` skips unknown fields while every known `Manifest` field rejects it.
    // Safe only while `Manifest` and its nested structs lack `Value`/map or all-default structs.
    let mut map = serde_json::Map::with_capacity(1);
    map.insert("$__toml_unsupported".to_owned(), serde_json::Value::Null);
    serde_json::Value::Object(map)
}

fn toml_to_json(mut value: rune_toml::Value) -> serde_json::Value {
    // `rune_toml::Value` implements iterative `Drop`, so move payloads out via `&mut`.
    match &mut value {
        rune_toml::Value::String(s) => serde_json::Value::String(std::mem::take(s)),
        rune_toml::Value::Integer(n) => serde_json::Value::Number((*n).into()),
        rune_toml::Value::Float(f) => serde_json::Number::from_f64(*f)
            .map_or_else(unsupported_toml_value, serde_json::Value::Number),
        rune_toml::Value::Bool(b) => serde_json::Value::Bool(*b),
        rune_toml::Value::Datetime(_) => unsupported_toml_value(),
        rune_toml::Value::Array(items) => {
            serde_json::Value::Array(items.drain(..).map(toml_to_json).collect())
        }
        rune_toml::Value::Table(entries) => {
            let mut out = serde_json::Map::with_capacity(entries.len());
            for (key, val) in entries.drain(..) {
                out.insert(key, toml_to_json(val));
            }
            serde_json::Value::Object(out)
        }
    }
}

/// Reads and checks a TOML manifest against the contract this host implements.
pub fn parse(src: &str) -> Result<Manifest, String> {
    // `rune-toml` parses TOML 1.0, so TOML 1.1-only `\xHH` and `\e` escapes are not accepted.
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let value = rune_toml::parse(src).map_err(|e| e.to_string())?;
    // Reuse Manifest's existing StrRead deserializer instead of instantiating a Value tree one.
    parse_json(&toml_to_json(value).to_string())
}

/// Reads and checks a pre-converted JSON manifest (`plugin.manifest.json`) against the contract
/// this host implements.
pub fn parse_json(src: &str) -> Result<Manifest, String> {
    let m: Manifest = serde_json::from_str(src).map_err(|e| e.to_string())?;
    validate_manifest(m)
}

/// Reads an embedded built-in plugin entry `(files, psbc, catalog_table)` into a [`Found`] descriptor.
pub fn read_embedded(
    files: &'static [(&'static str, &'static str)],
    psbc: &'static [(&'static str, &'static [u8])],
    catalogs: &'static [u8],
) -> Option<Found> {
    let parsed = files
        .iter()
        .find(|(p, _)| *p == MANIFEST_JSON)
        .map(|(_, json)| parse_json(json))?;
    Some(match parsed {
        Ok(manifest) => Found {
            manifest,
            origin: Origin::Embedded { files, psbc, catalogs, lazy_catalog: None },
            tier: Tier::Bundled,
            error: None,
            hash: None,
            options: None,
            provenance: None,
            server: None,
        },
        Err(e) => Found {
            manifest: placeholder("embedded"),
            origin: Origin::Embedded { files, psbc, catalogs, lazy_catalog: None },
            tier: Tier::Bundled,
            error: Some(format!("plugin.toml: {e}")),
            hash: None,
            options: None,
            provenance: None,
            server: None,
        },
    })
}

/// Scans `dir` for plugin folders (or a single plugin folder when `tier == Tier::Dev`).
#[cfg(not(target_arch = "wasm32"))]
pub fn scan(tier: Tier, dir: &Path) -> Vec<Found> {
    if tier == Tier::Dev && dir.join("plugin.toml").is_file() {
        return read(tier, dir).into_iter().collect();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join("plugin.toml").is_file())
        .collect();
    dirs.sort_unstable();
    dirs.iter().filter_map(|d| read(tier, d)).collect()
}

/// Reads a single plugin folder `dir` at `tier`.
#[cfg(not(target_arch = "wasm32"))]
pub fn read(tier: Tier, dir: &Path) -> Option<Found> {
    if !dir.join("plugin.toml").is_file() {
        return None;
    }
    let folder = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let files = match read_files_checked(dir) {
        Ok(files) => files,
        Err(err) => {
            return Some(Found {
                manifest: placeholder(&folder),
                origin: Origin::Dir {
                    dir: dir.to_owned(),
                    files: Arc::from([]),
                },
                tier,
                error: Some(err),
                hash: None,
                options: None,
                provenance: None,
                server: None,
            });
        }
    };
    let src = files
        .iter()
        .find(|(p, _)| p == "plugin.toml")
        .map(|(_, t)| t.clone())?;
    let origin = Origin::Dir {
        dir: dir.to_owned(),
        files: files.into(),
    };
    Some(match parse(&src) {
        Ok(manifest) => Found {
            manifest,
            origin,
            tier,
            error: None,
            hash: None,
            options: None,
            provenance: None,
            server: None,
        },
        Err(e) => Found {
            manifest: placeholder(&folder),
            origin,
            tier,
            error: Some(format!("plugin.toml: {e}")),
            hash: None,
            options: None,
            provenance: None,
            server: None,
        },
    })
}

/// Message `key` of built-in `plugin_id` in `lang` from `builtins`, falling back to English.
pub fn builtin_message(
    builtins: &[BuiltinEntry<'_>],
    plugin_id: &str,
    lang: &str,
    key: &str,
) -> Option<&'static str> {
    let (_, _, _, bytes) = builtins.iter().find(|(id, _, _, _)| *id == plugin_id)?;
    let table = Catalogs::Table(bytes);
    match table.get(lang, key).or_else(|| table.get("en", key))? {
        std::borrow::Cow::Borrowed(s) => Some(s),
        std::borrow::Cow::Owned(_) => None,
    }
}

/// Builds a minimal valid placeholder [`Manifest`] for a refused or unreadable plugin folder.
pub fn placeholder_manifest(id: &str, name: &str) -> Manifest {
    let json = serde_json::json!({
        "id": id,
        "name": name,
        "version": "0.0.0",
        "contract": ContractVersion::HOST.to_string(),
    });
    // Reuse Manifest's existing StrRead deserializer instead of instantiating a Value tree one.
    serde_json::from_str(&json.to_string()).unwrap_or_else(|_| unreachable_manifest())
}

fn placeholder(id: &str) -> Manifest {
    placeholder_manifest(id, id)
}

#[allow(clippy::panic)]
fn unreachable_manifest() -> Manifest {
    panic!("a fixed manifest always parses")
}

impl Origin {
    /// Assembles [`rune_psychoscript::Sources`] for the half starting at `entry` (default `init.js`, `init.ts`, `init.tsx`, or `init.jsx`).
    pub fn scripts(
        &self,
        files: &[(String, String)],
        folder: &str,
        entry: &str,
    ) -> rune_psychoscript::Sources {
        let psbc = match self {
            Origin::Embedded { psbc, .. } => *psbc,
            Origin::Dir { .. } => &[],
        };
        script_sources_with_psbc(
            files.iter().map(|(p, s)| (p.as_str(), s.as_str())),
            psbc,
            matches!(self, Origin::Embedded { .. }),
            folder,
            entry,
        )
    }

    /// Assembles [`rune_psychoscript::Sources`] directly from this origin's files without
    /// cloning embedded `&'static str` entries or duplicating `Origin::Dir` buffers.
    pub fn own_scripts(&self, folder: &str, entry: &str) -> rune_psychoscript::Sources {
        match self {
            Origin::Embedded { files, psbc, .. } => {
                script_sources_with_psbc(files.iter().copied(), psbc, true, folder, entry)
            }
            Origin::Dir { files, .. } => script_sources(files, folder, entry),
        }
    }

    /// Like [`Self::own_scripts`], attaching dynamically fetched `.psbc` modules for embedded
    /// built-ins whose bytecode is externalized into lazy `plugins/<id>.psbcpack` files on
    /// `wasm32`.
    #[cfg(target_arch = "wasm32")]
    pub fn own_scripts_with_psbc(
        &self,
        folder: &str,
        entry: &str,
        extra_psbc: &[(Box<str>, Box<[u8]>)],
    ) -> rune_psychoscript::Sources {
        match self {
            Origin::Embedded { files, psbc, .. } => {
                script_sources_with_extra_psbc(files.iter().copied(), psbc, extra_psbc, true, folder, entry)
            }
            Origin::Dir { files, .. } => script_sources(files, folder, entry),
        }
    }

    /// Every file, by its path relative to the plugin folder: a folder's as they were read, never
    /// read again.
    pub fn files(&self) -> Vec<(String, String)> {
        match self {
            Origin::Embedded { files, .. } => files
                .iter()
                .map(|(p, s)| ((*p).to_owned(), (*s).to_owned()))
                .collect(),
            Origin::Dir { files, .. } => files.to_vec(),
        }
    }

    pub fn dir(&self) -> Option<&Path> {
        match self {
            Origin::Dir { dir, .. } => Some(dir),
            Origin::Embedded { .. } => None,
        }
    }

    /// Its message catalogs: a built-in's table as it lies in the binary; a folder's from its
    /// `files`, each language parsed the first time a string is read in it.
    pub fn catalogs(&self, files: &[(String, String)]) -> Catalogs {
        match self {
            Origin::Embedded { .. } => self.own_catalogs(),
            Origin::Dir { .. } => Catalogs::folder(files),
        }
    }

    /// Its message catalogs built directly from this origin without cloning its file list.
    pub fn own_catalogs(&self) -> Catalogs {
        match self {
            Origin::Embedded { lazy_catalog: Some(lazy), .. } => Catalogs::Lazy(lazy),
            Origin::Embedded { catalogs, .. } => Catalogs::Table(catalogs),
            Origin::Dir { files, .. } => Catalogs::folder_shared(Arc::clone(files)),
        }
    }

    /// Sanitizes and interns this origin's `icons/<name>.svg` files without cloning its sources.
    pub fn intern_icons(&self, plugin: &str) -> Vec<(String, String)> {
        match self {
            Origin::Embedded { files, .. } => intern_icons_iter(plugin, files.iter().copied()),
            Origin::Dir { files, .. } => intern_icons(plugin, files),
        }
    }

    /// Pre-sanitizes embedded `icons/<name>.svg` files fenced by [`crate::icons::rest_generation`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn prewarm_icons(&self, rest_gen: u64) {
        if let Origin::Embedded { files, .. } = self { crate::icons::prewarm_static_files_at(files, rest_gen); }
    }

    /// The SHA-256 of every file (and embedded `.psbc` bytecode) in this origin without cloning
    /// its file list.
    pub fn content_hash(&self) -> String {
        match self {
            Origin::Embedded { files, psbc, .. } => content_hash_bytes_iter(
                files
                    .iter()
                    .map(|&(p, s)| (p, s.as_bytes()))
                    .chain(psbc.iter().copied()),
            ),
            Origin::Dir { files, .. } => content_hash(files),
        }
    }

    /// Where the plugin is, for people: its folder, or "Built into the app".
    pub fn describe(&self) -> String {
        self.dir()
            .map_or_else(|| "Built into the app".to_owned(), |d| d.display().to_string())
    }
}

/// Hardening limits for walking a plugin folder on disk.
#[cfg(not(target_arch = "wasm32"))]
const MAX_WALK_DEPTH: usize = 16;
const MAX_PLUGIN_FILES: usize = 512;
const MAX_PLUGIN_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PLUGIN_TOTAL_BYTES: u64 = 16 * 1024 * 1024;

/// Directory names always skipped while walking a plugin folder (package managers, build outputs,
/// and VCS/hidden folders).
fn skipped_dir_name(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "target")
}

/// Plugin folder `dir`'s files, by their path relative to it, sorted. Reads the disk: never on the
/// app's thread. Skips `node_modules`, `target`, dot-directories, symlink escapes outside `dir`,
/// and enforces file-count / byte caps.
pub fn read_files(dir: &Path) -> Vec<(String, String)> {
    read_files_matching(dir, |_| true, |_| true)
}

/// Like [`read_files`], skipping subdirectories where `visit_dir(rel)` is `false` and files where
/// `keep(rel)` is `false` (in addition to `skipped_dir_name` and [`kept`]).
pub fn read_files_matching(
    dir: &Path,
    visit_dir: impl Fn(&str) -> bool,
    keep: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (dir, visit_dir, keep);
        Vec::new()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        read_files_checked_with(dir, &visit_dir, &keep).unwrap_or_default()
    }
}

/// Reads plugin folder `dir`'s kept files with strict symlink confinement and resource caps,
/// returning `Err(reason)` if the folder exceeds file-count or byte limits.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_files_checked(dir: &Path) -> Result<Vec<(String, String)>, String> {
    let all = |_: &str| true;
    read_files_checked_with(dir, &all, &all)
}

#[cfg(not(target_arch = "wasm32"))]
fn read_files_checked_with(
    dir: &Path,
    visit_dir: &dyn Fn(&str) -> bool,
    keep: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, String)>, String> {
    let Ok(canon_root) = std::fs::canonicalize(dir) else {
        return Ok(Vec::new());
    };
    let mut state = WalkState {
        canon_root: canon_root.clone(),
        visited_dirs: std::collections::HashSet::from([canon_root.clone()]),
        visit_dir,
        keep,
        out: Vec::new(),
        total_bytes: 0,
    };
    walk(&canon_root, &canon_root, 0, &mut state)?;
    state.out.sort_unstable();
    Ok(state.out)
}

#[cfg(not(target_arch = "wasm32"))]
struct WalkState<'a> {
    canon_root: PathBuf,
    visited_dirs: std::collections::HashSet<PathBuf>,
    visit_dir: &'a dyn Fn(&str) -> bool,
    keep: &'a dyn Fn(&str) -> bool,
    out: Vec<(String, String)>,
    total_bytes: u64,
}

#[cfg(not(target_arch = "wasm32"))]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 { return true; }
    }
    meta.file_type().is_symlink()
}

#[cfg(not(target_arch = "wasm32"))]
enum EntryKind { Link, Dir, File }

#[cfg(not(target_arch = "wasm32"))]
fn entry_kind(entry: &std::fs::DirEntry, path: &Path) -> Option<EntryKind> {
    #[cfg(windows)]
    let ft = {
        let meta = entry.metadata().or_else(|_| std::fs::symlink_metadata(path)).ok()?;
        if is_reparse_point(&meta) { return Some(EntryKind::Link); }
        meta.file_type()
    };
    #[cfg(not(windows))]
    let ft = entry.file_type().or_else(|_| std::fs::symlink_metadata(path).map(|m| m.file_type())).ok()?;
    if ft.is_symlink() { Some(EntryKind::Link) }
    else if ft.is_dir() { Some(EntryKind::Dir) }
    else if ft.is_file() { Some(EntryKind::File) }
    else { None }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_bounded_utf8(path: &Path, max_bytes: u64, no_follow: bool) -> Result<Option<String>, String> {
    use std::io::Read as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    if no_follow {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    if no_follow {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let Ok(file) = opts.open(path) else { return Ok(None) };
    let Ok(meta) = file.metadata() else { return Ok(None) };
    if !meta.is_file() || (no_follow && is_reparse_point(&meta)) { return Ok(None); }
    if meta.len() > max_bytes {
        return Err(format!(
            "plugin file exceeds {} MiB limit",
            max_bytes / (1024 * 1024)
        ));
    }
    let mut bytes = Vec::with_capacity((meta.len().min(max_bytes) as usize).saturating_add(1));
    if file.take(max_bytes.saturating_add(1)).read_to_end(&mut bytes).is_err() {
        return Ok(None);
    }
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "plugin file exceeds {} MiB limit",
            max_bytes / (1024 * 1024)
        ));
    }
    Ok(String::from_utf8(bytes).ok())
}

#[cfg(not(target_arch = "wasm32"))]
fn walk(root: &Path, dir: &Path, depth: usize, state: &mut WalkState<'_>) -> Result<(), String> {
    if depth >= MAX_WALK_DEPTH { return Ok(()); }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(kind) = entry_kind(&entry, &path) else { continue };
        let (is_dir, canon) = match kind {
            EntryKind::Dir => (true, None),
            EntryKind::File => (false, None),
            EntryKind::Link => {
                let Ok(canon) = std::fs::canonicalize(&path) else { continue };
                if !canon.starts_with(&state.canon_root) {
                    // Symlink escapes the plugin root: ignore it.
                    continue;
                }
                let Ok(meta) = std::fs::metadata(&canon) else { continue };
                if meta.is_dir() { (true, Some(canon)) }
                else if meta.is_file() { (false, Some(canon)) }
                else { continue }
            }
        };
        if is_dir {
            if skipped_dir_name(&entry.file_name().to_string_lossy()) { continue; }
            let Some(rel) = relative(root, &path) else { continue };
            if !(state.visit_dir)(&rel) { continue; }
            // Re-canonicalize before recursing so stale `DirEntry` type metadata cannot escape on swap.
            let Some(canon_dir) = canon.or_else(|| {
                std::fs::canonicalize(&path).ok().filter(|c| c.starts_with(&state.canon_root))
            }) else { continue };
            if !state.visited_dirs.insert(canon_dir) {
                // Prevent symlink loops within the plugin folder.
                continue;
            }
            walk(root, &path, depth + 1, state)?;
            continue;
        }
        let Some(rel) = relative(root, &path) else { continue };
        if !kept(&rel) || !(state.keep)(&rel) { continue; }
        if state.out.len() >= MAX_PLUGIN_FILES {
            return Err(format!("plugin folder exceeds {MAX_PLUGIN_FILES} file limit"));
        }
        let target = canon.as_deref().unwrap_or(&path);
        let Some(text) = read_bounded_utf8(target, MAX_PLUGIN_FILE_BYTES, canon.is_none())? else { continue };
        state.total_bytes = state.total_bytes.saturating_add(text.len() as u64);
        if state.total_bytes > MAX_PLUGIN_TOTAL_BYTES {
            return Err(format!(
                "plugin folder exceeds {} MiB total size limit",
                MAX_PLUGIN_TOTAL_BYTES / (1024 * 1024)
            ));
        }
        state.out.push((rel, text));
    }
    Ok(())
}

/// `path` under plugin folder `root`, `/`-separated.
pub fn relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut out = String::with_capacity(rel.as_os_str().len());
    for (i, c) in rel.components().enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(&c.as_os_str().to_string_lossy());
    }
    Some(out)
}

/// Whether `path` is a runnable JavaScript, JSX, TypeScript, or TSX module (skipping `.d.ts`
/// declarations).
pub fn is_script(path: &str) -> bool {
    path.ends_with(".js")
        || path.ends_with(".jsx")
        || path.ends_with(".tsx")
        || (path.ends_with(".ts") && !path.ends_with(".d.ts"))
}

/// Whether a plugin runs from the file at `rel`: its manifest, JS/JSX/TS/TSX modules (`.js`,
/// `.jsx`, `.ts`, `.tsx`, excluding `.d.ts`), JSON data and `locales/*.json` catalogs (plus
/// `locales/fill/*.json`, see [`Catalogs`]), and `icons/*.svg` icons, outside hidden folders.
pub fn kept(rel: &str) -> bool {
    let mut parts: Vec<&str> = rel.split('/').collect();
    let Some(name) = parts.pop() else {
        return false;
    };
    if parts.iter().any(|d| skipped_dir_name(d)) {
        return false;
    }
    let is_icon = parts.first() == Some(&"icons") && parts.len() <= 3 && name.ends_with(".svg");
    is_script(name)
        || name == "plugin.toml"
        || name.ends_with(".json")
        || name.ends_with(".html")
        || name.ends_with(".css")
        || name.ends_with(".wgsl")
        || is_icon
}

/// Sanitizes and interns plugin `plugin`'s `icons/<name>.svg` files as its icons, replacing any
/// prior set for `plugin`. Returns rejected `(name, reason)` pairs for console diagnostics.
pub fn intern_icons(plugin: &str, files: &[(String, String)]) -> Vec<(String, String)> {
    intern_icons_iter(plugin, files.iter().map(|(p, s)| (p.as_str(), s.as_str())))
}

pub(crate) fn icon_name(path: &str) -> Option<&str> {
    let name = path.strip_prefix("icons/")?.strip_suffix(".svg")?;
    let segs = name.split('/').count();
    (!name.is_empty() && segs <= 3 && name.split('/').all(|s| !s.is_empty())).then_some(name)
}

fn intern_icons_iter<'a>(
    plugin: &str,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<(String, String)> {
    let entries: Vec<(&str, &str)> = files
        .into_iter()
        .filter_map(|(path, svg)| icon_name(path).map(|name| (name, svg)))
        .collect();
    crate::icons::replace_plugin(plugin, &entries)
}

/// The script sources of the half that starts at `entry` (defaults to `init.js`, falling back
/// to `init.ts` -> `init.tsx` -> `init.jsx` when `init.js` is absent).
pub fn script_sources(
    files: &[(String, String)],
    folder: &str,
    entry: &str,
) -> rune_psychoscript::Sources {
    script_sources_with_psbc(
        files.iter().map(|(p, s)| (p.as_str(), s.as_str())),
        &[],
        false,
        folder,
        entry,
    )
}

/// Assembles [`rune_psychoscript::Sources`] from raw source/JSON `files` plus zero-copy
/// build-time precompiled `.psbc` bytecode. Embedded built-ins omit duplicate raw script text
/// once compiled, so default entry detection and script filtering inspect both `files` and
/// `psbc` and attach matching `.psbc` modules directly.
fn script_sources_with_psbc<'a>(
    files: impl Iterator<Item = (&'a str, &'a str)> + Clone,
    psbc: &'static [(&'static str, &'static [u8])],
    embedded: bool,
    folder: &str,
    entry: &str,
) -> rune_psychoscript::Sources {
    script_sources_with_extra_psbc(files, psbc, &[], embedded, folder, entry)
}

fn script_sources_with_extra_psbc<'a>(
    files: impl Iterator<Item = (&'a str, &'a str)> + Clone,
    psbc: &'static [(&'static str, &'static [u8])],
    extra_psbc: &[(Box<str>, Box<[u8]>)],
    embedded: bool,
    folder: &str,
    entry: &str,
) -> rune_psychoscript::Sources {
    const DEFAULT_ENTRIES: [&str; 4] = [
        rune_psychoscript::ENTRY,
        rune_psychoscript::ENTRY_TS,
        rune_psychoscript::ENTRY_TSX,
        rune_psychoscript::ENTRY_JSX,
    ];
    let has = |p: &str| {
        files.clone().any(|(path, _)| path == p)
            || psbc.iter().any(|(path, _)| *path == p)
            || extra_psbc.iter().any(|(path, _)| path.as_ref() == p)
    };
    let entry = if entry.is_empty() || (entry == rune_psychoscript::ENTRY && !has(entry)) {
        DEFAULT_ENTRIES
            .iter()
            .copied()
            .find(|candidate| has(candidate))
            .unwrap_or(rune_psychoscript::ENTRY)
    } else {
        entry
    };
    let keep_script = is_script;
    let mut sources = files
        .filter(|(p, _)| {
            let skip_manifest = embedded && *p == MANIFEST_JSON;
            keep_script(p)
                || (p.ends_with(".json") && !p.starts_with("locales/") && !skip_manifest)
        })
        .fold(rune_psychoscript::Sources::new(), |s, (p, text)| s.with(p, text))
        .folder(folder)
        .entry(entry);
    for &(path, bytes) in psbc {
        if keep_script(path) {
            sources.insert_psbc(path, bytes);
        }
    }
    for (path, bytes) in extra_psbc {
        if keep_script(path) {
            sources.insert_psbc(path.as_ref(), std::borrow::Cow::Owned(bytes.to_vec()));
        }
    }
    sources
}

/// The SHA-256 of every file the plugin runs from: what trusting it means.
pub fn content_hash(files: &[(String, String)]) -> String {
    content_hash_bytes_iter(files.iter().map(|(p, s)| (p.as_str(), s.as_bytes())))
}

fn content_hash_bytes_iter<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> String {
    let mut h = Sha256::new();
    for (path, bytes) in files {
        h.update(path.as_bytes());
        h.update([0]);
        h.update(bytes);
        h.update([0]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
