//! Builds or locates `libghostty-vt.a` (`v1.4.0`, commit `83fb95624b`).
//!
//! Lookup order:
//! 1. `GHOSTTY_VT_LIB=/path/to/libghostty-vt.a`: offline override, zero Zig or network use.
//! 2. Warm machine cache (`$GHOSTTY_VT_CACHE_DIR`, else `~/.cache/seer/ghostty-vt/<key>/libghostty-vt.a`,
//!    or `%LOCALAPPDATA%\seer\ghostty-vt\<key>\ghostty-vt-static.lib` on Windows):
//!    links immediately with zero downloads and zero Zig invocations.
//! 3. Cold miss under exclusive `<cache>/.build.lock`: resolves Zig `0.17.x` (`ZIG`, `PATH`, or
//!    SHA256-verified official Zig `0.17.0` archive), fetches SHA256-verified Ghostty `v1.4.0`
//!    source tarball (or `GHOSTTY_SOURCE_DIR`), builds static `ReleaseFast` archive (`ReleaseSmall`
//!    on `wasm32`), and publishes
//!    it atomically into the cache.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

include!("build_support.rs");

const ZIG_VERSION_TIMEOUT: Duration = Duration::from_secs(15);
const AROCC_FETCH_TIMEOUT: Duration = Duration::from_secs(600);
const TAR_EXTRACT_TIMEOUT: Duration = Duration::from_secs(120);
const ZIG_BUILD_TIMEOUT: Duration = Duration::from_secs(600);
/// How often `zig build` runs when its package downloads fail (10, 20 and 30 s apart).
const ZIG_BUILD_ATTEMPTS: u64 = 4;
/// Maximum size for a single Zig package archive downloaded via the HTTPS fallback.
const ZIG_PKG_FALLBACK_MAX_BYTES: u64 = 64 << 20;
/// Cap on distinct URLs seeded via the HTTPS fallback in one `zig build` invocation.
const ZIG_FALLBACK_MAX_URLS: usize = 16;

/// Whether zig's stderr says a package download failed in a way another try can mend: the name server,
/// the connection, or the server's own error. A wrong hash or a missing file is not tried again.
fn download_failed(stderr: &str) -> bool {
    ["NameServerFailure", "server connection failed", "unable to connect to server", "ConnectionResetByPeer", "ConnectionTimedOut", "ConnectionRefused", "NetworkUnreachable", "TlsInitializationFailed", "EndOfStream", "bad HTTP response code: '5"]
        .iter()
        .any(|sign| stderr.contains(sign))
}
/// Ends the build script with the whole message: a failure names its cause (zig's stderr), not one line of it.
fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}

fn cargo_env(name: &str) -> String {
    std::env::var_os(name)
        .and_then(|v| v.into_string().ok())
        .unwrap_or_else(|| fail(&format!("terminal build: {name} is not set or not valid UTF-8")))
}

fn cargo_out_dir() -> PathBuf {
    std::env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| fail("terminal build: OUT_DIR is not set"))
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(terminal_wasm_guest)");
    run(false, "");
}

