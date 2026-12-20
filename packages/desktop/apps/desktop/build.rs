// The system DLLs loaded on first use: DELAY_LOADED, shared with the app as a library (apps/desktop-library).
include!("delay_loaded.rs");
// Build-time embedding and `.psbc` precompilation of built-in plugins (`plugins/`).
#[cfg(feature = "embed-plugins")]
include!("embed_plugins.rs");
// Build-time `.psbc` precompilation of wasm32-reachable static host JS chunks.
#[cfg(feature = "embed-plugins")]
include!("host_chunks.rs");
// Build-time `.psbcpack` externalization of built-in plugin modules (wasm32 and packaged macOS).
#[cfg(feature = "embed-plugins")]
include!("web_plugins.rs");

fn main() {
    #[cfg(feature = "embed-plugins")]
    {
        println!("cargo:rerun-if-changed=embed_plugins.rs");
        println!("cargo:rerun-if-changed=host_chunks.rs");
        println!("cargo:rerun-if-changed=web_plugins.rs");
    }
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUILD_CHANNEL");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_PACKAGED");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_WINDOW_TITLE");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_VERSION");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUNDLE_ID");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_URL_SCHEME");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_TRACK_GIT_HEAD");
    #[allow(clippy::disallowed_methods)]
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    // A build recording the profile-guided optimisation profile (`apps/desktop/scripts/pgo.ps1`) writes it
    // before the fast exit (`launch::write_profile`).
    println!("cargo:rustc-check-cfg=cfg(pgo_generate)");
    println!("cargo:rustc-check-cfg=cfg(disk_builtins)");
    println!("cargo:rustc-check-cfg=cfg(rune_wasm_split)");
    // A packaged macOS app carries its fonts, sounds, fixture, plugin types, built-in plugin
    // catalogs (English stays embedded), and built-in plugin `.psbcpack` bytecode bundles in its
    // bundle (`system::bundle`): `build-app.sh` sets the
    // variable and copies the files. On Windows, `OPENCODE_RUNE_BUNDLE_ASSETS=1` externalizes
    // non-English locales (`i18n/`) and built-in plugin catalogs (`plugin-catalogs/`, via
    // `cfg(bundle_plugin_catalogs)`) beside the exe; fonts stay demand-paged inside
    // `opencode-desktop.dll` so Windows neither grows private heap RAM nor holds open
    // file-mapping locks during updates.
    println!("cargo:rustc-check-cfg=cfg(bundle_assets)");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUNDLE_ASSETS");
    let target_os = env("CARGO_CFG_TARGET_OS");
    let bundle_assets_env = env("OPENCODE_RUNE_BUNDLE_ASSETS").as_deref() == Some("1");
    let bundle_assets = bundle_assets_env && target_os.as_deref() == Some("macos");
    if bundle_assets {
        println!("cargo:rustc-cfg=bundle_assets");
    }
    println!("cargo::rustc-check-cfg=cfg(bundle_plugin_catalogs)");
    println!("cargo::rerun-if-env-changed=OPENCODE_RUNE_EMBED_I18N");
    let embed_i18n = env("OPENCODE_RUNE_EMBED_I18N").as_deref() == Some("1");
    // A macOS build with its code as several libraries beside a small exe (`build-app.sh`,
    // `OPENCODE_RUNE_LAYERS`; `scripts/layers.py` writes the library crates `main.rs` then names).
    println!("cargo:rustc-check-cfg=cfg(code_layers)");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_LAYERS");
    if env("OPENCODE_RUNE_LAYERS").as_deref() == Some("1") && env("CARGO_CFG_TARGET_OS").as_deref() == Some("macos") {
        println!("cargo:rustc-cfg=code_layers");
    }
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_EMBED_PLUGINS");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_DISK_BUILTINS");
    if env("CARGO_ENCODED_RUSTFLAGS").is_some_and(|flags| flags.split('\x1f').any(|f| f.contains("profile-generate"))) {
        println!("cargo:rustc-cfg=pgo_generate");
    }
    let manifest_dir = env("CARGO_MANIFEST_DIR").unwrap_or_default();
    let out_dir = env("OUT_DIR").unwrap_or_default();
    let manifest_path = std::path::Path::new(&manifest_dir);
    let out_path = std::path::Path::new(&out_dir);
    let packaged = env("OPENCODE_RUNE_BUILD_CHANNEL").is_some_and(|c| c != "local")
        || env("OPENCODE_RUNE_PACKAGED").as_deref() == Some("1");
    let track_git_head = packaged || env("OPENCODE_RUNE_TRACK_GIT_HEAD").as_deref() == Some("1");
    let release_profile = std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_none();
    let wasm = env("CARGO_CFG_TARGET_ARCH").as_deref() == Some("wasm32");
    #[cfg(feature = "embed-plugins")]
    let office = std::env::var_os("CARGO_FEATURE_OFFICE").is_some();
    let force_embed = env("OPENCODE_RUNE_EMBED_PLUGINS").as_deref() == Some("1");
    let disk_builtins = env("OPENCODE_RUNE_DISK_BUILTINS").as_deref() == Some("1");
    #[cfg_attr(not(feature = "embed-plugins"), allow(unused_variables))]
    let rune_pin = embed_rune_pin_commit(manifest_path);
    let embed_plugins = packaged || wasm || force_embed || (release_profile && !disk_builtins);
    // Externalize 64-language built-in plugin catalogs (keeping English embedded as fallback) on
    // packaged macOS (`bundle_assets`), Windows (`OPENCODE_RUNE_BUNDLE_ASSETS=1`), and Linux
    // (packaged or `OPENCODE_RUNE_BUNDLE_ASSETS=1`, unless `OPENCODE_RUNE_EMBED_I18N=1` opts out,
    // matching `crates/opencode-i18n/build.rs`). Windows and Linux leave `bundle_assets` unset so
    // fonts, sounds, and `.psbc` bytecode stay unchanged.
    let bundle_plugin_catalogs = embed_plugins
        && !wasm
        && (bundle_assets
            || (target_os.as_deref() == Some("windows") && bundle_assets_env)
            || (target_os.as_deref() == Some("linux")
                && (packaged || bundle_assets_env)
                && !embed_i18n));
    if bundle_plugin_catalogs {
        println!("cargo::rustc-cfg=bundle_plugin_catalogs");
    }
    if embed_plugins {
        #[cfg(feature = "embed-plugins")]
        embed_js_plugins(
            manifest_path,
            out_path,
            wasm,
            office,
            bundle_assets,
            bundle_plugin_catalogs,
            rune_pin.as_deref(),
        );
        #[cfg(not(feature = "embed-plugins"))]
        panic!(
            "opencode-desktop requires the `embed-plugins` Cargo feature for packaged, release, \
             wasm32, or OPENCODE_RUNE_EMBED_PLUGINS=1 builds (pass `--features embed-plugins`, keep \
             default features enabled, or set OPENCODE_RUNE_DISK_BUILTINS=1 for local non-packaged \
             release/perf builds)."
        );
    } else {
        println!("cargo:rustc-cfg=disk_builtins");
        write_disk_builtins_stub(out_path);
    }
    embed_build_commit(manifest_path, track_git_head);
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

