//! Desktop plugin source discovery, embedded built-ins table, and `--plugin-dir` scanning,
//! delegating core origin/manifest/hashing primitives to `opencode_plugin_runtime::sources`.

pub use opencode_plugin_runtime::sources::{Found, Origin, Tier, content_hash};

/// Sanitizes and interns `plugin`'s `icons/<name>.svg` files, logging any rejected icons to the
/// plugin console.
pub fn intern_icons(plugin: &str, files: &[(String, String)]) {
    log_rejected_icons(plugin, opencode_plugin_runtime::sources::intern_icons(plugin, files));
}

/// Sanitizes and interns `plugin`'s `icons/<name>.svg` files directly from `origin` without
/// cloning its source files.
pub fn intern_origin_icons(plugin: &str, origin: &Origin) {
    log_rejected_icons(plugin, origin.intern_icons(plugin));
}

fn log_rejected_icons(plugin: &str, rejected: Vec<(String, String)>) {
    if rejected.is_empty() {
        return;
    }
    let console_push = super::sources_host::env().console_push;
    for (name, reason) in rejected {
        console_push(
            plugin,
            rune_psychoscript::LogLevel::Warn,
            &format!("icons/{name}.svg ignored: {reason}"),
        );
    }
}

#[cfg(all(not(target_arch = "wasm32"), any(disk_builtins, debug_assertions)))]
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

#[cfg(not(disk_builtins))]
mod embedded {
    include!(concat!(env!("OUT_DIR"), "/js_builtins.rs"));
}

/// Registers desktop's and `opencode-plugin-runtime`'s build-time precompiled host JS chunks with
/// `opencode_plugin_runtime::chunk` once per process so embedded builds (packaged/release native
/// and `wasm32`) decode every host JS helper via `CompiledModule::from_bytes` without compiling
/// JavaScript at runtime.
pub(crate) fn register_host_chunks() {
    #[cfg(not(disk_builtins))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            opencode_plugin_runtime::chunk::register_precompiled(embedded::HOST_CHUNKS);
        });
    }
}

/// Pre-decodes every registered build-time `.psbc` host JS chunk off-thread so mounting the first
/// plugin VM reuses decoded bytecode from `opencode_plugin_runtime::chunk` instead of decoding on
/// the UI thread. Aborts immediately if `chunk`'s rest generation advances past `rest_gen`, is
/// idempotent across concurrent calls, and is a no-op under `cfg(disk_builtins)` where
/// `embedded::HOST_CHUNKS` is empty.
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::plugin_host::runtime) fn prewarm_boot_host_chunks(
    #[cfg_attr(disk_builtins, allow(unused_variables))] rest_gen: u64,
) {
    #[cfg(not(disk_builtins))]
    {
        if opencode_plugin_runtime::chunk::rest_generation() != rest_gen {
            return;
        }
        register_host_chunks();
        for &(name, _) in embedded::HOST_CHUNKS {
            if !opencode_plugin_runtime::chunk::prewarm_precompiled(name, rest_gen) {
                break;
            }
        }
    }
}

#[cfg(disk_builtins)]
mod disk {
    use std::path::Path;
    use std::sync::OnceLock;