pub(crate) fn run(is_guest: bool, src_prefix: &str) {
    println!("cargo:rerun-if-changed={src_prefix}build.rs");
    println!("cargo:rerun-if-changed={src_prefix}build_support.rs");
    println!("cargo:rerun-if-changed={src_prefix}build_support/cache.rs");
    println!("cargo:rerun-if-changed={src_prefix}build_support/command.rs");
    for var in [
        "GHOSTTY_VT_LIB",
        "GHOSTTY_VT_CACHE_DIR",
        "GHOSTTY_SOURCE_DIR",
        "GHOSTTY_ZIG_SYSTEM_DIR",
        "ZIG",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let target = cargo_env("TARGET");
    if !is_guest && target.starts_with("wasm32") {
        return;
    }
    let host = cargo_env("HOST");

    if let Some(raw) = std::env::var_os("GHOSTTY_VT_LIB").filter(|s| !s.is_empty()) {
        let lib = resolve_lib_override(Path::new(&raw)).unwrap_or_else(|e| fail(&e));
        emit_link(&lib, &target);
        return;
    }

    let cache_root = default_cache_root();
    let archive_name = static_lib_filename(&target);
    if let Some(src_dir) = std::env::var_os("GHOSTTY_SOURCE_DIR").filter(|s| !s.is_empty()) {
        let out_dir = cargo_out_dir();
        let dest = out_dir.join("override-build").join(archive_name);
        let _lock = CacheLock::acquire(&cache_root.join(".build.lock"))
            .unwrap_or_else(|e| fail(&e));
        build_from_source(Path::new(&src_dir), &cache_root, &host, &target, &dest)
            .unwrap_or_else(|e| fail(&e));
        emit_link(&dest, &target);
        return;
    }

    let zig_tgt = zig_target(&target).unwrap_or_else(|e| fail(&e));
    let (_, opt_key) = zig_optimize(&target);
    let key = if zig_tgt.contains(".2.") {
        format!("ghostty-{}-{zig_tgt}-{opt_key}", &GHOSTTY_COMMIT[..12])
    } else {
        format!("ghostty-{}-{target}-{opt_key}", &GHOSTTY_COMMIT[..12])
    };
    let cached_archive = cache_root.join(&key).join(archive_name);

    let archive = ensure_cached_archive(&cache_root, &cached_archive, |dest| {
        build_cold(&cache_root, &host, &target, dest)
    })
    .unwrap_or_else(|e| fail(&e));

    emit_link(&archive, &target);
}

fn default_cache_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("GHOSTTY_VT_CACHE_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    // Keep the legacy `seer/ghostty-vt` cache directory name for CI cache compatibility.
    if cfg!(windows)
        && let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty())
    {
        return PathBuf::from(local).join("seer").join("ghostty-vt");
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg).join("seer").join("ghostty-vt");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home).join(".cache").join("seer").join("ghostty-vt");
    }
    cargo_out_dir().join("ghostty-vt-cache")
}

fn static_lib_filename(target: &str) -> &'static str {
    if target.contains("windows") {
        "ghostty-vt-static.lib"
    } else {
        "libghostty-vt.a"
    }
}

fn emit_link(archive: &Path, target: &str) {
    if target.contains("windows") {
        let dir = archive
            .parent()
            .unwrap_or_else(|| fail("terminal build: archive path has no parent directory"));
        let name = archive
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_else(|| fail("terminal build: invalid archive file name"));
        println!("cargo:rustc-link-search=native={}", dir.display());
        println!("cargo:rustc-link-lib=static:+verbatim={name}");
        return;
    }

    let name = archive.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let link_dir = if let Some(stem) = name.strip_prefix("lib").and_then(|s| s.strip_suffix(".a")) {
        let dir = archive
            .parent()
            .unwrap_or_else(|| fail("terminal build: archive path has no parent directory"));
        println!("cargo:rustc-link-search=native={}", dir.display());
        println!("cargo:rustc-link-lib=static={stem}");
        dir.to_path_buf()
    } else {
        // Custom filename via GHOSTTY_VT_LIB: stage as `$OUT_DIR/libghostty-vt.a` for Apple/Unix `ld`.
        let out_dir = cargo_out_dir();
        let staged = out_dir.join("libghostty-vt.a");
        fs::copy(archive, &staged)
            .unwrap_or_else(|e| fail(&format!("terminal build: copy override failed ({e})")));
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=ghostty-vt");
        out_dir
    };
    let _ = link_dir;
    if target.contains("apple") {
        println!("cargo:rustc-link-lib=c++");
    }
}

fn zig_system_dir() -> Option<OsString> {
    std::env::var_os("GHOSTTY_ZIG_SYSTEM_DIR").filter(|s| !s.is_empty())
}

fn ensure_global_cache(cache_root: &Path) -> Result<PathBuf, String> {
    let global_cache = cache_root.join("zig-pkg-cache");
    fs::create_dir_all(&global_cache)
        .map_err(|e| format!("terminal build: mkdir zig-pkg-cache failed ({e})"))?;
    Ok(global_cache)
}

fn ensure_build_zig(source_dir: &Path) -> Result<(), String> {
    if source_dir.join("build.zig").is_file() {
        return Ok(());
    }
    Err(format!("terminal build: source directory `{}` does not contain build.zig", source_dir.display()))
}

