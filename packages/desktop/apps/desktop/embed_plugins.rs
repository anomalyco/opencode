// Build-time embedding and `.psbc` precompilation of built-in plugins (`plugins/`), included by
// `apps/desktop/build.rs` when the `embed-plugins` Cargo feature is enabled.

/// Desktop-only built-in plugins omitted from `wasm32` builds because their host engines
/// (CEF sidecar, local process tunnels, OS self-updater, QR pairing service, WSL) do not exist
/// in a browser.
const WASM_EXCLUDED_PLUGINS: &[&str] = &["browser", "pairing", "ssh", "updater", "wsl"];

const FNV1A_64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_64_PRIME: u64 = 0x0100_0000_01b3;
const FNV1A_128_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV1A_128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

fn fnv1a_64_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(FNV1A_64_PRIME);
    }
    h
}

fn fnv1a_128_field(h: &mut u128, bytes: &[u8]) {
    let len = (bytes.len() as u64).to_le_bytes();
    for &b in len.iter().chain(bytes) {
        *h = (*h ^ u128::from(b)).wrapping_mul(FNV1A_128_PRIME);
    }
}

fn fnv1a_128(bytes: &[u8]) -> (u64, u64) {
    let mut h = FNV1A_128_OFFSET;
    for &b in bytes {
        h = (h ^ u128::from(b)).wrapping_mul(FNV1A_128_PRIME);
    }
    ((h >> 64) as u64, h as u64)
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

fn parse_manifest(src: &str) -> Result<opencode_plugin_spec::Manifest, String> {
    // `rune-toml` parses TOML 1.0, so TOML 1.1-only `\xHH` and `\e` escapes are not accepted.
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let value = rune_toml::parse(src).map_err(|e| e.to_string())?;
    serde_json::from_value(toml_to_json(value)).map_err(|e| e.to_string())
}

/// Computes a compiler identity combining the pinned `anomalyco/rune` revision with a probe `.psbc`
/// module (whose header encodes `PSBC` magic, format version, and `bytecode_format_id()`, and whose
/// body reflects `rune-psychoscript`'s transform/codegen). Returns `None` when the Rune pin is
/// unavailable (for example under a local `path` override) so `.psbc` cache reuse is disabled.
fn psbc_compiler_fingerprint(rune_pin: Option<&str>, strip_source: bool) -> Option<Vec<u8>> {
    let pin = rune_pin?;
    let probe = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("psbc-probe".to_owned())
            .stack_size(8 * 1024 * 1024)
            .spawn_scoped(scope, || {
                if strip_source {
                    rune_psychoscript::precompile_module_stripped("__cache_probe__.js", "module.exports = 0;")
                } else {
                    rune_psychoscript::precompile_module("__cache_probe__.js", "module.exports = 0;")
                }
            })
            .ok()?
            .join()
            .ok()?
            .ok()
    })?;
    let mut fp = Vec::with_capacity(pin.len() + 1 + probe.len());
    fp.extend_from_slice(pin.as_bytes());
    fp.push(0);
    fp.extend_from_slice(&probe);
    Some(fp)
}

fn psbc_cache_key(compiler_fp: &[u8], strip_source: bool, id: &str, rel: &str, src: &str) -> u128 {
    let mut h = FNV1A_128_OFFSET;
    let mode = if strip_source { "stripped" } else { "full" };
    for part in [b"psbc-v1".as_slice(), compiler_fp, mode.as_bytes(), id.as_bytes(), rel.as_bytes(), src.as_bytes()] {
        fnv1a_128_field(&mut h, part);
    }
    h
}

fn uncached_psbc_path(psbc_root: &std::path::Path, id: &str, rel: &str) -> std::path::PathBuf {
    let mut path = psbc_root.join(id);
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            path.push(format!("{part}.psbc"));
        } else {
            path.push(part);
        }
    }
    path
}

fn catalog_cache_key(id: &str, locales: &[(String, Vec<u8>)]) -> u128 {
    let mut h = FNV1A_128_OFFSET;
    fnv1a_128_field(&mut h, b"catalog-v1");
    fnv1a_128_field(&mut h, id.as_bytes());
    for (name, bytes) in locales {
        fnv1a_128_field(&mut h, name.as_bytes());
        fnv1a_128_field(&mut h, bytes);
    }
    h
}