    pub(super) fn root() -> &'static Path {
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../plugins"))
    }

    /// Built-in `(id, contributions, signals)` scanned lazily from `plugins/` on disk, matching
    /// `apps/desktop/build.rs`'s `BUILTINS`, `CONTRIBUTIONS`, and `SIGNALS`.
    pub(super) fn index() -> &'static [(&'static str, &'static [&'static str], &'static [&'static str])] {
        type Index = Vec<(&'static str, &'static [&'static str], &'static [&'static str])>;
        static INDEX: OnceLock<Index> = OnceLock::new();
        INDEX.get_or_init(|| {
            let mut dirs: Vec<_> = std::fs::read_dir(root()).into_iter().flatten().flatten().map(|e| e.path()).collect();
            dirs.sort_unstable();
            let mut out = Vec::new();
            for dir in dirs {
                if !dir.join("plugin.toml").is_file() {
                    continue;
                }
                let Some(name) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
                let files = opencode_plugin_runtime::sources::read_files_matching(
                    &dir,
                    |rel| rel != "locales",
                    opencode_plugin_runtime::sources::is_script,
                );
                // Borrow kinds straight from the sources (no per-match `String` or per-file `Vec`),
                // then sort + dedup before leaking so only unique names stay resident.
                let mut kinds: Vec<&str> = files
                    .iter()
                    .flat_map(|(_, src)| src.split("ctx.Add").skip(1).filter_map(|rest| rest.split_once('(').map(|(k, _)| k)))
                    .filter(|k| !k.is_empty() && k.chars().all(char::is_alphanumeric))
                    .collect();
                kinds.sort_unstable();
                kinds.dedup();
                let kinds: Vec<&'static str> = kinds.into_iter().map(|k| &*Box::leak(Box::<str>::from(k))).collect();
                let mut sigs: Vec<String> = files
                    .iter()
                    .flat_map(|(_, src)| extract_signals(src))
                    .collect();
                sigs.sort_unstable();
                sigs.dedup();
                let sigs: Vec<&'static str> = sigs.into_iter().map(|s| &*Box::leak(s.into_boxed_str())).collect();
                let id: &'static str = Box::leak(name.into_boxed_str());
                let kinds: &'static [&'static str] = Box::leak(kinds.into_boxed_slice());
                let sigs: &'static [&'static str] = Box::leak(sigs.into_boxed_slice());
                out.push((id, kinds, sigs));
            }
            out
        })
    }

    fn extract_signals(src: &str) -> Vec<String> {
        let mut out = Vec::new();
        for marker in [".Connect(", ".Once("] {
            let mut rest = src;
            while let Some(pos) = rest.find(marker) {
                let ident = rest[..pos]
                    .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
                    .next()
                    .unwrap_or("");
                if let Some((left, sig)) = ident.rsplit_once('.') {
                    let svc = left.rsplit('.').next().unwrap_or(left);
                    if svc.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
                        && sig.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
                    {
                        out.push([svc, ".", sig].concat());
                    }
                }
                rest = &rest[pos + marker.len()..];
            }
        }
        out
    }

    pub(super) fn message(plugin_id: &str, lang: &str, key: &str) -> Option<&'static str> {
        use rustc_hash::FxHashMap;
        use std::sync::Mutex;
        type LangMessages = FxHashMap<String, Option<&'static str>>;
        type PluginMessages = FxHashMap<String, LangMessages>;
        type MessageCache = Mutex<FxHashMap<String, PluginMessages>>;
        static CACHE: OnceLock<MessageCache> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(FxHashMap::default()));
        let cached = cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(plugin_id)?.get(lang)?.get(key).copied());
        if let Some(cached) = cached {
            return cached;
        }
        let matches_lang = |code: &str| code == lang || code == "en";
        let is_locale = |rel: &str| {
            rel.strip_prefix("locales/")
                .and_then(|s| s.strip_suffix(".json"))
                .is_some_and(|s| matches_lang(s) || s.strip_prefix("fill/").is_some_and(matches_lang))
        };
        let files = opencode_plugin_runtime::sources::read_files_matching(
            &root().join(plugin_id),
            |rel| rel == "locales" || rel == "locales/fill",
            is_locale,
        );
        let catalogs = opencode_plugin_runtime::catalogs::Catalogs::folder(&files);
        let text = catalogs.get(lang, key).or_else(|| catalogs.get("en", key)).map(|s| {
            let leaked: &'static str = Box::leak(s.into_owned().into_boxed_str());
            leaked
        });
        {
            let lock = cache.lock();
            if let Ok(mut guard) = lock {
                guard
                    .entry(plugin_id.to_owned())
                    .or_default()
                    .entry(lang.to_owned())
                    .or_default()
                    .insert(key.to_owned(), text);
            }
        }
        text
    }
}


#[cfg(all(debug_assertions, not(disk_builtins), not(target_arch = "wasm32")))]
fn repo_root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../plugins"))
}

#[cfg(all(not(target_arch = "wasm32"), any(disk_builtins, debug_assertions)))]
fn read_dir_builtin(root: &Path, id: &str) -> Option<Found> {
    if id.is_empty() || id == "." || id == ".." || id.contains(['/', '\\']) {
        return None;
    }
    opencode_plugin_runtime::sources::read(Tier::Bundled, &root.join(id)).filter(|f| f.manifest.id == id)
}