/// Empty `js_builtins.rs` for native local debug builds (and local non-packaged release/perf
/// builds with `OPENCODE_RUNE_DISK_BUILTINS=1`, `disk_builtins`), which load built-in plugins
/// directly from `plugins/` on disk without watching or embedding them at build time.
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
#[allow(dead_code)]
pub static CATALOG_SIZES: &[(&str, usize, u64, u64)] = &[];
#[allow(dead_code)]
pub static CATALOG_SHARE_FILES: &[&str] = &[];
#[allow(dead_code)]
pub static PSBC_PACKS: &[(&str, &str)] = &[];
";
    let path = out.join("js_builtins.rs");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(STUB) {
        std::fs::write(&path, STUB).ok();
    }
}

/// The build's commit (`OPENCODE_RUNE_COMMIT`) and `.rdata` provenance stamp
/// (`OPENCODE_RUNE_BUILD_STAMP`). Always honors an explicit `OPENCODE_RUNE_COMMIT` override.
/// Resolves `git rev-parse HEAD` and watches `.git/HEAD` + `.git/logs/HEAD` only when
/// `track_git_head` is set (packaged builds or `OPENCODE_RUNE_TRACK_GIT_HEAD=1`); untracked local
/// builds omit the commit SHA so they neither recompile `opencode-desktop` on every commit,
/// rebase, checkout, or `CI` env toggle, nor embed a stale SHA across commits.
fn embed_build_commit(manifest_dir: &std::path::Path, track_git_head: bool) {
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_COMMIT");
    #[allow(clippy::disallowed_methods)]
    let env_sha = std::env::var("OPENCODE_RUNE_COMMIT").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let sha = if let Some(sha) = env_sha {
        Some(sha)
    } else if track_git_head {
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(manifest_dir)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        };
        if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
            let dir = std::path::Path::new(dir.trim());
            println!("cargo:rerun-if-changed={}", dir.join("HEAD").display());
            println!("cargo:rerun-if-changed={}", dir.join("logs").join("HEAD").display());
        }
        git(&["rev-parse", "HEAD"]).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    } else {
        None
    };
    if let Some(sha) = sha {
        println!("cargo:rustc-env=OPENCODE_RUNE_COMMIT={sha}");
        println!("cargo:rustc-env=OPENCODE_RUNE_BUILD_STAMP={{\"sha\":\"{sha}\"}}");
    }
}