fn fetch_and_extract_ghostty(work_dir: &Path) -> Result<PathBuf, String> {
    let tarball = work_dir.join("libghostty-vt-source.tar.gz");
    let policy = FetchPolicy::for_archive(GHOSTTY_TARBALL_MAX_BYTES);
    fetch_verified_archive("libghostty-vt-source.tar.gz", &[GHOSTTY_TARBALL_URL.to_owned()], GHOSTTY_TARBALL_SHA256, &tarball, &policy)?;
    let src_dir = work_dir.join("src");
    fs::create_dir_all(&src_dir).map_err(|e| format!("terminal build: mkdir src failed ({e})"))?;
    extract_tar(&tarball, &src_dir, true)?;
    fs::remove_file(&tarball).ok();
    Ok(src_dir)
}

fn build_cold(cache_root: &Path, host: &str, target: &str, dest: &Path) -> Result<(), String> {
    let work_dir = cache_root.join(format!(".work-{}", unique_suffix()));
    let arocc_dir = work_dir.join("arocc");
    let ghostty_failed = AtomicBool::new(false);
    let need_arocc = zig_system_dir().is_none() && !arocc_cached(&cache_root.join("zig-pkg-cache"));
    let result = (|| {
        fs::create_dir_all(&work_dir)
            .map_err(|e| format!("terminal build: failed to create scratch dir `{}` ({e})", work_dir.display()))?;
        // Overlap independent bootstrap under `.build.lock`: Ghostty writes `.work-*/{libghostty-*,src}`,
        // best-effort `arocc` tarball prefetch writes `.work-*/arocc`, and Zig uses `.zig-stage-*`,
        // `dist.folder`, and `zig-pkg-cache`. Warnings return to print on the main thread.
        let (src_res, zig_res) = std::thread::scope(|scope| {
            let ghostty = scope.spawn(|| {
                fetch_and_extract_ghostty(&work_dir).inspect_err(|_| ghostty_failed.store(true, Ordering::Relaxed))
            });
            let arocc = if need_arocc {
                Some(scope.spawn(|| fetch_and_extract_arocc(&arocc_dir)))
            } else {
                None
            };
            let zig = resolve_or_bootstrap_zig(cache_root, host);
            let arocc_pkg = arocc.and_then(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)));
            let zig = zig.and_then(|zig| {
                let warning = if need_arocc && !ghostty_failed.load(Ordering::Relaxed) {
                    prefetch_arocc(&zig, &ensure_global_cache(cache_root)?, arocc_pkg.as_deref())
                } else {
                    None
                };
                Ok((zig, warning))
            });
            (ghostty.join().unwrap_or_else(|p| std::panic::resume_unwind(p)), zig)
        });
        let src_dir = src_res?;
        let (zig, arocc_warning) = zig_res?;
        if let Some(warning) = arocc_warning { println!("cargo:warning={warning}"); }
        build_from_source_with_zig(&src_dir, true, &zig, cache_root, target, dest)
    })();
    fs::remove_dir_all(&work_dir).ok();
    result
}

fn build_from_source(source_dir: &Path, cache_root: &Path, host: &str, target: &str, dest: &Path) -> Result<(), String> {
    ensure_build_zig(source_dir)?;
    let zig = resolve_or_bootstrap_zig(cache_root, host)?;
    if zig_system_dir().is_none()
        && let Some(warning) = prefetch_arocc(&zig, &ensure_global_cache(cache_root)?, None)
    {
        println!("cargo:warning={warning}");
    }
    build_from_source_with_zig(source_dir, false, &zig, cache_root, target, dest)
}

