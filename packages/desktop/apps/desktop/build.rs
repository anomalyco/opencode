// The system DLLs loaded on first use: DELAY_LOADED, shared with the app as a library (apps/desktop-library).
include!("delay_loaded.rs");
// Build-time embedding and `.psbc` precompilation of built-in plugins (`plugins/`).
#[cfg(feature = "embed-plugins")]
include!("embed_plugins.rs");
// Build-time `.psbc` precompilation of wasm32-reachable static host JS chunks.
#[cfg(feature = "embed-plugins")]
include!("host_chunks.rs");
// Build-time `.psbcpack` externalization of wasm32 built-in plugin modules.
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
    println!("cargo:rerun-if-env-changed=CI");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_TRACK_GIT_HEAD");
    #[allow(clippy::disallowed_methods)]
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    // A build recording the profile-guided optimisation profile (`apps/desktop/scripts/pgo.ps1`) writes it
    // before the fast exit (`launch::write_profile`).
    println!("cargo:rustc-check-cfg=cfg(pgo_generate)");
    println!("cargo:rustc-check-cfg=cfg(disk_builtins)");
    println!("cargo:rustc-check-cfg=cfg(rune_wasm_split)");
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
    #[cfg(feature = "embed-plugins")]
    let office = std::env::var_os("CARGO_FEATURE_OFFICE").is_some();
    let force_embed = env("OPENCODE_RUNE_EMBED_PLUGINS").as_deref() == Some("1");
    #[cfg_attr(not(feature = "embed-plugins"), allow(unused_variables))]
    let rune_pin = embed_rune_pin_commit(manifest_path);
    if packaged || release_profile || wasm || force_embed {
        #[cfg(feature = "embed-plugins")]
        embed_js_plugins(manifest_path, out_path, wasm, office, rune_pin.as_deref());
        #[cfg(not(feature = "embed-plugins"))]
        panic!(
            "opencode-desktop requires the `embed-plugins` Cargo feature for packaged, release, \
             wasm32, or OPENCODE_RUNE_EMBED_PLUGINS=1 builds (pass `--features embed-plugins` or \
             keep default features enabled)."
        );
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
#[allow(dead_code)]
pub static PSBC_PACKS: &[(&str, &str)] = &[];
#[cfg(not(target_arch = \"wasm32\"))]
#[allow(dead_code)]
pub static TSCONFIG: &str = \"\";
";
    let path = out.join("js_builtins.rs");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(STUB) {
        std::fs::write(&path, STUB).ok();
    }
}

/// The build's commit (`OPENCODE_RUNE_COMMIT`) and `.rdata` provenance stamp
/// (`OPENCODE_RUNE_BUILD_STAMP`). Always honors an explicit `OPENCODE_RUNE_COMMIT` override.
/// Resolves `git rev-parse HEAD` and watches `.git/HEAD` + `.git/logs/HEAD` only when
/// `track_git_head` is set (packaged builds, CI, or `OPENCODE_RUNE_TRACK_GIT_HEAD=1`); untracked
/// local builds emit no commit SHA so they neither recompile `opencode-desktop` on every commit,
/// rebase, or checkout nor embed a stale SHA across commits.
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
/// `[workspace.dependencies]` in the workspace `Cargo.toml` without `toml_edit` so exported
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

/// Extracts `rev = "..."` or `rev = '...'` from `[workspace.dependencies]`'s `rune` entry
/// (`rune = { ... }`, `rune.rev = "..."`, or `[workspace.dependencies.rune]`).
fn parse_workspace_rune_rev(src: &str) -> Option<&str> {
    let mut section = "";
    for raw in src.lines() {
        let line = strip_toml_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(hdr) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = hdr.trim();
            continue;
        }
        let body = if section == "workspace.dependencies.rune" {
            line
        } else if section == "workspace.dependencies" {
            let Some(rest) = line.strip_prefix("rune") else {
                continue;
            };
            let trimmed = rest.trim_start();
            if let Some(dotted) = trimmed.strip_prefix('.') {
                dotted.trim_start()
            } else if let Some(inner) = trimmed.strip_prefix('=').and_then(|s| s.trim_start().strip_prefix('{')) {
                inner
            } else {
                continue;
            }
        } else {
            continue;
        };
        if let Some(rev) = extract_toml_rev(body) {
            return Some(rev);
        }
    }
    None
}

/// Extracts a top-level `rev = "..."` or `rev = '...'` string value from a comment-stripped TOML
/// inline-table body or assignment line, skipping quoted strings and nested brackets/braces.
fn extract_toml_rev(body: &str) -> Option<&str> {
    let bytes = body.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut at_boundary = true;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'"' | b'\'' => {
                i = scan_toml_quote(bytes, i)? + 1;
                at_boundary = false;
                continue;
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            b'r' if depth == 0 && at_boundary && bytes[i..].starts_with(b"rev") => {
                if let Some(rhs) = body[i + 3..].trim_start().strip_prefix('=') {
                    let rhs = rhs.trim_start();
                    let first = rhs.as_bytes().first().copied()?;
                    if !matches!(first, b'"' | b'\'') {
                        return None;
                    }
                    let end = scan_toml_quote(rhs.as_bytes(), 0)?;
                    return Some(rhs[1..end].trim());
                }
            }
            _ => {}
        }
        at_boundary = matches!(b, b' ' | b'\t' | b',' | b'{');
        i += 1;
    }
    None
}