/// The pinned `anomalyco/rune` short revision (`OPENCODE_RUNE_PIN_COMMIT`), parsed from
/// `[workspace.dependencies]` in the workspace `Cargo.toml` without `rune-toml` so exported
/// `rune.perf.v1` traces stay in sync with the pinned Rune commit and `.psbc` cache keys
/// invalidate on pin bumps even when `embed-plugins` is disabled.
fn embed_rune_pin_commit(manifest_dir: &std::path::Path) -> Option<String> {
    let manifest = manifest_dir.join("../../Cargo.toml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let src = std::fs::read_to_string(&manifest).ok()?;
    let rev = parse_workspace_rune_rev(&src)?;
    if rev.len() >= 7 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        let short = &rev[..rev.len().min(10)];
        println!("cargo:rustc-env=OPENCODE_RUNE_PIN_COMMIT={short}");
        Some(rev.to_owned())
    } else {
        None
    }
}

/// Returns the byte index of the closing quote matching `bytes[start]` (`"` or `'`).
fn scan_toml_quote(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = bytes[start];
    let mut i = start + 1;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if quote == b'"' && b == b'\\' {
            escaped = true;
        } else if b == quote {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Strips a trailing `# ...` TOML comment while ignoring `#` inside quoted strings.
fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => match scan_toml_quote(bytes, i) {
                Some(end) => i = end + 1,
                None => return line,
            },
            b'#' => return &line[..i],
            _ => i += 1,
        }
    }
    line
}

/// Parser state while scanning `Cargo.toml` for `[workspace.dependencies]`'s `rune` revision.
enum ScanState {
    OtherSection,
    WorkspaceDeps,
    WorkspaceDepsRune,
    /// Inside `rune = { ... }`, tracking nested `{}` / `[]` depth inside the outer inline table
    /// (`braces == 0 && brackets == 0` is directly at `rune`'s top-level keys).
    RuneInlineTable { braces: usize, brackets: usize, at_key: bool },
    /// Inside a multiline `{}` or `[]` value of another entry, skipping until all delimiters close.
    SkippingValue { braces: usize, brackets: usize, return_to_rune: bool },
}

enum InlineStep<'a> {
    Found(&'a str),
    Closed,
    Open { braces: usize, brackets: usize, at_key: bool },
    Invalid,
}

enum RevField<'a> {
    NotRev,
    Found(&'a str),
    Invalid,
}