fn build_from_source_with_zig(source_dir: &Path, owned_source: bool, zig: &Path, cache_root: &Path, target: &str, dest: &Path) -> Result<(), String> {
    ensure_build_zig(source_dir)?;
    let scratch = cache_root.join(format!(".zig-build-{}", unique_suffix()));
    let result = (|| {
        let build_src = scratch.join("tree");
        stage_source_tree(source_dir, &scratch, &build_src, owned_source)?;
        let prefix = scratch.join("out");
        let local_cache = scratch.join("zig-cache");
        let global_cache = ensure_global_cache(cache_root)?;

        let (opt_mode, _) = zig_optimize(target);
        let mut cmd = Command::new(zig);
        cmd.arg("build")
            .arg("-Demit-lib-vt=true")
            .arg(format!("-Doptimize={opt_mode}"))
            // Its SIMD paths are C++ (highway), which a page's module has no runtime for.
            .arg(format!("-Dsimd={}", !target.starts_with("wasm32")))
            .arg(format!("-Dtarget={}", zig_target(target)?))
            .arg("-Dcpu=baseline")
            .arg(format!("-Dversion-string={GHOSTTY_VERSION}"))
            .arg("-Dapp-runtime=none")
            .arg("-Demit-xcframework=false")
            .arg("-Demit-themes=false")
            .arg("--prefix")
            .arg(&prefix)
            .arg("--cache-dir")
            .arg(&local_cache)
            .env("ZIG_GLOBAL_CACHE_DIR", &global_cache)
            .current_dir(&build_src);

        let sys_dir = zig_system_dir();
        let offline_system = sys_dir.is_some();
        if let Some(sys_dir) = sys_dir {
            cmd.arg("--system").arg(sys_dir);
        }

        // `zig build` downloads Ghostty's packages itself, once each. A download that fails on the name
        // server or the connection is tried again: what zig did fetch stays in the package cache, so each
        // try has less left to download. On 25 Nov a release's Linux job had lost its cache, zig's name
        // lookups failed (`NameServerFailure`) for two tarballs, and the release published for no platform.
        let mut seeded_urls: HashSet<String> = HashSet::new();
        let mut attempt = 1;
        let output = loop {
            let output = run_command_with_timeout(
                &mut cmd,
                ZIG_BUILD_TIMEOUT,
                "`zig build -Demit-lib-vt=true`",
            )?;
            if output.status.success() {
                if attempt > 1 || !seeded_urls.is_empty() {
                    println!(
                        "cargo:warning=terminal build: `zig build` succeeded (try {attempt} of {ZIG_BUILD_ATTEMPTS}, {} fallback-seeded)",
                        seeded_urls.len()
                    );
                }
                break output;
            }
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            if !download_failed(&stderr) {
                break output;
            }
            if !offline_system
                && seeded_urls.len() < ZIG_FALLBACK_MAX_URLS
                && seed_failed_zig_packages(zig, &global_cache, &scratch, &stderr, &mut seeded_urls) > 0
            {
                continue;
            }
            if attempt == ZIG_BUILD_ATTEMPTS {
                break output;
            }
            println!("cargo:warning=terminal build: `zig build` could not download a package (try {attempt} of {ZIG_BUILD_ATTEMPTS}); trying again");
            std::thread::sleep(Duration::from_secs(10 * attempt));
            attempt += 1;
        };
        if !output.status.success() {
            // zig's last lines, not its last one: on 18 Nov the last one was the caret under the error.
            let stderr = String::from_utf8_lossy(&output.stderr);
            let lines: Vec<&str> = stderr.lines().collect();
            let tail = lines[lines.len().saturating_sub(60)..].join("\n");
            return Err(format!(
                "terminal build: `zig build -Demit-lib-vt=true` failed ({}); zig's stderr, last {} of {} lines:\n{tail}",
                output.status,
                lines.len().min(60),
                lines.len()
            ));
        }

        let built = prefix.join("lib").join(static_lib_filename(target));
        if !archive_present(&built) {
            return Err(format!(
                "terminal build: zig build succeeded without producing `{}`",
                built.display()
            ));
        }
        publish_atomic(&built, dest)
    })();
    fs::remove_dir_all(&scratch).ok();
    result
}

const ZIG_FALLBACK_HOSTS: &[&str] = &[
    "deps.files.ghostty.org",
    "tip.files.ghostty.org",
    "github.com",
    "codeload.github.com",
    "objects.githubusercontent.com",
    "codeberg.org",
];

fn zig_fallback_archive_name(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if !ZIG_FALLBACK_HOSTS.contains(&host) {
        return None;
    }
    let clean = path.split(['?', '#']).next()?;
    let name = clean.rsplit('/').next()?;
    if name.is_empty()
        || name.contains("..")
        || name.contains('\\')
        || ![".tar.gz", ".tar.xz", ".tar.zst", ".tgz", ".zip"]
            .iter()
            .any(|ext| name.ends_with(ext))
    {
        return None;
    }
    Some(name)
}