#[cfg(all(not(disk_builtins), bundle_plugin_catalogs, not(bundle_assets)))]
fn find_catalog_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    // Matches `opencode-i18n`: build profile dir, Windows install dir, and flat Linux dirs.
    let beside = exe_dir.join("plugin-catalogs");
    if beside.is_dir() {
        return Some(beside);
    }
    // Packaged Linux installs (`.deb`, `.rpm`, `.tar.zst`, AppImage): `<prefix>/share/<slug>/plugin-catalogs`.
    #[cfg(target_os = "linux")]
    if let Some(exe_name) = exe.file_name()
        && let Some(share) = exe_dir.parent().map(|p| p.join("share").join(exe_name).join("plugin-catalogs"))
        && share.is_dir()
    {
        return Some(share);
    }
    if exe_dir.file_name().is_some_and(|n| n == "examples" || n == "deps")
        && let Some(parent) = exe_dir.parent().map(|p| p.join("plugin-catalogs"))
        && parent.is_dir()
    {
        return Some(parent);
    }
    None
}

#[cfg(all(not(disk_builtins), bundle_plugin_catalogs, not(bundle_assets)))]
fn catalog_dir() -> Option<&'static PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let found = find_catalog_dir();
        if found.is_none() {
            opencode_kernel::diag_eprintln!("plugin-catalogs: directory missing; falling back to embedded English catalogs");
        }
        found
    })
    .as_ref()
}

