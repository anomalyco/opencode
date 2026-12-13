//! Plugin source origins, manifest validation, folder walking, content hashing, and PsychoScript
//! `Sources` assembly.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use opencode_plugin_spec::{Compat, ContractVersion, Manifest};
use sha2::{Digest, Sha256};

use crate::catalogs::Catalogs;

/// Where a plugin comes from, highest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Dev,
    Override,
    Bundled,
    User,
}

impl Tier {
    /// Whether it waits for the user's OK before it first runs: anything that isn't shipped with
    /// the app or named on the command line.
    pub fn needs_trust(self) -> bool {
        matches!(self, Self::Override | Self::User)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dev => "Dev",
            Self::Override => "Override",
            Self::Bundled => "Built-in",
            Self::User => "Installed",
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
    /// Non-script metadata/asset files (`plugin.toml`, `icons/*.svg`; `locales/` are packed into
    /// `catalogs` and precompiled scripts live exclusively in `psbc`), build-time precompiled
    /// `.psbc` bytecode, and its catalogs' table.
    Embedded {
        files: &'static [(&'static str, &'static str)],
        psbc: &'static [(&'static str, &'static [u8])],
        catalogs: &'static [u8],
    },
}

/// A plugin folder, or why it doesn't read as one.
pub struct Found {
    pub manifest: Manifest,
    pub origin: Origin,
    pub tier: Tier,
    pub error: Option<String>,
    /// The SHA-256 of its files, when it asks for trust.
    pub hash: Option<String>,
}

/// Build-time JSON form of `plugin.toml` embedded on `wasm32` so `toml_edit` and `winnow` are
/// omitted from the Wasm module.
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

/// Reads and checks a TOML manifest against the contract this host implements.
#[cfg(not(target_arch = "wasm32"))]
pub fn parse(src: &str) -> Result<Manifest, String> {
    let m: Manifest = toml_edit::de::from_str(src).map_err(|e| e.message().to_owned())?;
    validate_manifest(m)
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
    #[cfg(target_arch = "wasm32")]
    let parsed = files
        .iter()
        .find(|(p, _)| *p == MANIFEST_JSON)
        .map(|(_, json)| parse_json(json))?;
    #[cfg(not(target_arch = "wasm32"))]
    let parsed = files
        .iter()
        .find(|(p, _)| *p == "plugin.toml")
        .map(|(_, toml)| parse(toml))?;
    Some(match parsed {
        Ok(manifest) => Found {
            manifest,
            origin: Origin::Embedded {
                files,
                psbc,
                catalogs,
            },
            tier: Tier::Bundled,
            error: None,
            hash: None,
        },
        Err(e) => Found {
            manifest: placeholder("embedded"),
            origin: Origin::Embedded {
                files,
                psbc,
                catalogs,
            },
            tier: Tier::Bundled,
            error: Some(format!("plugin.toml: {e}")),
            hash: None,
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
    let files = read_files(dir);
    let src = files
        .iter()
        .find(|(p, _)| p == "plugin.toml")
        .map(|(_, t)| t.clone())?;
    let folder = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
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
        },
        Err(e) => Found {
            manifest: placeholder(&folder),
            origin,
            tier,
            error: Some(format!("plugin.toml: {e}")),
            hash: None,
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

fn placeholder(id: &str) -> Manifest {
    let json = serde_json::json!({
        "id": id,
        "name": id,
        "version": "0.0.0",
        "contract": ContractVersion::HOST.to_string(),
    });
    serde_json::from_value(json).unwrap_or_else(|_| unreachable_manifest())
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
            folder,
            entry,
        )
    }

    /// Assembles [`rune_psychoscript::Sources`] directly from this origin's files without
    /// cloning embedded `&'static str` entries or duplicating `Origin::Dir` buffers.
    pub fn own_scripts(&self, folder: &str, entry: &str) -> rune_psychoscript::Sources {
        match self {
            Origin::Embedded { files, psbc, .. } => {
                script_sources_with_psbc(files.iter().copied(), psbc, folder, entry)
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
            Origin::Embedded { catalogs, .. } => Catalogs::Table(catalogs),
            Origin::Dir { .. } => Catalogs::folder(files),
        }
    }

    /// Its message catalogs built directly from this origin without cloning its file list.
    pub fn own_catalogs(&self) -> Catalogs {
        match self {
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

/// Plugin folder `dir`'s files, by their path relative to it, sorted. Reads the disk: never on the
/// app's thread.
pub fn read_files(dir: &Path) -> Vec<(String, String)> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = dir;
        Vec::new()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort_unstable();
        out
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        // The entry's type comes with the directory read (no `stat` per entry); only a symlink
        // still follows its target, so a linked folder is walked as `path.is_dir()` did.
        let is_dir = entry
            .file_type()
            .map_or_else(|_| path.is_dir(), |t| t.is_dir() || (t.is_symlink() && path.is_dir()));
        if is_dir {
            walk(root, &path, out);
            continue;
        }
        if let Some(rel) = relative(root, &path)
            && kept(&rel)
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            out.push((rel, text));
        }
    }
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
    if parts.iter().any(|d| d.starts_with('.')) {
        return false;
    }
    let under = |dir: &str, ext: &str| parts.last() == Some(&dir) && name.ends_with(ext);
    is_script(name)
        || name == "plugin.toml"
        || name.ends_with(".json")
        || under("icons", ".svg")
}

/// Sanitizes and interns plugin `plugin`'s `icons/<name>.svg` files as its icons, replacing any
/// prior set for `plugin`. Returns rejected `(name, reason)` pairs for console diagnostics.
pub fn intern_icons(plugin: &str, files: &[(String, String)]) -> Vec<(String, String)> {
    intern_icons_iter(plugin, files.iter().map(|(p, s)| (p.as_str(), s.as_str())))
}

fn intern_icons_iter<'a>(
    plugin: &str,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<(String, String)> {
    let entries: Vec<(&str, &str)> = files
        .into_iter()
        .filter_map(|(path, svg)| {
            let name = path.strip_prefix("icons/")?.strip_suffix(".svg")?;
            (!name.is_empty() && !name.contains('/')).then_some((name, svg))
        })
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
        files.clone().any(|(path, _)| path == p) || psbc.iter().any(|(path, _)| *path == p)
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
    let entry_is_ts =
        entry.ends_with(".tsx") || (entry.ends_with(".ts") && !entry.ends_with(".d.ts"));
    let keep_script = |p: &str| {
        if entry_is_ts {
            is_script(p)
        } else {
            p.ends_with(".js") || p.ends_with(".jsx")
        }
    };
    let mut sources = files
        .filter(|(p, _)| {
            let skip_manifest = cfg!(target_arch = "wasm32") && *p == MANIFEST_JSON;
            keep_script(p) || (p.ends_with(".json") && !p.starts_with("locales/") && !skip_manifest)
        })
        .fold(rune_psychoscript::Sources::new(), |s, (p, text)| s.with(p, text))
        .folder(folder)
        .entry(entry);
    for &(path, bytes) in psbc {
        if keep_script(path) {
            sources.insert_psbc(path, bytes);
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