fn extract_failed_zig_urls(stderr: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for line in stderr.lines() {
        let Some((_, after)) = line.split_once(".url") else {
            continue;
        };
        let Some((_, quoted)) = after.split_once('"') else {
            continue;
        };
        let Some((url, _)) = quoted.split_once('"') else {
            continue;
        };
        if zig_fallback_archive_name(url).is_some() && !urls.iter().any(|u| u == url) {
            urls.push(url.to_owned());
        }
    }
    urls
}

/// When Zig's built-in TLS client fails to fetch a build.zig.zon tarball (e.g. TlsInitializationFailed
/// on macOS runners), downloads the archive via `curl` and imports it offline with `zig fetch`.
/// Zig still verifies its own pinned build.zig.zon multihash before using the cached package.
fn seed_failed_zig_packages(
    zig: &Path,
    global_cache: &Path,
    scratch: &Path,
    stderr: &str,
    seeded: &mut HashSet<String>,
) -> usize {
    let policy = FetchPolicy::for_archive(ZIG_PKG_FALLBACK_MAX_BYTES);
    let mut count = 0usize;
    for url in extract_failed_zig_urls(stderr) {
        if seeded.len() >= ZIG_FALLBACK_MAX_URLS || !seeded.insert(url.clone()) {
            continue;
        }
        let Some(name) = zig_fallback_archive_name(&url) else {
            continue;
        };
        let idx = seeded.len();
        let archive = scratch.join(format!("fallback-{idx}-{name}"));
        if let Err(e) = fetch_https_archive(name, &url, &archive, &policy) {
            println!("cargo:warning=terminal build: HTTPS fallback failed for {url}: {e}");
            fs::remove_file(&archive).ok();
            continue;
        }
        // Extract first and strip any single top-level directory before calling `zig fetch <dir>`:
        // Zig 0.17.0's `zig fetch <tarball>` has a bug where `recompress` packs the parent temp dir
        // instead of the stripped package root, causing a hash mismatch on the subsequent `zig build`.
        let unpacked = scratch.join(format!("fallback-{idx}-unpacked"));
        fs::remove_dir_all(&unpacked).ok();
        if let Err(e) = fs::create_dir_all(&unpacked)
            .map_err(|err| format!("mkdir failed ({err})"))
            .and_then(|()| extract_tar(&archive, &unpacked, false))
        {
            println!("cargo:warning=terminal build: extract failed for fallback {name}: {e}");
            fs::remove_file(&archive).ok();
            fs::remove_dir_all(&unpacked).ok();
            continue;
        }
        fs::remove_file(&archive).ok();
        let pkg_dir = single_subdir(&unpacked).unwrap_or_else(|| unpacked.clone());
        let res = zig_fetch_hash(zig, global_cache, pkg_dir.as_os_str());
        fs::remove_dir_all(&unpacked).ok();
        match res {
            Ok(hash) => {
                println!("cargo:warning=terminal build: seeded zig package via HTTPS fallback: {name} -> {hash}");
                count += 1;
            }
            Err(e) => println!("cargo:warning=terminal build: offline `zig fetch` failed for {name}: {e}"),
        }
    }
    count
}

fn single_subdir(dir: &Path) -> Option<PathBuf> {
    let mut only: Option<PathBuf> = None;
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        if only.is_some() {
            return None;
        }
        if !entry.file_type().ok()?.is_dir() {
            return None;
        }
        only = Some(entry.path());
    }
    only
}