/// Bounded read of `<dir>/<id>.bin` verified against `expected_len` and its 128-bit FNV-1a digest.
/// Closes the file handle immediately (no persistent file-mapping locks during Windows updates).
#[cfg(all(not(disk_builtins), bundle_plugin_catalogs, not(bundle_assets)))]
fn read_catalog(dir: &std::path::Path, id: &str, expected_len: usize, h1: u64, h2: u64) -> Result<&'static [u8], String> {
    use std::io::Read as _;
    let path = dir.join(format!("{id}.bin"));
    let file = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let expected_u64 = u64::try_from(expected_len).map_err(|_| "expected length overflow".to_owned())?;
    let meta_len = file.metadata().map_err(|e| e.to_string())?.len();
    if meta_len != expected_u64 {
        return Err(format!("size mismatch ({meta_len} bytes, expected {expected_len})"));
    }
    let mut buf = Vec::with_capacity(expected_len);
    file.take(expected_u64.saturating_add(1)).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    if buf.len() != expected_len {
        return Err(format!("read {} bytes, expected {expected_len}", buf.len()));
    }
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for &byte in &buf {
        hash = (hash ^ u128::from(byte)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    if ((hash >> 64) as u64, hash as u64) != (h1, h2) {
        return Err("digest mismatch (stale or corrupt catalog)".to_owned());
    }
    Ok(Box::leak(buf.into_boxed_slice()))
}

#[cfg(all(not(disk_builtins), bundle_plugin_catalogs))]
fn mapped_catalog(id: &str, fallback: &'static [u8]) -> &'static [u8] {
    use std::sync::OnceLock;
    static SLOTS: OnceLock<Box<[OnceLock<&'static [u8]>]>> = OnceLock::new();
    let Some(idx) = embedded::CATALOG_SIZES.iter().position(|&(name, _, _, _)| name == id) else {
        return fallback;
    };
    let slots = SLOTS.get_or_init(|| (0..embedded::CATALOG_SIZES.len()).map(|_| OnceLock::new()).collect());
    slots[idx].get_or_init(|| {
        #[cfg(bundle_assets)]
        {
            let expected_len = embedded::CATALOG_SIZES[idx].1;
            crate::bundle::map(&format!("plugin-catalogs/{id}.bin"))
                .filter(|bytes| bytes.len() == expected_len)
                .unwrap_or_else(|| {
                    opencode_kernel::diag_eprintln!(
                        "plugin-catalogs/{id}.bin: missing or size mismatch in app bundle; falling back to English"
                    );
                    fallback
                })
        }
        #[cfg(not(bundle_assets))]
        {
            let (_, expected_len, h1, h2) = embedded::CATALOG_SIZES[idx];
            let Some(dir) = catalog_dir() else { return fallback };
            match read_catalog(dir, id, expected_len, h1, h2) {
                Ok(bytes) => bytes,
                Err(err) => {
                    opencode_kernel::diag_eprintln!("plugin-catalogs/{id}.bin: {err}; falling back to English");
                    fallback
                }
            }
        }
    })
}

/// Relative paths (`plugin-catalogs/<id>.bin`) of externalized built-in plugin catalogs for Linux
/// updater staging (`LinuxUpdateConfig::extra_share_files`), or empty when embedded.
#[cfg(target_os = "linux")]
pub fn bundled_catalog_share_files() -> &'static [&'static str] {
    #[cfg(all(not(disk_builtins), bundle_plugin_catalogs))]
    { embedded::CATALOG_SHARE_FILES }
    #[cfg(any(disk_builtins, not(bundle_plugin_catalogs)))]
    { &[] }
}

#[cfg(all(not(disk_builtins), bundle_assets))]
mod psbc_pack {
    use std::sync::OnceLock;

    use super::embedded;

    const PSBP_MAGIC: &[u8; 4] = b"PSBP";
    const PSBP_VERSION: u32 = 1;
    /// Must stay in sync with `apps/desktop/web_plugins.rs` (`MAX_PACK_BYTES`, `MAX_PACK_MODULES`).
    const MAX_PLUGIN_PACK_BYTES: usize = 4 * 1024 * 1024;
    const MAX_PACK_ENTRIES: usize = 1024;
    const FNV1A_64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV1A_64_PRIME: u64 = 0x0100_0000_01b3;

    type PackSlice = &'static [(&'static str, &'static [u8])];

    pub(super) enum Pack {
        NotExternalized,
        Loaded(PackSlice),
        Failed,
    }

    pub(super) fn load(id: &str) -> Pack {
        static SLOTS: OnceLock<Box<[OnceLock<Option<PackSlice>>]>> = OnceLock::new();
        let Some(idx) = embedded::PSBC_PACKS.iter().position(|(name, _)| *name == id) else {
            return Pack::NotExternalized;
        };
        let expected_hash = embedded::PSBC_PACKS[idx].1;
        let slots = SLOTS.get_or_init(|| {
            (0..embedded::PSBC_PACKS.len()).map(|_| OnceLock::new()).collect()
        });
        let cached = *slots[idx].get_or_init(|| match map_and_decode(id, expected_hash) {
            Ok(modules) => Some(modules),
            Err(err) => {
                eprintln!("plugin-packs/{id}.psbcpack: {err}");
                None
            }
        });
        cached.map_or(Pack::Failed, Pack::Loaded)
    }

    fn map_and_decode(id: &str, expected_hash: &str) -> Result<PackSlice, String> {
        if id.is_empty() || id == "." || id == ".." || id.contains(['/', '\\']) {
            return Err("invalid plugin id".to_owned());
        }
        let bytes = crate::bundle::map(&format!("plugin-packs/{id}.psbcpack"))
            .ok_or_else(|| "missing, empty, or unreadable in app bundle".to_owned())?;
        decode(bytes, expected_hash)
    }

    fn fnv1a_64_hex(bytes: &[u8]) -> String {
        let mut h = FNV1A_64_OFFSET;
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(FNV1A_64_PRIME);
        }
        format!("{h:016x}")
    }

    fn take_slice<'a>(bytes: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], String> {
        let end = pos.checked_add(len).ok_or_else(|| "length overflow".to_owned())?;
        let slice = bytes.get(*pos..end).ok_or_else(|| "truncated pack".to_owned())?;
        *pos = end;
        Ok(slice)
    }

    fn take_u32(bytes: &[u8], pos: &mut usize) -> Result<u32, String> {
        let raw = take_slice(bytes, pos, 4)?;
        let arr: [u8; 4] = raw.try_into().map_err(|_| "truncated pack".to_owned())?;
        Ok(u32::from_le_bytes(arr))
    }

    fn decode(bytes: &'static [u8], expected_hash: &str) -> Result<PackSlice, String> {
        if bytes.len() > MAX_PLUGIN_PACK_BYTES {
            return Err(format!("exceeds {MAX_PLUGIN_PACK_BYTES} bytes"));
        }
        let actual_hash = fnv1a_64_hex(bytes);
        if actual_hash != expected_hash {
            return Err(format!("hash mismatch (expected {expected_hash}, got {actual_hash})"));
        }
        let mut pos = 0usize;
        let magic = take_slice(bytes, &mut pos, 4)?;
        if magic != PSBP_MAGIC {
            return Err("invalid header magic".to_owned());
        }
        let version = take_u32(bytes, &mut pos)?;
        if version != PSBP_VERSION {
            return Err(format!("unsupported version {version}"));
        }
        let count = usize::try_from(take_u32(bytes, &mut pos)?)
            .map_err(|_| "module count overflow".to_owned())?;
        if count > MAX_PACK_ENTRIES {
            return Err(format!("too many modules ({count})"));
        }
        let mut modules: Vec<(&'static str, &'static [u8])> = Vec::with_capacity(count);
        for _ in 0..count {
            let path_len = usize::try_from(take_u32(bytes, &mut pos)?)
                .map_err(|_| "module path length overflow".to_owned())?;
            let path_raw = take_slice(bytes, &mut pos, path_len)?;
            let path = std::str::from_utf8(path_raw)
                .map_err(|_| "module path is not valid UTF-8".to_owned())?;
            if path.is_empty() || path.starts_with('/') || path.contains(['\\', '\0']) || path.contains("..") {
                return Err(format!("invalid module path `{path}`"));
            }
            let psbc_len = usize::try_from(take_u32(bytes, &mut pos)?)
                .map_err(|_| "module bytecode length overflow".to_owned())?;
            let psbc_raw = take_slice(bytes, &mut pos, psbc_len)?;
            modules.push((path, psbc_raw));
        }
        if pos != bytes.len() {
            return Err("unexpected trailing bytes".to_owned());
        }
        let leaked: PackSlice = Box::leak(modules.into_boxed_slice());
        Ok(leaked)
    }
}