fn cache_hit(path: &std::path::Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// Writes `bytes` to `dest` via a sibling temporary file + rename so an interrupted build never
/// leaves a truncated content-addressed cache entry on disk.
fn write_cache_atomic(dest: &std::path::Path, bytes: &[u8], tag: usize) {
    let Some(name) = dest.file_name().and_then(std::ffi::OsStr::to_str) else {
        panic!("invalid cache path {}", dest.display());
    };
    let tmp = dest.with_file_name(format!(".{name}.{}.{tag}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).unwrap_or_else(|e| panic!("write {}: {e}", tmp.display()));
    if let Err(rename_err) = std::fs::rename(&tmp, dest) {
        std::fs::remove_file(&tmp).ok();
        if !cache_hit(dest) {
            panic!("rename {} -> {}: {rename_err}", tmp.display(), dest.display());
        }
    }
}

struct CompileJob<'a> {
    id: &'a str,
    rel: &'a str,
    src: &'a str,
    out_path: std::path::PathBuf,
    atomic_cache: bool,
}

/// The built-in Psychoscript JS plugins (every `plugins/<id>/` with a `plugin.toml`), embedded
/// as `js_builtins.rs`. Every script module is precompiled to portable `.psbc` bytecode and
/// cached under `OUT_DIR/psbc-cache/` by content hash so reruns only recompile changed scripts
/// and changed locale catalogs. Raw JS/TS source text is omitted from `.rdata` once compiled
/// (while `HASHES`, `CONTRIBUTIONS`, `SIGNALS`, `CODE_LANGUAGES`, `plugin.manifest.json`,
/// `icons/*.svg`, and `catalog-*.bin` are preserved). On `wasm32`, desktop-only plugins and non-English plugin
/// catalogs are omitted to keep the Wasm module lean and avoid booting unused plugin VMs.
fn embed_js_plugins(
    manifest_dir: &std::path::Path,
    out: &std::path::Path,
    wasm: bool,
    office: bool,
    bundle_assets: bool,
    bundle_plugin_catalogs: bool,
    rune_pin: Option<&str>,
) {
    use std::fmt::Write as _;
    let root = manifest_dir.join("../../plugins");
    // Watch `plugins/` itself only so newly added or removed plugin directories trigger a rerun;
    // unchanged scripts and catalogs hit `OUT_DIR/psbc-cache/` without recompiling.
    println!("cargo:rerun-if-changed={}", root.display());
    let cache_dir = out.join("psbc-cache");
    let psbc_root = out.join("plugins_psbc");
    std::fs::create_dir_all(&cache_dir)
        .unwrap_or_else(|e| panic!("create {}: {e}", cache_dir.display()));
    // Packaged macOS, Windows, and Linux builds (`cfg(bundle_plugin_catalogs)`) stage full
    // multi-language plugin catalogs beside the exe (`target/[<triple>/]<profile>/plugin-catalogs/`,
    // matching `opencode-i18n`'s `i18n/` directory). Packaged macOS builds (`cfg(bundle_assets)`)
    // also stage `.psbcpack` bytecode bundles under `plugin-packs/`. Unbundled builds leave each
    // path as `None` and never touch those shared directories so sibling cached bundled builds keep
    // their staged files.
    let profile_dir = ((bundle_assets || bundle_plugin_catalogs) && !wasm).then(|| {
        out.ancestors().nth(3).unwrap_or_else(|| {
            panic!("could not derive target profile directory from OUT_DIR={}", out.display())
        })
    });
    let catalog_beside = profile_dir.filter(|_| bundle_plugin_catalogs).map(|root_dir| {
        let dir = root_dir.join("plugin-catalogs");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|e| panic!("create {}: {e}", dir.display()));
        dir
    });
    let mut written_catalogs: std::collections::HashSet<std::ffi::OsString> =
        std::collections::HashSet::new();
    let mut catalog_sizes: Vec<(String, usize, u64, u64)> = Vec::new();
    let compiler_fp = psbc_compiler_fingerprint(rune_pin, wasm);
    let mut consts = String::new();
    let mut code = String::from(
        "pub type BuiltinFile = (&'static str, &'static str);\npub type BuiltinPsbc = (&'static str, &'static [u8]);\npub type BuiltinRecord = (&'static str, &'static [BuiltinFile], &'static [BuiltinPsbc], &'static [u8]);\npub static BUILTINS: &[BuiltinRecord] = &[\n",
    );
    // What each plugin contributes (`ctx.AddSlot`, `ctx.AddPanel`, ...), read from its source, so the host
    // knows which plugins a first screen shows before starting any (`plugin_host::first_screen`).
    let mut contributions = String::from("pub static CONTRIBUTIONS: &[(&str, &[&str])] = &[\n");
    // Which watched host signals each built-in connects to (`Composer.PickerChanged`, ...), so
    // deferred built-ins listening for a host trigger can be adopted synchronously on first launch.
    let mut signals = String::from("pub static SIGNALS: &[(&str, &[&str])] = &[\n");
    // The languages of each built-in's code blocks (`ctx.AddCodeBlock({ languages: [...] })`), so
    // a launch starts such a plugin before its first frame only when the saved turns on screen hold
    // a block of one of them (`plugin_host::first_screen`). A plugin whose languages don't read as
    // plain strings has no row, and starts as if every transcript held its blocks.
    let mut languages = String::from("pub static CODE_LANGUAGES: &[(&str, &[&str])] = &[\n");
    // Each plugin's files hashed, so a record of what it contributed (`plugin_host::dormant`) is
    // known to be this build's.
    let mut hashes = String::from("pub static HASHES: &[(&str, &str)] = &[\n");
    let mut dirs: Vec<_> = std::fs::read_dir(&root).into_iter().flatten().flatten().map(|e| e.path()).collect();
    dirs.sort_unstable();

    struct PluginBundle {
        id: String,
        files: Vec<(String, std::path::PathBuf)>,
        manifest_json: std::path::PathBuf,
        scripts: Vec<(String, String)>,
        catalog: std::path::PathBuf,
    }
    let mut bundles: Vec<PluginBundle> = Vec::new();
    for dir in dirs {
        let toml = dir.join("plugin.toml");
        if !toml.is_file() {
            continue;
        }
        let id = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if wasm
            && (WASM_EXCLUDED_PLUGINS.contains(&id.as_str())
                || (id == "microsoft-office" && !office))
        {
            continue;
        }
        println!("cargo:rerun-if-changed={}", toml.display());
        let manifest_src = std::fs::read_to_string(&toml)
            .unwrap_or_else(|e| panic!("read built-in plugin manifest {id}/plugin.toml: {e}"));
        let manifest = parse_manifest(&manifest_src)
            .unwrap_or_else(|e| panic!("parse built-in plugin manifest {id}/plugin.toml: {e}"));
        if wasm
            && !manifest.os.is_empty()
            && !manifest.os.contains(&opencode_plugin_spec::Platform::Web)
        {
            continue;
        }
        let json = serde_json::to_string(&manifest)
            .unwrap_or_else(|e| panic!("serialize built-in plugin manifest {id}: {e}"));
        let manifest_json = out.join(format!("manifest-{id}.json"));
        write_if_changed(&manifest_json, json.as_bytes());
        println!("cargo:rerun-if-changed={}", dir.display());
        let mut files = Vec::new();
        walk(&dir, &dir, &mut files);
        files.sort_unstable();
        if wasm {
            // Browser (`wasm32`) builds pack English (`"en"`) plugin catalogs alone, matching
            // `crates/opencode-i18n` stripping non-English app locales from the Wasm module.
            files.retain(|(rel, _)| {
                let Some(name) = rel.strip_prefix("locales/").and_then(|s| s.strip_suffix(".json")) else {
                    return true;
                };
                name == "en" || name == "fill/en"
            });
        }
        // Single read per file: computes the stable 64-bit FNV-1a plugin hash (matching
        // `plugin_host::dormant`), gathers locale bytes for catalog caching, and loads scripts once.
        let mut hash = FNV1A_64_OFFSET;
        let mut locales: Vec<(String, Vec<u8>)> = Vec::new();
        let mut scripts: Vec<(String, String)> = Vec::new();
        let mut non_locale_files: Vec<(String, std::path::PathBuf)> = Vec::with_capacity(files.len());
        for (rel, path) in files {
            let read_res = std::fs::read(&path);
            let bytes = read_res.as_deref().unwrap_or(&[]);
            hash = fnv1a_64_update(hash, rel.as_bytes());
            hash = fnv1a_64_update(hash, &[0]);
            hash = fnv1a_64_update(hash, bytes);
            hash = fnv1a_64_update(hash, &[0]);
            if let Some(name) = rel.strip_prefix("locales/").and_then(|s| s.strip_suffix(".json")) {
                println!("cargo:rerun-if-changed={}", path.display());
                if let Ok(raw) = read_res {
                    locales.push((name.to_owned(), raw));
                }
                continue;
            }
            if is_script(&rel) {
                let raw = read_res
                    .unwrap_or_else(|e| panic!("read built-in plugin script {id}/{rel}: {e}"));
                let src = String::from_utf8(raw)
                    .unwrap_or_else(|e| panic!("read built-in plugin script {id}/{rel}: {e}"));
                scripts.push((rel.clone(), src));
            }
            non_locale_files.push((rel, path));
        }
        writeln!(hashes, "    ({id:?}, {:?}),", format!("{hash:016x}")).ok();
        // Its `locales/*.json` become one table (`plugin_host::catalogs`), read in place: a start parses
        // no JSON, and only the interface language's and English's strings are ever touched.
        let catalog_key = catalog_cache_key(&id, &locales);
        let full_catalog = cache_dir.join(format!("catalog-{id}-{catalog_key:032x}.bin"));
        let catalog = if let Some(beside) = catalog_beside.as_deref()
            && locales.iter().any(|(name, _)| name != "en" && name != "fill/en")
        {
            let full_bytes = if cache_hit(&full_catalog) {
                std::fs::read(&full_catalog)
                    .unwrap_or_else(|e| panic!("read {}: {e}", full_catalog.display()))
            } else {
                let bytes = catalog_table(&locales);
                write_cache_atomic(&full_catalog, &bytes, bundles.len());
                bytes
            };
            let file_name = format!("{id}.bin");
            write_if_changed(&beside.join(&file_name), &full_bytes);
            written_catalogs.insert(std::ffi::OsString::from(file_name));
            let (h1, h2) = fnv1a_128(&full_bytes);
            catalog_sizes.push((id.clone(), full_bytes.len(), h1, h2));
            // Keep English embedded in `BUILTINS` as fallback when the bundle directory is absent.
            let en_locales: Vec<(String, Vec<u8>)> = locales
                .into_iter()
                .filter(|(name, _)| name == "en" || name == "fill/en")
                .collect();
            let en_key = catalog_cache_key(&id, &en_locales);
            let en_catalog = cache_dir.join(format!("catalog-{id}-{en_key:032x}.bin"));
            if !cache_hit(&en_catalog) {
                write_cache_atomic(&en_catalog, &catalog_table(&en_locales), bundles.len());
            }
            en_catalog
        } else {
            if !cache_hit(&full_catalog) {
                write_cache_atomic(&full_catalog, &catalog_table(&locales), bundles.len());
            }
            full_catalog
        };
        let js_sources: Vec<&str> = scripts.iter().map(|(_, src)| src.as_str()).collect();
        let mut kinds: Vec<String> = js_sources
            .iter()
            .flat_map(|src| src.split("ctx.Add").skip(1).filter_map(|rest| rest.split_once('(').map(|(name, _)| name.to_owned())).collect::<Vec<_>>())
            .filter(|name| !name.is_empty() && name.chars().all(char::is_alphanumeric))
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        writeln!(contributions, "    ({id:?}, &{kinds:?}),").ok();
        let mut sigs: Vec<String> = js_sources.iter().flat_map(|src| extract_signals(src)).collect();
        sigs.sort_unstable();
        sigs.dedup();
        writeln!(signals, "    ({id:?}, &{sigs:?}),").ok();
        if let Some(langs) = code_languages(&js_sources) {
            writeln!(languages, "    ({id:?}, &{langs:?}),").ok();
        }
        bundles.push(PluginBundle { id, files: non_locale_files, manifest_json, scripts, catalog });
    }

    // Prune stale entries only during bundled builds (matching `crates/opencode-i18n/build.rs`):
    // unbundled builds leave the shared profile-level `plugin-catalogs/` directory untouched so a
    // sibling feature set's cached bundled build never loses its staged files.
    if let Some(beside) = catalog_beside.as_deref() {
        for entry in std::fs::read_dir(beside)
            .unwrap_or_else(|e| panic!("read {}: {e}", beside.display()))
        {
            let entry = entry.unwrap_or_else(|e| panic!("read {}: {e}", beside.display()));
            if !written_catalogs.contains(&entry.file_name()) {
                let path = entry.path();
                let file_type = entry
                    .file_type()
                    .unwrap_or_else(|e| panic!("stat {}: {e}", path.display()));
                if file_type.is_dir() {
                    std::fs::remove_dir_all(&path)
                        .unwrap_or_else(|e| panic!("remove {}: {e}", path.display()));
                } else {
                    std::fs::remove_file(&path)
                        .unwrap_or_else(|e| panic!("remove {}: {e}", path.display()));
                }
            }
        }
    }

    // Precompile only uncached built-in script modules in parallel across host cores into `.psbc`
    // (or all scripts when the Rune pin is unavailable and `.psbc` cache reuse is disabled).
    // On wasm32, strip embedded JS source text from `.psbc` bytecode to save ~504 KB raw.
    let mut psbc_by_plugin: Vec<Vec<(&str, std::path::PathBuf)>> = vec![Vec::new(); bundles.len()];
    let mut misses: Vec<CompileJob<'_>> = Vec::new();
    for (idx, bundle) in bundles.iter().enumerate() {
        for (rel, src) in &bundle.scripts {
            let (out_path, cached) = if let Some(fp) = compiler_fp.as_deref() {
                let key = psbc_cache_key(fp, wasm, &bundle.id, rel, src);
                let path = cache_dir.join(format!("mod-{key:032x}.psbc"));
                let hit = cache_hit(&path);
                (path, hit)
            } else {
                (uncached_psbc_path(&psbc_root, &bundle.id, rel), false)
            };
            if !cached {
                misses.push(CompileJob {
                    id: &bundle.id,
                    rel,
                    src,
                    out_path: out_path.clone(),
                    atomic_cache: compiler_fp.is_some(),
                });
            }
            psbc_by_plugin[idx].push((rel.as_str(), out_path));
        }
    }
    if !misses.is_empty() {
        let compiled = precompile_jobs(&misses, wasm);
        for (job_idx, (job, result)) in misses.iter().zip(compiled).enumerate() {
            let bytes = result.unwrap_or_else(|msg| {
                panic!("failed to precompile built-in plugin {}/{}: {msg}", job.id, job.rel)
            });
            if job.atomic_cache {
                write_cache_atomic(&job.out_path, &bytes, job_idx);
            } else {
                if let Some(parent) = job.out_path.parent() {
                    std::fs::create_dir_all(parent)
                        .unwrap_or_else(|e| panic!("create {}: {e}", parent.display()));
                }
                write_if_changed(&job.out_path, &bytes);
            }
        }
    }

    for (bundle, psbc_files) in bundles.iter().zip(&psbc_by_plugin) {
        let compiled_paths: std::collections::HashSet<&str> =
            psbc_files.iter().map(|(rel, _)| *rel).collect();
        writeln!(code, "    ({:?}, &[", bundle.id).ok();
        for (rel, path) in &bundle.files {
            // `plugin.toml` was already watched above and is replaced with its build-time
            // serialized `plugin.manifest.json` on all targets so startup avoids `rune-toml`
            // parsing (and `wasm32` omits `rune-toml` entirely).
            if rel == "plugin.toml" {
                continue;
            }
            println!("cargo:rerun-if-changed={}", path.display());
            // Omit raw JS/TS source text once precompiled to `.psbc` so embedded builds do not
            // carry duplicate source strings alongside bytecode in `.rdata`.
            if compiled_paths.contains(rel.as_str()) {
                continue;
            }
            let name = format!("FILE_{}", consts.lines().count());
            writeln!(consts, "const {name}: &str = include_str!({:?});", path.display().to_string()).ok();
            writeln!(code, "        ({rel:?}, {name}),").ok();
        }
        let name = format!("FILE_{}", consts.lines().count());
        writeln!(
            consts,
            "const {name}: &str = include_str!({:?});",
            bundle.manifest_json.display().to_string()
        )
        .ok();
        writeln!(code, "        (\"plugin.manifest.json\", {name}),").ok();
        if wasm || bundle_assets {
            // On wasm32 and packaged macOS (`cfg(bundle_assets)`), plugin `.psbc` modules are
            // staged in external `<id>.psbcpack` files via `write_psbc_packs` below instead of
            // embedding them directly in the binary.
            code.push_str("    ], &[], include_bytes!(");
            writeln!(code, "{:?})),", bundle.catalog.display().to_string()).ok();
        } else {
            code.push_str("    ], &[\n");
            for (rel, psbc_path) in psbc_files {
                writeln!(code, "        ({rel:?}, include_bytes!({:?})),", psbc_path.display().to_string()).ok();
            }
            writeln!(code, "    ], include_bytes!({:?})),", bundle.catalog.display().to_string()).ok();
        }
    }
    code.push_str("];\n");
    contributions.push_str("];\n");
    signals.push_str("];\n");
    languages.push_str("];\n");
    hashes.push_str("];\n");
    code = consts + &code + &contributions + &signals + &languages + &hashes;
    code.push_str("#[allow(dead_code)]\npub static CATALOG_SIZES: &[(&str, usize, u64, u64)] = &[\n");
    for (id, len, h1, h2) in &catalog_sizes {
        writeln!(code, "    ({id:?}, {len}, {h1:#018x}, {h2:#018x}),").ok();
    }
    code.push_str("];\n");
    code.push_str("#[allow(dead_code)]\npub static CATALOG_SHARE_FILES: &[&str] = &[\n");
    for (id, _, _, _) in &catalog_sizes {
        let share_rel = format!("plugin-catalogs/{id}.bin");
        writeln!(code, "    {share_rel:?},").ok();
    }
    code.push_str("];\n");
    if wasm {
        emit_wasm_host_chunks(manifest_dir, out, &cache_dir, compiler_fp.as_deref(), &mut code);
    } else {
        code.push_str("#[allow(dead_code)]\npub static HOST_CHUNKS: &[(&str, &[u8])] = &[];\n");
    }
    let packs_dir = if wasm {
        Some(out.join("web-plugins"))
    } else {
        profile_dir.filter(|_| bundle_assets).map(|dir| dir.join("plugin-packs"))
    };
    if let Some(packs_dir) = packs_dir {
        let pack_entries: Vec<(&str, &[(&str, std::path::PathBuf)])> = bundles
            .iter()
            .zip(&psbc_by_plugin)
            .map(|(b, psbc)| (b.id.as_str(), psbc.as_slice()))
            .collect();
        write_psbc_packs(&packs_dir, &pack_entries, &mut code);
    } else {
        code.push_str("#[allow(dead_code)]\npub static PSBC_PACKS: &[(&str, &str)] = &[];\n");
    }
    write_if_changed(&out.join("js_builtins.rs"), code.as_bytes());

    fn precompile_jobs(jobs: &[CompileJob<'_>], strip_source: bool) -> Vec<Result<Vec<u8>, String>> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        if jobs.is_empty() {
            return Vec::new();
        }
        // Always run on 8 MiB worker threads (never the build script's 1 MiB Windows main stack).
        let workers = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .clamp(1, jobs.len());
        let next = AtomicUsize::new(0);
        let run = || -> Vec<(usize, Result<Vec<u8>, String>)> {
            let mut local = Vec::new();
            loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= jobs.len() {
                    break;
                }
                let job = &jobs[idx];
                let res = if strip_source {
                    rune_psychoscript::precompile_module_stripped(job.rel, job.src)
                } else {
                    rune_psychoscript::precompile_module(job.rel, job.src)
                }
                .map_err(|e| e.message);
                local.push((idx, res));
            }
            local
        };
        let mut results: Vec<Option<Result<Vec<u8>, String>>> = (0..jobs.len()).map(|_| None).collect();
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let h = std::thread::Builder::new()
                    .name("psbc-precompile".to_owned())
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, run)
                    .unwrap_or_else(|e| panic!("spawn psbc-precompile worker: {e}"));
                handles.push(h);
            }
            for h in handles {
                let part = h.join().unwrap_or_else(|_| panic!("psbc-precompile worker panicked"));
                for (idx, res) in part {
                    results[idx] = Some(res);
                }
            }
        });
        results
            .into_iter()
            .map(|slot| slot.unwrap_or_else(|| panic!("every precompile job must complete")))
            .collect()
    }

    /// Every language of the plugin's `ctx.AddCodeBlock` calls; None when one of them doesn't give
    /// its `languages` as a JS array of plain strings.
    fn code_languages(sources: &[&str]) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for src in sources {
            for call in src.split("ctx.AddCodeBlock(").skip(1) {
                let (_, rest) = call.split_once("languages")?;
                let (list, _) = rest.trim_start().strip_prefix(':')?.trim_start().strip_prefix('[')?.split_once(']')?;
                for item in list.split(',').map(str::trim).filter(|i| !i.is_empty()) {
                    let name = item
                        .strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .or_else(|| item.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))?;
                    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_+#.".contains(c)) {
                        return None;
                    }
                    out.push(name.to_ascii_lowercase());
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        Some(out)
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
                        out.push(format!("{svc}.{sig}"));
                    }
                }
                rest = &rest[pos + marker.len()..];
            }
        }
        out
    }

    fn is_script(path: &str) -> bool {
        path.ends_with(".js")
            || path.ends_with(".jsx")
            || path.ends_with(".tsx")
            || (path.ends_with(".ts") && !path.ends_with(".d.ts"))
    }

    fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<(String, std::path::PathBuf)>) {
        for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if path.is_dir() {
                if !name.starts_with('.') {
                    walk(root, &path, out);
                }
                continue;
            }
            let under = |dir: &str, ext: &str| name.ends_with(ext) && path.parent().is_some_and(|p| p.ends_with(dir));
            let keep = is_script(&name) || name == "plugin.toml" || under("locales", ".json") || under("locales/fill", ".json") || under("icons", ".svg");
            if let (true, Ok(rel)) = (keep, path.strip_prefix(root)) {
                let rel: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                out.push((rel.join("/"), path));
            }
        }
    }
}