// A second source, not a replacement, for the one package Ghostty's build fetches from codeberg.org: `arocc`, named
// by `translate_c`'s build.zig.zon. On 18 Nov codeberg.org left DNS (registrar hold) and every cold build failed.
// `zig fetch` stores the GitHub copy at the same commit under the hash zig computes from its contents; `zig build`
// takes it only if that is the pinned hash, so a changed copy is never used and zig tries Codeberg as before.
// Remove once Ghostty's build no longer names Codeberg, or once every package comes through GHOSTTY_ZIG_SYSTEM_DIR.
const AROCC_GITHUB: &str = "git+https://github.com/Vexu/arocc#d0c8c4d9c55daa7ef6e40cf0f630a5b5e900989b";
const AROCC_TARBALL: &str = "https://codeload.github.com/Vexu/arocc/tar.gz/d0c8c4d9c55daa7ef6e40cf0f630a5b5e900989b";
const AROCC_HASH: &str = "aro-0.0.0-JSD1QtuBNwCASyBtNF3pqTl_W3oAJQGEVyFAtrBSE_Pa";

fn arocc_cached(global_cache: &Path) -> bool {
    let packages = global_cache.join("p");
    packages.join(AROCC_HASH).exists() || packages.join(format!("{AROCC_HASH}.tar.gz")).exists()
}

fn fetch_and_extract_arocc(dir: &Path) -> Option<PathBuf> {
    fs::create_dir_all(dir).ok()?;
    let archive = dir.join("arocc.tar.gz");
    let policy = FetchPolicy {
        max_attempts: 1,
        total_budget: Duration::from_secs(30),
        per_attempt_timeout: Duration::from_secs(30),
        ..FetchPolicy::for_archive(ZIG_PKG_FALLBACK_MAX_BYTES)
    };
    fetch_https_archive("arocc.tar.gz", AROCC_TARBALL, &archive, &policy).ok()?;
    let unpacked = dir.join("unpacked");
    fs::create_dir_all(&unpacked).ok()?;
    extract_tar(&archive, &unpacked, false).ok()?;
    fs::remove_file(&archive).ok();
    Some(single_subdir(&unpacked).unwrap_or(unpacked))
}

fn zig_fetch_hash(zig: &Path, global_cache: &Path, target: &OsStr) -> Result<String, String> {
    let mut cmd = Command::new(zig);
    cmd.arg("fetch")
        .arg(target)
        .env("ZIG_GLOBAL_CACHE_DIR", global_cache)
        .current_dir(global_cache);
    let out = run_command_with_timeout(&mut cmd, AROCC_FETCH_TIMEOUT, "`zig fetch`")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        return Err(format!("`zig fetch` failed ({}): {last}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or("").trim().to_owned())
}

fn prefetch_arocc(zig: &Path, global_cache: &Path, local_pkg: Option<&Path>) -> Option<String> {
    if arocc_cached(global_cache) {
        return None;
    }
    // Import the extracted directory (not the tarball; see Zig 0.17.0 `recompress` note above)
    // only when Zig computes the exact pinned `AROCC_HASH`; otherwise fall back to `AROCC_GITHUB`.
    if let Some(pkg_dir) = local_pkg
        && zig_fetch_hash(zig, global_cache, pkg_dir.as_os_str()).is_ok_and(|h| h == AROCC_HASH)
    {
        return None;
    }
    let note = match zig_fetch_hash(zig, global_cache, OsStr::new(AROCC_GITHUB)) {
        Ok(hash) if hash == AROCC_HASH => return None,
        Ok(hash) => format!("its hash is `{hash}`, not the pinned `{AROCC_HASH}`"),
        Err(err) => err,
    };
    Some(format!("terminal build: arocc from GitHub ({AROCC_GITHUB}): {note}; zig build fetches it from codeberg.org as before"))
}

fn publish_atomic(built: &Path, dest: &Path) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| "terminal build: destination has no parent".to_owned())?;
    fs::create_dir_all(parent).map_err(|e| {
        format!(
            "terminal build: failed to create `{}` ({e})",
            parent.display()
        )
    })?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        dest.file_name().and_then(|s| s.to_str()).unwrap_or("lib"),
        unique_suffix()
    ));
    fs::copy(built, &tmp).map_err(|e| {
        format!(
            "terminal build: failed to copy archive to `{}` ({e})",
            tmp.display()
        )
    })?;
    if cfg!(windows) && dest.exists() {
        fs::remove_file(dest).ok();
    }
    fs::rename(&tmp, dest).map_err(|e| {
        fs::remove_file(&tmp).ok();
        format!(
            "terminal build: failed to move archive into `{}` ({e})",
            dest.display()
        )
    })
}