/// Returns `origin` with built-in `id`'s lazily mapped, hash-verified `.psbcpack` slice attached
/// when `cfg(bundle_assets)` externalized its bytecode; leaves all other origins unchanged.
/// Never called during `builtins()` enumeration, so dormant plugins stay unmapped until started.
#[cfg(all(not(disk_builtins), bundle_assets))]
pub(super) fn resolve_bundled_origin(id: &str, origin: &Origin) -> Result<Origin, String> {
    let Origin::Embedded { files, psbc, catalogs, lazy_catalog } = origin else {
        return Ok(origin.clone());
    };
    if !psbc.is_empty() {
        return Ok(origin.clone());
    }
    match psbc_pack::load(id) {
        psbc_pack::Pack::NotExternalized => Ok(origin.clone()),
        psbc_pack::Pack::Loaded(loaded) => Ok(Origin::Embedded {
            files,
            psbc: loaded,
            catalogs,
            lazy_catalog: *lazy_catalog,
        }),
        psbc_pack::Pack::Failed => {
            Err(format!("plugin `{id}` bytecode pack failed to load from app bundle"))
        }
    }
}

#[cfg(not(disk_builtins))]
struct EmbeddedBuiltin {
    manifest: opencode_plugin_spec::Manifest,
    files: &'static [(&'static str, &'static str)],
    psbc: &'static [(&'static str, &'static [u8])],
    catalogs: &'static [u8],
    #[cfg(bundle_plugin_catalogs)]
    lazy_catalog: Option<opencode_plugin_runtime::catalogs::LazyCatalog>,
    error: Option<String>,
}

#[cfg(not(disk_builtins))]
impl EmbeddedBuiltin {
    fn to_found(&'static self) -> Found {
        Found {
            manifest: self.manifest.clone(),
            origin: Origin::Embedded {
                files: self.files,
                psbc: self.psbc,
                catalogs: self.catalogs,
                #[cfg(bundle_plugin_catalogs)]
                lazy_catalog: self.lazy_catalog.as_ref(),
                #[cfg(not(bundle_plugin_catalogs))]
                lazy_catalog: None,
            },
            tier: Tier::Bundled,
            error: self.error.clone(),
            hash: None,
            options: None,
            provenance: None,
            server: None,
        }
    }
}