/// Matches a bare, double-quoted, or single-quoted TOML key equal to `key`, returning the slice
/// immediately following it (ensuring bare keys stop at a non-key byte).
fn strip_toml_key<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    if let Some(rest) = s.strip_prefix('"').and_then(|r| r.strip_prefix(key)).and_then(|r| r.strip_prefix('"')) {
        Some(rest)
    } else if let Some(rest) = s.strip_prefix('\'').and_then(|r| r.strip_prefix(key)).and_then(|r| r.strip_prefix('\'')) {
        Some(rest)
    } else {
        let rest = s.strip_prefix(key)?;
        let is_key_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        (!rest.as_bytes().first().copied().is_some_and(is_key_byte)).then_some(rest)
    }
}

/// Classifies a `[...]` table header (supporting bare and single/double-quoted key segments).
fn classify_toml_section(hdr: &str) -> ScanState {
    let Some(rest) = strip_toml_key(hdr.trim(), "workspace")
        .and_then(|r| r.trim_start().strip_prefix('.'))
        .and_then(|r| strip_toml_key(r.trim_start(), "dependencies"))
        .map(str::trim_start)
    else {
        return ScanState::OtherSection;
    };
    if rest.is_empty() {
        ScanState::WorkspaceDeps
    } else if rest
        .strip_prefix('.')
        .and_then(|r| strip_toml_key(r.trim_start(), "rune"))
        .is_some_and(|r| r.trim().is_empty())
    {
        ScanState::WorkspaceDepsRune
    } else {
        ScanState::OtherSection
    }
}

/// Reads a single- or double-quoted TOML string value immediately after `=`.
fn read_toml_str_rhs(after_eq: &str) -> Option<&str> {
    let rhs = after_eq.trim_start();
    let first = rhs.as_bytes().first().copied()?;
    if !matches!(first, b'"' | b'\'') {
        return None;
    }
    let end = scan_toml_quote(rhs.as_bytes(), 0)?;
    Some(rhs[1..end].trim())
}

/// Parses a `rev = "..."` / `"rev" = "..."` / `'rev' = '...'` assignment at the start of `s`.
fn parse_rev_assignment(s: &str) -> RevField<'_> {
    let Some(after_eq) = strip_toml_key(s, "rev").and_then(|r| r.trim_start().strip_prefix('=')) else {
        return RevField::NotRev;
    };
    read_toml_str_rhs(after_eq).map_or(RevField::Invalid, RevField::Found)
}

/// Updates `{}` and `[]` nesting depth across a comment-stripped line, skipping quoted strings.
fn advance_delimiters(s: &str, mut braces: usize, mut brackets: usize) -> (usize, usize) {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let Some(end) = scan_toml_quote(bytes, i) else {
                    return (braces, brackets);
                };
                i = end + 1;
            }
            b'{' => {
                braces += 1;
                i += 1;
            }
            b'}' => {
                braces = braces.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                brackets += 1;
                i += 1;
            }
            b']' => {
                brackets = brackets.saturating_sub(1);
                i += 1;
            }
            _ => i += 1,
        }
    }
    (braces, brackets)
}

/// Scans one comment-stripped line inside `rune = { ... }`, returning the extracted `rev` if found
/// at top level or the updated delimiter state for subsequent lines of a multiline inline table.
fn scan_rune_inline(body: &str, mut braces: usize, mut brackets: usize, mut at_key: bool) -> InlineStep<'_> {
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if braces == 0 && brackets == 0 && at_key && matches!(b, b'r' | b'"' | b'\'') {
            match parse_rev_assignment(&body[i..]) {
                RevField::Found(rev) => return InlineStep::Found(rev),
                RevField::Invalid => return InlineStep::Invalid,
                RevField::NotRev => {}
            }
        }
        match b {
            b'"' | b'\'' => {
                let Some(end) = scan_toml_quote(bytes, i) else {
                    return InlineStep::Invalid;
                };
                i = end + 1;
                if braces == 0 && brackets == 0 {
                    at_key = false;
                }
                continue;
            }
            b'{' => {
                braces += 1;
                at_key = false;
            }
            b'}' => {
                if braces == 0 {
                    return if brackets == 0 { InlineStep::Closed } else { InlineStep::Invalid };
                }
                braces -= 1;
            }
            b'[' => {
                brackets += 1;
                at_key = false;
            }
            b']' => {
                if brackets == 0 {
                    return InlineStep::Invalid;
                }
                brackets -= 1;
            }
            b',' if braces == 0 && brackets == 0 => at_key = true,
            b' ' | b'\t' if braces == 0 && brackets == 0 => {}
            _ if braces == 0 && brackets == 0 => at_key = false,
            _ => {}
        }
        i += 1;
    }
    InlineStep::Open { braces, brackets, at_key }
}