fn resolve_or_bootstrap_zig(cache_root: &Path, host: &str) -> Result<PathBuf, String> {
    if let Some(raw) = std::env::var_os("ZIG").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(raw);
        let ver = zig_version_of(&path)?;
        if !ver.starts_with("0.17.") {
            return Err(format!(
                "terminal build: ZIG at `{}` is version `{ver}`, expected 0.17.x",
                path.display()
            ));
        }
        return Ok(path);
    }

    let path_zig = PathBuf::from("zig");
    if let Ok(ver) = zig_version_of(&path_zig)
        && ver.starts_with("0.17.")
    {
        return Ok(path_zig);
    }

    let dist = zig_dist_for_host(host)?;
    let install_dir = cache_root.join(dist.folder);
    let zig_exe = format!("zig{}", std::env::consts::EXE_SUFFIX);
    let zig_bin = install_dir.join(&zig_exe);
    if zig_bin.is_file()
        && let Ok(ver) = zig_version_of(&zig_bin)
        && ver.starts_with("0.17.")
    {
        return Ok(zig_bin);
    }

    let stamp = unique_suffix();
    let stage = cache_root.join(format!(".zig-stage-{stamp}"));
    let res = (|| {
        fs::create_dir_all(&stage)
            .map_err(|e| format!("terminal build: mkdir zig stage failed ({e})"))?;
        // `.tar.xz` on macOS and Linux, `.zip` on Windows; `tar` (bsdtar on Windows) reads both.
        let archive = stage.join(dist.url.rsplit('/').next().unwrap_or("zig-archive"));
        let policy = FetchPolicy::for_zig(ZIG_ARCHIVE_MAX_BYTES);
        fetch_verified_archive("zig-0.17.0", &zig_sources(&dist), dist.sha256, &archive, &policy)?;
        let unpacked = stage.join("unpacked");
        fs::create_dir_all(&unpacked)
            .map_err(|e| format!("terminal build: mkdir zig unpacked failed ({e})"))?;
        extract_tar(&archive, &unpacked, true)?;
        let staged_zig = unpacked.join(&zig_exe);
        let ver = zig_version_of(&staged_zig)?;
        if !ver.starts_with("0.17.") {
            return Err(format!(
                "terminal build: downloaded Zig reported unexpected version `{ver}`"
            ));
        }
        // A rename can't replace a directory on Windows, so a stale install has to go first.
        if install_dir.exists() {
            fs::remove_dir_all(&install_dir).map_err(|e| {
                format!(
                    "terminal build: failed to remove the old Zig in `{}` ({e})",
                    install_dir.display()
                )
            })?;
        }
        fs::rename(&unpacked, &install_dir).map_err(|e| {
            format!(
                "terminal build: failed to install Zig into `{}` ({e})",
                install_dir.display()
            )
        })
    })();
    fs::remove_dir_all(&stage).ok();
    res?;
    Ok(zig_bin)
}