#[cfg(not(disk_builtins))]
fn embedded_builtins() -> &'static [EmbeddedBuiltin] {
    static CACHE: std::sync::OnceLock<Box<[EmbeddedBuiltin]>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        embedded::BUILTINS
            .iter()
            .filter_map(|entry| {
                let &(_, files, psbc, catalogs) = entry;
                let found = opencode_plugin_runtime::sources::read_embedded(files, psbc, catalogs)?;
                #[cfg(bundle_plugin_catalogs)]
                let lazy_catalog = embedded::CATALOG_SIZES
                    .iter()
                    .any(|&(name, _, _, _)| name == entry.0)
                    .then_some(opencode_plugin_runtime::catalogs::LazyCatalog {
                        id: entry.0,
                        english: catalogs,
                        load: mapped_catalog,
                    });
                Some(EmbeddedBuiltin {
                    manifest: found.manifest,
                    files,
                    psbc,
                    catalogs,
                    #[cfg(bundle_plugin_catalogs)]
                    lazy_catalog,
                    error: found.error,
                })
            })
            .collect()
    })
}

/// The built-ins: the copies built into the binary, after (in a debug build) the repository's
/// folders, so saving one reloads it. A release build reads no file here.
pub fn builtins() -> Vec<Found> {
    #[cfg(disk_builtins)]
    {
        opencode_plugin_runtime::sources::scan(Tier::Bundled, disk::root())
    }
    #[cfg(not(disk_builtins))]
    {
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
        {
            let mut out = opencode_plugin_runtime::sources::scan(Tier::Bundled, repo_root());
            let embedded: Vec<Found> = {
                let repo_ids: rustc_hash::FxHashSet<&str> = out.iter().map(|f| f.manifest.id.as_str()).collect();
                embedded_builtins()
                    .iter()
                    .filter(|b| !repo_ids.contains(b.manifest.id.as_str()))
                    .map(EmbeddedBuiltin::to_found)
                    .collect()
            };
            out.extend(embedded);
            out
        }
        #[cfg(any(not(debug_assertions), target_arch = "wasm32"))]
        {
            embedded_builtins().iter().map(EmbeddedBuiltin::to_found).collect()
        }
    }
}

/// Looks up a single built-in plugin by manifest `id`, preferring the repository folder in debug
/// builds and cloning only the matched cached embedded manifest otherwise.
pub fn builtin_by_id(id: &str) -> Option<Found> {
    #[cfg(disk_builtins)]
    {
        read_dir_builtin(disk::root(), id).or_else(|| {
            opencode_plugin_runtime::sources::scan(Tier::Bundled, disk::root())
                .into_iter()
                .find(|f| f.manifest.id == id)
        })
    }
    #[cfg(not(disk_builtins))]
    {
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
        if let Some(found) = read_dir_builtin(repo_root(), id) {
            return Some(found);
        }
        embedded_builtins().iter().find(|b| b.manifest.id == id).map(EmbeddedBuiltin::to_found)
    }
}

/// The plugins in folders, highest tier first: `--plugin-dir`, then the overrides, then the
/// installed ones; each that asks for trust with its files' SHA-256. Reads the disk, so it runs
/// off the app's thread.
/// Ordered plugin scan roots from highest priority to lowest (deduplicated by canonical path).
#[cfg(not(target_arch = "wasm32"))]
pub fn scan_roots() -> Vec<(Tier, PathBuf)> {
    {
        let mut tiers = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut push = |tier: Tier, dir: PathBuf| {
            let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if seen.insert((tier, key)) {
                tiers.push((tier, dir));
            }
        };
        let env = super::sources_host::env();
        if let Some(dir) = (env.arg)("--plugin-dir") {
            push(Tier::Dev, PathBuf::from(dir));
        }
        if let Some(config) = (env.config_dir)() {
            push(Tier::Override, config.join("plugins-override"));
        }
        if let Some(data) = (env.data_dir)() {
            push(Tier::User, data.join("plugins"));
            if let Some(parent) = data.parent() {
                push(Tier::User, parent.join("rune-opencode").join("plugins"));
            }
        }
        if let Some(cfg_dir) = std::env::var_os("OPENCODE_CONFIG_DIR").filter(|v| !v.is_empty()) {
            push(Tier::User, PathBuf::from(cfg_dir).join("plugins"));
        } else {
            let home = (env.home_dir)();
            if !home.is_empty() {
                push(Tier::User, PathBuf::from(home).join(".config").join("opencode").join("plugins"));
            }
        }
        tiers
    }
}

