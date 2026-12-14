// The system DLLs loaded on first use: DELAY_LOADED, shared with the app as a library (apps/desktop-library).
include!("delay_loaded.rs");
// Build-time `.psbc` precompilation of wasm32-reachable static host JS chunks.
include!("host_chunks.rs");

fn main() {
    println!("cargo:rerun-if-changed=host_chunks.rs");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUILD_CHANNEL");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_PACKAGED");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_WINDOW_TITLE");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_VERSION");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUNDLE_ID");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_URL_SCHEME");
    println!("cargo:rerun-if-env-changed=CI");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_TRACK_GIT_HEAD");
    #[allow(clippy::disallowed_methods)]
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    // A build recording the profile-guided optimisation profile (`apps/desktop/scripts/pgo.ps1`) writes it
    // before the fast exit (`launch::write_profile`).
    println!("cargo:rustc-check-cfg=cfg(pgo_generate)");
    println!("cargo:rustc-check-cfg=cfg(disk_builtins)");
    // A packaged macOS app carries its fonts and sounds as files in its bundle (`system::bundle`):
    // `build-app.sh` sets the variable and copies the files. On Windows, `OPENCODE_RUNE_BUNDLE_ASSETS=1`
    // only externalizes non-English locales in `crates/opencode-i18n` (`i18n/` beside the exe); fonts
    // stay demand-paged inside `opencode-desktop.dll` so Windows neither grows private heap RAM nor
    // holds open file-mapping locks during updates.
    println!("cargo:rustc-check-cfg=cfg(bundle_assets)");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUNDLE_ASSETS");
    if env("OPENCODE_RUNE_BUNDLE_ASSETS").as_deref() == Some("1") && env("CARGO_CFG_TARGET_OS").as_deref() == Some("macos") {
        println!("cargo:rustc-cfg=bundle_assets");
    }
    // A macOS build with its code as several libraries beside a small exe (`build-app.sh`,
    // `OPENCODE_RUNE_LAYERS`; `scripts/layers.py` writes the library crates `main.rs` then names).
    println!("cargo:rustc-check-cfg=cfg(code_layers)");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_LAYERS");
    if env("OPENCODE_RUNE_LAYERS").as_deref() == Some("1") && env("CARGO_CFG_TARGET_OS").as_deref() == Some("macos") {
        println!("cargo:rustc-cfg=code_layers");
    }
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_EMBED_PLUGINS");
    if env("CARGO_ENCODED_RUSTFLAGS").is_some_and(|flags| flags.split('\x1f').any(|f| f.contains("profile-generate"))) {
        println!("cargo:rustc-cfg=pgo_generate");
    }
    let manifest_dir = env("CARGO_MANIFEST_DIR").unwrap_or_default();
    let out_dir = env("OUT_DIR").unwrap_or_default();
    let manifest_path = std::path::Path::new(&manifest_dir);
    let out_path = std::path::Path::new(&out_dir);
    let packaged = env("OPENCODE_RUNE_BUILD_CHANNEL").is_some_and(|c| c != "local")
        || env("OPENCODE_RUNE_PACKAGED").as_deref() == Some("1");
    let ci_or_explicit_opt_in = env("CI").is_some_and(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
        || env("OPENCODE_RUNE_TRACK_GIT_HEAD").as_deref() == Some("1");
    let release_profile = std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_none();
    let wasm = env("CARGO_CFG_TARGET_ARCH").as_deref() == Some("wasm32");
    let office = std::env::var_os("CARGO_FEATURE_OFFICE").is_some();
    let force_embed = env("OPENCODE_RUNE_EMBED_PLUGINS").as_deref() == Some("1");
    let rune_pin = embed_rune_pin_commit(manifest_path);
    if packaged || release_profile || wasm || force_embed {
        embed_js_plugins(manifest_path, out_path, wasm, office, rune_pin.as_deref());
    } else {
        println!("cargo:rustc-cfg=disk_builtins");
        write_disk_builtins_stub(out_path);
    }
    embed_build_commit(manifest_path, packaged || ci_or_explicit_opt_in);
    if env("CARGO_CFG_TARGET_OS").as_deref() != Some("windows") {
        return;
    }
    // A release build is a windowed program: no console window opens beside it from the Start
    // menu, a link or a toast (`launch::attach_console` still prints to a terminal that starts
    // it), and no console host starts with it (about 17,000 µs per launch on a Windows dev box). A local
    // `--release` build is one too, so what it measures is what ships. Debug builds keep their
    // console for logs.
    if env("OPENCODE_RUNE_BUILD_CHANNEL").is_some_and(|c| c != "local") || env("PROFILE").as_deref() == Some("release") {
        println!("cargo:rustc-link-arg-bin=opencode-desktop=/SUBSYSTEM:WINDOWS");
        println!("cargo:rustc-link-arg-bin=opencode-desktop=/ENTRY:mainCRTStartup");
    }
    // System DLLs a first frame doesn't call load on first use instead of before `main`: the
    // loader maps every static import first (43 DLLs, about 14,100 µs on a Windows dev box; comctl32 alone
    // 2,800). The delay-load helper resolves each on its first call.
    for dll in DELAY_LOADED {
        println!("cargo:rustc-link-arg-bin=opencode-desktop=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg-bin=opencode-desktop=delayimp.lib");
    // The main thread reserves 8 MiB of stack, as macOS and Linux give a main thread; Windows'
    // default is 1 MiB. Layout recurses once per nesting level (about 14 KB a Markdown list level
    // in a release build), so a reply nested 60 deep overflowed 1 MiB and closed the app. Only
    // address space is reserved: pages are committed as the stack reaches them. Here rather than
    // in .cargo/config.toml so it holds for every profile and for builds that set RUSTFLAGS (the
    // PGO recording does), and only for this executable.
    if env("CARGO_CFG_TARGET_ENV").as_deref() == Some("msvc") {
        println!("cargo:rustc-link-arg-bin=opencode-desktop=/STACK:8388608");
    }
    // The exe's icon (Explorer, the taskbar, Alt+Tab, a pinned shortcut), version and manifest.
    let title = env("OPENCODE_RUNE_WINDOW_TITLE").unwrap_or_else(|| win_install::default_name(env("OPENCODE_RUNE_BUILD_CHANNEL").as_deref()).into());
    let version = env("OPENCODE_RUNE_VERSION").or_else(|| env("CARGO_PKG_VERSION")).unwrap_or_default();
    let dir = std::path::PathBuf::from(env("CARGO_MANIFEST_DIR").unwrap_or_default());
    let icon = dir.join(if env("OPENCODE_RUNE_BUILD_CHANNEL").as_deref() == Some("stable") { "assets/icon-prod/icon.ico" } else { "assets/icon-dev/icon.ico" });
    let manifest = dir.join("assets/windows/app.manifest");
    let resources = win_install::resources::Resources::new(&icon, &manifest, win_install::EXE, &version).names(&title, &title, win_install::PUBLISHER);
    if let Err(e) = win_install::resources::embed(&resources) {
        panic!("{e}");
    }
}

/// Empty `js_builtins.rs` for native local debug builds (`disk_builtins`), which load
/// built-in plugins directly from `plugins/` on disk without watching or embedding them at
/// build time.
fn write_disk_builtins_stub(out: &std::path::Path) {
    const STUB: &str = "\
#[allow(dead_code)]
pub type BuiltinFile = (&'static str, &'static str);
#[allow(dead_code)]
pub type BuiltinPsbc = (&'static str, &'static [u8]);
#[allow(dead_code)]
pub type BuiltinRecord = (&'static str, &'static [BuiltinFile], &'static [BuiltinPsbc], &'static [u8]);
#[allow(dead_code)]
pub static BUILTINS: &[BuiltinRecord] = &[];
#[allow(dead_code)]
pub static CONTRIBUTIONS: &[(&str, &[&str])] = &[];
#[allow(dead_code)]
pub static SIGNALS: &[(&str, &[&str])] = &[];
#[allow(dead_code)]
pub static CODE_LANGUAGES: &[(&str, &[&str])] = &[];
#[allow(dead_code)]
pub static HASHES: &[(&str, &str)] = &[];
#[allow(dead_code)]
pub static HOST_CHUNKS: &[(&str, &[u8])] = &[];
#[cfg(not(target_arch = \"wasm32\"))]
#[allow(dead_code)]
pub static TSCONFIG: &str = \"\";
";
    let path = out.join("js_builtins.rs");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(STUB) {
        std::fs::write(&path, STUB).ok();
    }
}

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

fn psbc_cache_key(compiler_tag: &str, strip_source: bool, id: &str, rel: &str, src: &str) -> u128 {
    let mut h = FNV1A_128_OFFSET;
    let mode = if strip_source { "stripped" } else { "full" };
    for part in [b"psbc-v1".as_slice(), compiler_tag.as_bytes(), mode.as_bytes(), id.as_bytes(), rel.as_bytes(), src.as_bytes()] {
        fnv1a_128_field(&mut h, part);
    }
    h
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
    cache_path: std::path::PathBuf,
}

/// The built-in Psychoscript JS plugins (every `plugins/<id>/` with a `plugin.toml`), embedded
/// as `js_builtins.rs`. Every script module is precompiled to portable `.psbc` bytecode and
/// cached under `OUT_DIR/psbc-cache/` by content hash so reruns only recompile changed scripts
/// and changed locale catalogs. Raw JS/TS source text is omitted from `.rdata` once compiled
/// (while `HASHES`, `CONTRIBUTIONS`, `SIGNALS`, `CODE_LANGUAGES`, `plugin.toml`, `icons/*.svg`,
/// and `catalog-*.bin` are preserved). On `wasm32`, desktop-only plugins and non-English plugin
/// catalogs are omitted to keep the Wasm module lean and avoid booting unused plugin VMs.
fn embed_js_plugins(
    manifest_dir: &std::path::Path,
    out: &std::path::Path,
    wasm: bool,
    office: bool,
    rune_pin: Option<&str>,
) {
    use std::fmt::Write as _;
    let root = manifest_dir.join("../../plugins");
    // Watch `plugins/` itself only so newly added or removed plugin directories trigger a rerun;
    // unchanged scripts and catalogs hit `OUT_DIR/psbc-cache/` without recompiling.
    println!("cargo:rerun-if-changed={}", root.display());
    let cache_dir = out.join("psbc-cache");
    std::fs::create_dir_all(&cache_dir)
        .unwrap_or_else(|e| panic!("create {}: {e}", cache_dir.display()));
    let compiler_tag = format!("{}:{}", rune_pin.unwrap_or("unpinned"), env!("CARGO_PKG_VERSION"));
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
        manifest_json: Option<std::path::PathBuf>,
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
        let mut manifest_json: Option<std::path::PathBuf> = None;
        if wasm {
            if WASM_EXCLUDED_PLUGINS.contains(&id.as_str()) || (id == "microsoft-office" && !office) {
                continue;
            }
            println!("cargo:rerun-if-changed={}", toml.display());
            let manifest_src = std::fs::read_to_string(&toml)
                .unwrap_or_else(|e| panic!("read built-in plugin manifest {id}/plugin.toml: {e}"));
            let manifest: opencode_plugin_spec::Manifest = toml_edit::de::from_str(&manifest_src)
                .unwrap_or_else(|e| panic!("parse built-in plugin manifest {id}/plugin.toml: {e}"));
            if !manifest.os.is_empty() && !manifest.os.contains(&opencode_plugin_spec::Platform::Web) {
                continue;
            }
            let json = serde_json::to_string(&manifest)
                .unwrap_or_else(|e| panic!("serialize built-in plugin manifest {id}: {e}"));
            let json_path = out.join(format!("manifest-{id}.json"));
            write_if_changed(&json_path, json.as_bytes());
            manifest_json = Some(json_path);
        }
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
        let catalog = cache_dir.join(format!("catalog-{id}-{catalog_key:032x}.bin"));
        if !cache_hit(&catalog) {
            write_cache_atomic(&catalog, &catalog_table(&locales), bundles.len());
        }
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

    // Precompile only uncached built-in script modules in parallel across host cores into `.psbc`.
    // On wasm32, strip embedded JS source text from `.psbc` bytecode to save ~504 KB raw.
    let mut psbc_by_plugin: Vec<Vec<(&str, std::path::PathBuf)>> = vec![Vec::new(); bundles.len()];
    let mut misses: Vec<CompileJob<'_>> = Vec::new();
    for (idx, bundle) in bundles.iter().enumerate() {
        for (rel, src) in &bundle.scripts {
            let key = psbc_cache_key(&compiler_tag, wasm, &bundle.id, rel, src);
            let cache_path = cache_dir.join(format!("mod-{key:032x}.psbc"));
            if !cache_hit(&cache_path) {
                misses.push(CompileJob {
                    id: &bundle.id,
                    rel,
                    src,
                    cache_path: cache_path.clone(),
                });
            }
            psbc_by_plugin[idx].push((rel.as_str(), cache_path));
        }
    }
    if !misses.is_empty() {
        let compiled = precompile_jobs(&misses, wasm);
        for (job_idx, (job, result)) in misses.iter().zip(compiled).enumerate() {
            let bytes = result.unwrap_or_else(|msg| {
                panic!("failed to precompile built-in plugin {}/{}: {msg}", job.id, job.rel)
            });
            write_cache_atomic(&job.cache_path, &bytes, job_idx);
        }
    }

    for (bundle, psbc_files) in bundles.iter().zip(psbc_by_plugin) {
        let compiled_paths: std::collections::HashSet<&str> =
            psbc_files.iter().map(|(rel, _)| *rel).collect();
        writeln!(code, "    ({:?}, &[", bundle.id).ok();
        for (rel, path) in &bundle.files {
            // On wasm32, `plugin.toml` was already watched above and is replaced with its
            // build-time serialized `plugin.manifest.json` so `opencode-plugin-runtime` omits
            // `toml_edit` / `winnow`.
            if wasm && rel == "plugin.toml" {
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
        if let Some(manifest_path) = &bundle.manifest_json {
            let name = format!("FILE_{}", consts.lines().count());
            writeln!(consts, "const {name}: &str = include_str!({:?});", manifest_path.display().to_string()).ok();
            writeln!(code, "        (\"plugin.manifest.json\", {name}),").ok();
        }
        code.push_str("    ], &[\n");
        for (rel, psbc_path) in psbc_files {
            writeln!(code, "        ({rel:?}, include_bytes!({:?})),", psbc_path.display().to_string()).ok();
        }
        writeln!(code, "    ], include_bytes!({:?})),", bundle.catalog.display().to_string()).ok();
    }
    code.push_str("];\n");
    contributions.push_str("];\n");
    signals.push_str("];\n");
    languages.push_str("];\n");
    hashes.push_str("];\n");
    code = consts + &code + &contributions + &signals + &languages + &hashes;
    if wasm {
        emit_wasm_host_chunks(manifest_dir, out, &mut code);
    } else {
        code.push_str("#[allow(dead_code)]\npub static HOST_CHUNKS: &[(&str, &[u8])] = &[];\n");
        let tsconfig = root.join("tsconfig.json");
        println!("cargo:rerun-if-changed={}", tsconfig.display());
        writeln!(
            code,
            "#[cfg(not(target_arch = \"wasm32\"))]\n#[allow(dead_code)]\npub static TSCONFIG: &str = include_str!({:?});",
            tsconfig.display().to_string()
        )
        .ok();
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

/// The build's commit (`OPENCODE_RUNE_COMMIT`) and `.rdata` provenance stamp
/// (`OPENCODE_RUNE_BUILD_STAMP`). Always honors an explicit `OPENCODE_RUNE_COMMIT` override and
/// reads `git rev-parse HEAD` when `build.rs` runs, while watching `.git/HEAD` and `.git/logs/HEAD`
/// only when `track_git_head` is set (packaged builds, CI, or `OPENCODE_RUNE_TRACK_GIT_HEAD=1`) so
/// local dev, `perf`, `release-quick`, and `release-thin` builds do not recompile `opencode-desktop`
/// on every commit, rebase, or checkout.
fn embed_build_commit(manifest_dir: &std::path::Path, track_git_head: bool) {
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_COMMIT");
    #[allow(clippy::disallowed_methods)]
    let env_sha = std::env::var("OPENCODE_RUNE_COMMIT").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let sha = if let Some(sha) = env_sha {
        Some(sha)
    } else {
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(manifest_dir)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        };
        if track_git_head && let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
            let dir = std::path::Path::new(dir.trim());
            println!("cargo:rerun-if-changed={}", dir.join("HEAD").display());
            println!("cargo:rerun-if-changed={}", dir.join("logs").join("HEAD").display());
        }
        git(&["rev-parse", "HEAD"]).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    };
    if let Some(sha) = sha {
        println!("cargo:rustc-env=OPENCODE_RUNE_COMMIT={sha}");
        println!("cargo:rustc-env=OPENCODE_RUNE_BUILD_STAMP={{\"sha\":\"{sha}\"}}");
    }
}

/// The pinned `anomalyco/rune` short revision (`OPENCODE_RUNE_PIN_COMMIT`), scanned directly from
/// the workspace `Cargo.toml` without full-document serde conversion so exported `rune.perf.v1`
/// traces stay in sync with the pinned Rune commit and `.psbc` cache keys invalidate on pin bumps.
fn embed_rune_pin_commit(manifest_dir: &std::path::Path) -> Option<String> {
    let manifest = manifest_dir.join("../../Cargo.toml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let src = std::fs::read_to_string(&manifest).ok()?;
    let rev = parse_workspace_rune_rev(&src)?.trim();
    if rev.len() >= 7 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        let short = &rev[..rev.len().min(10)];
        println!("cargo:rustc-env=OPENCODE_RUNE_PIN_COMMIT={short}");
        Some(rev.to_owned())
    } else {
        None
    }
}

/// Extracts `[workspace.dependencies].rune.rev` from a workspace `Cargo.toml` without deserializing
/// the document through `toml_edit` and `serde_json`.
fn parse_workspace_rune_rev(src: &str) -> Option<&str> {
    enum Section {
        Other,
        WorkspaceDeps,
        WorkspaceDepRune,
    }

    let mut section = Section::Other;
    for raw_line in src.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = match header.trim() {
                "workspace.dependencies" => Section::WorkspaceDeps,
                "workspace.dependencies.rune" => Section::WorkspaceDepRune,
                _ => Section::Other,
            };
            continue;
        }
        match section {
            Section::WorkspaceDepRune => {
                if let Some((key, val)) = line.split_once('=')
                    && key.trim() == "rev"
                {
                    return parse_toml_string_prefix(val.trim_start());
                }
            }
            Section::WorkspaceDeps => {
                let Some((key, val)) = line.split_once('=') else {
                    continue;
                };
                match key.trim() {
                    "rune.rev" => return parse_toml_string_prefix(val.trim_start()),
                    "rune" => {
                        if let Some(body) = val.trim_start().strip_prefix('{') {
                            return find_inline_table_rev(body);
                        }
                    }
                    _ => {}
                }
            }
            Section::Other => {}
        }
    }
    None
}

/// Returns the byte index immediately after a TOML `"..."` or `'...'` literal starting at `start`.
fn skip_toml_quoted(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if quote == b'"' && bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_toml_quoted(bytes, i).unwrap_or(bytes.len()),
            b'#' => return &line[..i],
            _ => i += 1,
        }
    }
    line
}

fn parse_toml_string_prefix(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if !matches!(bytes.first(), Some(b'"' | b'\'')) {
        return None;
    }
    let end = skip_toml_quoted(bytes, 0)?;
    Some(&s[1..end - 1])
}

fn find_inline_table_rev(body: &str) -> Option<&str> {
    let bytes = body.as_bytes();
    let (mut i, mut depth, mut entry_start) = (0, 0usize, 0);
    while i <= bytes.len() {
        let b = bytes.get(i).copied().unwrap_or(b'}');
        match b {
            b'"' | b'\'' => {
                i = skip_toml_quoted(bytes, i)?;
                continue;
            }
            b'{' | b'[' => depth += 1,
            b']' => depth = depth.saturating_sub(1),
            b'}' if depth > 0 => depth -= 1,
            b',' | b'}' if depth == 0 => {
                if let Some((k, v)) = body[entry_start..i].trim().split_once('=')
                    && k.trim() == "rev"
                {
                    return parse_toml_string_prefix(v.trim_start());
                }
                if b == b'}' {
                    break;
                }
                entry_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}