/// A plugin's catalogs (`locales/<lang>.json` over `locales/fill/<lang>.json`, flat objects of strings) as one table of
/// little-endian `u32`s and UTF-8, the layout `plugin_host::catalogs::Table` reads: `[langs, keys]`,
/// then per language its name (offset, length) and the offset of its entries, then every key
/// (offset, length) sorted, then per language one (offset, length) per key (`u32::MAX` length when
/// it lacks the key), then the strings.
fn catalog_table(locales: &[(String, Vec<u8>)]) -> Vec<u8> {
    let parse = |bytes: &[u8]| -> Option<std::collections::BTreeMap<String, String>> {
        let text = std::str::from_utf8(bytes).ok()?;
        let json: serde_json::Value = serde_json::from_str(text).ok()?;
        Some(json.as_object()?.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect())
    };
    // `fill/<lang>` holds machine translations of the keys the plugin's own `<lang>` lacks; the
    // plugin's own file is laid over it, so a translation the catalog gains wins.
    let mut merged: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> = Default::default();
    for (name, raw) in locales.iter().filter(|(n, _)| n.starts_with("fill/")).chain(locales.iter().filter(|(n, _)| !n.starts_with("fill/"))) {
        if let Some(strings) = parse(raw) {
            merged.entry(name.strip_prefix("fill/").unwrap_or(name).to_owned()).or_default().extend(strings);
        }
    }
    let catalogs: Vec<(String, std::collections::BTreeMap<String, String>)> = merged.into_iter().collect();
    let keys: std::collections::BTreeSet<&String> = catalogs.iter().flat_map(|(_, c)| c.keys()).collect();
    let (nl, nk) = (catalogs.len(), keys.len());
    let head = 2 + nl * 3 + nk * 2 + nl * nk * 2;
    let mut words: Vec<u32> = vec![nl as u32, nk as u32];
    let mut strings: Vec<u8> = Vec::new();
    let put = |s: &str, strings: &mut Vec<u8>| {
        let at = (head * 4 + strings.len()) as u32;
        strings.extend_from_slice(s.as_bytes());
        [at, s.len() as u32]
    };
    let mut lang_words = Vec::new();
    for (i, (lang, _)) in catalogs.iter().enumerate() {
        lang_words.extend(put(lang, &mut strings));
        lang_words.push(((2 + nl * 3 + nk * 2 + i * nk * 2) * 4) as u32);
    }
    words.extend(lang_words);
    for key in &keys {
        words.extend(put(key, &mut strings));
    }
    for (_, catalog) in &catalogs {
        for key in &keys {
            match catalog.get(*key) {
                Some(text) => words.extend(put(text, &mut strings)),
                None => words.extend([0, u32::MAX]),
            }
        }
    }
    words.iter().flat_map(|w| w.to_le_bytes()).chain(strings).collect()
}