pub fn folders() -> Vec<Found> {
    #[cfg(target_arch = "wasm32")]
    {
        Vec::new()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let tiers = scan_roots();
        let mut seen_dirs = std::collections::BTreeSet::new();
        let mut seen_ids = std::collections::HashSet::new();
        let mut found = Vec::new();
        for (tier, root) in tiers {
            for mut item in opencode_plugin_runtime::sources::scan(tier, &root) {
                if let Some(dir) = item.origin.dir() {
                    let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
                    if !seen_dirs.insert((tier, canon)) {
                        continue;
                    }
                }
                if !seen_ids.insert(item.manifest.id.clone()) {
                    continue;
                }
                if item.tier.needs_trust() {
                    item.hash = Some(item.origin.content_hash());
                }
                found.push(item);
            }
        }
        found
    }
}

/// What built-in `id` contributes (`Slot`, `Panel`, `ComposerPill`, ...: its `ctx.Add…` calls,
/// read at build time); empty for a plugin that isn't built in.
pub fn contributions(id: &str) -> &'static [&'static str] {
    #[cfg(disk_builtins)]
    {
        disk::index().iter().find(|(p, _, _)| *p == id).map_or(&[], |(_, kinds, _)| kinds)
    }
    #[cfg(not(disk_builtins))]
    {
        embedded::CONTRIBUTIONS.iter().find(|(p, _)| *p == id).map_or(&[], |(_, kinds)| kinds)
    }
}

/// The languages of built-in `id`'s code blocks, lowercased (read at build time). None when this
/// build doesn't know them: a debug build's built-ins on disk, or languages its source doesn't
/// give as plain strings.
pub fn code_languages(id: &str) -> Option<&'static [&'static str]> {
    #[cfg(disk_builtins)]
    {
        let _ = id;
        None
    }
    #[cfg(not(disk_builtins))]
    {
        embedded::CODE_LANGUAGES.iter().find(|(p, _)| *p == id).map(|(_, languages)| *languages)
    }
}

/// Which watched host signals built-in `id` connects to (`Composer.PickerChanged`, ...: read at
/// build time); empty for a plugin that isn't built in.
pub fn signals(id: &str) -> &'static [&'static str] {
    #[cfg(disk_builtins)]
    {
        disk::index().iter().find(|(p, _, _)| *p == id).map_or(&[], |(_, _, sigs)| sigs)
    }
    #[cfg(not(disk_builtins))]
    {
        embedded::SIGNALS.iter().find(|(p, _)| *p == id).map_or(&[], |(_, sigs)| sigs)
    }
}

/// What a built-in's record (`dormant`) is keyed by: the hash of the files this build carries for
/// it, or (a debug build, which runs them from the repository) of the files as read. None for a
/// plugin that isn't built in: those start as they always have.
/// Whether `tier` participates in cached zero-wake `DormantStore` snapshots (`Tier::Dev` stays live).
#[inline]
pub fn supports_dormancy(tier: Tier) -> bool {
    tier == Tier::Bundled
}

fn cached_dir_hash(files: &std::sync::Arc<[(String, String)]>) -> String {
    use std::cell::RefCell;
    use std::sync::Weak;
    thread_local! {
        static CACHE: RefCell<Vec<(Weak<[(String, String)]>, String)>> = const { RefCell::new(Vec::new()) };
    }
    let needle = std::sync::Arc::as_ptr(files);
    CACHE.with_borrow_mut(|entries| {
        if let Some((_, digest)) = entries.iter().find(|(w, _)| std::ptr::eq(w.as_ptr(), needle) && w.strong_count() > 0) {
            return digest.clone();
        }
        entries.retain(|(w, _)| w.strong_count() > 0);
        let digest = content_hash(files);
        entries.push((std::sync::Arc::downgrade(files), digest.clone()));
        digest
    })
}