fn zig_version_of(bin: &Path) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.arg("version");
    let label = format!("`{} version`", bin.display());
    let out = run_command_with_timeout(&mut cmd, ZIG_VERSION_TIMEOUT, &label)?;
    if !out.status.success() {
        return Err(format!(
            "terminal build: `{} version` exited with {}",
            bin.display(),
            out.status
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn extract_tar(archive: &Path, dest: &Path, strip_first: bool) -> Result<(), String> {
    let mut cmd = Command::new(tar_program());
    cmd.arg("-xf").arg(archive).arg("-C").arg(dest);
    if strip_first {
        cmd.arg("--strip-components=1");
    }
    let label = format!("`tar` on `{}`", archive.display());
    let out = run_command_with_timeout(&mut cmd, TAR_EXTRACT_TIMEOUT, &label)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let line = stderr.lines().next().unwrap_or("tar extraction failed").trim();
        return Err(format!(
            "terminal build: tar extraction failed for `{}`: {line}",
            archive.display()
        ));
    }
    Ok(())
}

/// Windows ships bsdtar as `System32\tar.exe`, which reads `.zip` and takes drive-letter paths.
/// A GNU tar earlier on `PATH` (Git for Windows, MSYS2) reads neither, so prefer the system one.
fn tar_program() -> PathBuf {
    if cfg!(windows)
        && let Some(root) = std::env::var_os("SystemRoot").filter(|s| !s.is_empty())
    {
        let tar = PathBuf::from(root).join("System32").join("tar.exe");
        if tar.is_file() {
            return tar;
        }
    }
    PathBuf::from("tar")
}

/// Moves a privately owned extracted tree into `build_src`, falling back to `copy_source_tree`
/// on error (e.g. `EXDEV` or a transient Windows AV lock). Caller-owned trees are always copied.
fn stage_source_tree(source_dir: &Path, scratch: &Path, build_src: &Path, owned: bool) -> Result<(), String> {
    if owned {
        fs::create_dir_all(scratch)
            .map_err(|e| format!("terminal build: failed to create `{}` ({e})", scratch.display()))?;
        if build_src.exists() { fs::remove_dir_all(build_src).ok(); }
        if fs::rename(source_dir, build_src).is_ok() { return Ok(()); }
    }
    copy_source_tree(source_dir, build_src)
}

fn copy_source_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| {
        format!(
            "terminal build: failed to create `{}` ({e})",
            to.display()
        )
    })?;
    let entries = fs::read_dir(from).map_err(|e| {
        format!(
            "terminal build: failed to read `{}` ({e})",
            from.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("terminal build: dir entry error ({e})"))?;
        let name = entry.file_name();
        if matches!(
            name.to_str(),
            Some(".git" | ".zig-cache" | "zig-cache" | "zig-out" | "zig-pkg")
        ) {
            continue;
        }
        let src = entry.path();
        let dst = to.join(&name);
        let ft = entry
            .file_type()
            .map_err(|e| format!("terminal build: stat `{}` failed ({e})", src.display()))?;
        if ft.is_dir() {
            copy_source_tree(&src, &dst)?;
        } else if ft.is_file() {
            fs::copy(&src, &dst).map_err(|e| {
                format!(
                    "terminal build: copy `{}` -> `{}` failed ({e})",
                    src.display(),
                    dst.display()
                )
            })?;
        }
    }
    Ok(())
}

/// Zig optimize mode (`-Doptimize=...`) and lowercase cache-key suffix for `target`.
/// Browser builds optimize for code size (`ReleaseSmall`); native targets stay `ReleaseFast`.
fn zig_optimize(target: &str) -> (&'static str, &'static str) {
    if target.starts_with("wasm32") {
        ("ReleaseSmall", "releasesmall")
    } else {
        ("ReleaseFast", "releasefast")
    }
}

fn zig_target(target: &str) -> Result<&'static str, String> {
    match target {
        "aarch64-apple-darwin" => Ok("aarch64-macos"),
        "x86_64-apple-darwin" => Ok("x86_64-macos"),
        "x86_64-unknown-linux-gnu" => Ok("x86_64-linux-gnu.2.31"),
        "x86_64-unknown-linux-musl" => Ok("x86_64-linux-musl"),
        "aarch64-unknown-linux-gnu" => Ok("aarch64-linux-gnu.2.31"),
        "aarch64-unknown-linux-musl" => Ok("aarch64-linux-musl"),
        "loongarch64-unknown-linux-gnu" => Ok("loongarch64-linux-gnu.2.36"),
        "loongarch64-unknown-linux-musl" => Ok("loongarch64-linux-musl"),
        "x86_64-pc-windows-msvc" => Ok("x86_64-windows-msvc"),
        "aarch64-pc-windows-msvc" => Ok("aarch64-windows-msvc"),
        // The browser build: the engine as wasm objects, linked into the page's module.
        "wasm32-unknown-unknown" => Ok("wasm32-freestanding"),
        "aarch64-apple-ios" => Ok("aarch64-ios"),
        "aarch64-apple-ios-sim" => Ok("aarch64-ios-simulator"),
        other => Err(format!(
            "terminal build: unsupported target `{other}` for libghostty-vt; set GHOSTTY_VT_LIB"
        )),
    }
}

// Build script has no config::now() or injected clock; wall time disambiguates scratch paths across runs.
#[allow(clippy::disallowed_methods)]
fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{}-{nanos}", std::process::id())
}