/// Extracts `rev = "..."` or `rev = '...'` from `[workspace.dependencies]`'s `rune` entry
/// (single- or multiline `rune = { ... }`, `rune.rev = "..."`, or `[workspace.dependencies.rune]`,
/// with bare or single/double-quoted keys).
fn parse_workspace_rune_rev(src: &str) -> Option<&str> {
    let mut state = ScanState::OtherSection;
    for raw in src.lines() {
        let line = strip_toml_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        match state {
            ScanState::RuneInlineTable { braces, brackets, at_key } => {
                match scan_rune_inline(line, braces, brackets, at_key) {
                    InlineStep::Found(rev) => return Some(rev),
                    InlineStep::Invalid => return None,
                    InlineStep::Closed => state = ScanState::WorkspaceDeps,
                    InlineStep::Open { braces, brackets, at_key } => {
                        state = ScanState::RuneInlineTable { braces, brackets, at_key };
                    }
                }
            }
            ScanState::SkippingValue { braces, brackets, return_to_rune } => {
                let (braces, brackets) = advance_delimiters(line, braces, brackets);
                state = if braces == 0 && brackets == 0 {
                    if return_to_rune { ScanState::WorkspaceDepsRune } else { ScanState::WorkspaceDeps }
                } else {
                    ScanState::SkippingValue { braces, brackets, return_to_rune }
                };
            }
            ScanState::OtherSection | ScanState::WorkspaceDeps | ScanState::WorkspaceDepsRune => {
                if let Some(hdr) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                    state = classify_toml_section(hdr);
                    continue;
                }
                match state {
                    ScanState::WorkspaceDepsRune => {
                        match parse_rev_assignment(line) {
                            RevField::Found(rev) => return Some(rev),
                            RevField::Invalid => return None,
                            RevField::NotRev => {}
                        }
                        let (braces, brackets) = advance_delimiters(line, 0, 0);
                        if braces > 0 || brackets > 0 {
                            state = ScanState::SkippingValue { braces, brackets, return_to_rune: true };
                        }
                    }
                    ScanState::WorkspaceDeps => {
                        if let Some(rest) = strip_toml_key(line, "rune") {
                            let trimmed = rest.trim_start();
                            if let Some(dotted) = trimmed.strip_prefix('.') {
                                match parse_rev_assignment(dotted.trim_start()) {
                                    RevField::Found(rev) => return Some(rev),
                                    RevField::Invalid => return None,
                                    RevField::NotRev => {}
                                }
                            } else if let Some(inner) =
                                trimmed.strip_prefix('=').and_then(|s| s.trim_start().strip_prefix('{'))
                            {
                                match scan_rune_inline(inner, 0, 0, true) {
                                    InlineStep::Found(rev) => return Some(rev),
                                    InlineStep::Invalid => return None,
                                    InlineStep::Closed => continue,
                                    InlineStep::Open { braces, brackets, at_key } => {
                                        state = ScanState::RuneInlineTable { braces, brackets, at_key };
                                        continue;
                                    }
                                }
                            }
                        }
                        let (braces, brackets) = advance_delimiters(line, 0, 0);
                        if braces > 0 || brackets > 0 {
                            state = ScanState::SkippingValue { braces, brackets, return_to_rune: false };
                        }
                    }
                    ScanState::OtherSection | ScanState::RuneInlineTable { .. } | ScanState::SkippingValue { .. } => {}
                }
            }
        }
    }
    None
}