pub fn files_hash(id: &str, origin: &Origin, tier: Tier) -> Option<String> {
    if !supports_dormancy(tier) {
        return None;
    }
    let base = match origin {
        #[cfg(not(disk_builtins))]
        Origin::Embedded { .. } => embedded::HASHES.iter().find(|(p, _)| *p == id).map(|(_, h)| (*h).to_owned()),
        #[cfg(disk_builtins)]
        Origin::Embedded { .. } => None,
        Origin::Dir { files, .. } => Some(cached_dir_hash(files)),
    }?;
    // The browser plugin registers its MCP tools only on builds with an engine, so an update that
    // adds or removes the engine source invalidates its dormant contribution record.
    #[cfg(not(target_arch = "wasm32"))]
    if id == "browser" && !(super::sources_host::env().browser_engine_configured)() {
        return Some(format!("{base}:no-engine"));
    }
    Some(base)
}

/// The 16-hex FNV-1a digest of built-in `id`'s externalized `.psbcpack` on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub(super) fn psbc_pack_hash(id: &str) -> Option<&'static str> {
    #[cfg(disk_builtins)]
    {
        let _ = id;
        None
    }
    #[cfg(not(disk_builtins))]
    {
        embedded::PSBC_PACKS.iter().find(|(p, _)| *p == id).map(|(_, h)| *h)
    }
}

/// Manifest ids of built-ins resolved from `repo_root()` in debug builds with `embed-plugins`,
/// so `prebaked::seed` skips directory-backed built-ins and preserves their SHA-256 records.
#[cfg(all(debug_assertions, not(disk_builtins), not(target_arch = "wasm32")))]
pub(super) fn repo_builtin_ids() -> rustc_hash::FxHashSet<String> {
    opencode_plugin_runtime::sources::scan(Tier::Bundled, repo_root())
        .into_iter()
        .map(|f| f.manifest.id)
        .collect()
}

/// The compiled `HASHES` digest of built-in `id`, used to verify pre-baked records.
#[cfg(any(target_arch = "wasm32", not(disk_builtins)))]
pub(super) fn embedded_hash(id: &str) -> Option<&'static str> {
    #[cfg(disk_builtins)]
    {
        let _ = id;
        None
    }
    #[cfg(not(disk_builtins))]
    {
        embedded::HASHES.iter().find(|(p, _)| *p == id).map(|(_, h)| *h)
    }
}

/// The ids of the built-ins this binary carries.
pub fn builtin_ids() -> impl Iterator<Item = &'static str> {
    #[cfg(disk_builtins)]
    {
        disk::index().iter().map(|(id, _, _)| *id)
    }
    #[cfg(not(disk_builtins))]
    {
        embedded::BUILTINS.iter().map(|(id, _, _, _)| *id)
    }
}

/// Message `key` of built-in `plugin_id` in `lang`, falling back to English.
pub fn builtin_message(plugin_id: &str, lang: &str, key: &str) -> Option<&'static str> {
    #[cfg(disk_builtins)]
    {
        disk::message(plugin_id, lang, key)
    }
    #[cfg(all(not(disk_builtins), not(bundle_plugin_catalogs)))]
    {
        opencode_plugin_runtime::sources::builtin_message(embedded::BUILTINS, plugin_id, lang, key)
    }
    #[cfg(all(not(disk_builtins), bundle_plugin_catalogs))]
    {
        if lang == "en" {
            return opencode_plugin_runtime::sources::builtin_message(embedded::BUILTINS, plugin_id, lang, key);
        }
        let &(_, _, _, fallback) = embedded::BUILTINS.iter().find(|(id, _, _, _)| *id == plugin_id)?;
        let table = opencode_plugin_runtime::catalogs::Catalogs::Table(mapped_catalog(plugin_id, fallback));
        match table.get(lang, key).or_else(|| table.get("en", key))? {
            std::borrow::Cow::Borrowed(s) => Some(s),
            std::borrow::Cow::Owned(_) => None,
        }
    }
}
