//! Shared CEF runtime cache under `browser-engine/cef/<cef_build>/`.
//!
//! Splitting the ~127–142 MB CEF runtime from the ~1.8–3.4 MB wrapper lets `ENGINE_REVISION`
//! bumps reuse the already-verified CEF install on disk:
//! - macOS: `Chromium Embedded Framework.framework` is cached under `cef/<cef_build>/` and
//!   APFS-cloned (`clonefile(2)`, instant copy-on-write, zero extra disk space; recursive-copy
//!   fallback on non-APFS volumes) into `OpenCode Browser Engine.app/Contents/Frameworks/`, after
//!   which the *joined* `OpenCode Browser Engine.app` is verified with `codesign --verify --deep
//!   --strict`. Keeping the framework inside `OpenCode Browser Engine.app` preserves Seatbelt V2
//!   `BUNDLE_PATH` containment, while verifying after the join ensures only wrappers sealed over
//!   the joined bundle are accepted (falling back to the combined archive otherwise).
//! - Windows & Linux: CEF files in `cef/<cef_build>/OpenCode Browser Engine/` are hard-linked into
//!   each version's `OpenCode Browser Engine/` folder (zero extra disk space, no symlinks or
//!   reparse points). On Windows, `opencode-browser-engine.exe`, `chrome_elf.dll`, and
//!   `opencode-browser-engine.dll` ship together in the wrapper so all three share the same daily
//!   leaf certificate thumbprint required by CEF's `CheckDllCodeSigning`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::installer::{self, is_reparse_or_symlink};

/// Subdirectory under `engines_root()` holding one folder per cached CEF runtime build.
pub(crate) const CEF_DIR_NAME: &str = "cef";

/// Top-level unpacked bundle directory inside `<root>/cef/<cef_build>/`.
#[cfg(target_os = "macos")]
pub(crate) const CEF_BUNDLE_NAME: &str = "Chromium Embedded Framework.framework";
#[cfg(not(target_os = "macos"))]
pub(crate) const CEF_BUNDLE_NAME: &str = installer::ENGINE_BUNDLE_NAME;

/// Never delete a cached CEF runtime modified within the last 24 hours, protecting concurrent
/// installs or active staging directories from another app instance.
const MIN_DELETE_AGE: Duration = Duration::from_secs(24 * 60 * 60);

static CEF_DISCARD_SEQ: AtomicU64 = AtomicU64::new(1);

/// Formats a CEF build tuple as `X.Y.Z`.
pub(crate) fn format_cef(cef: [u32; 3]) -> String {
    let [a, b, c] = cef;
    format!("{a}.{b}.{c}")
}

/// Parses a CEF build string (`X.Y.Z`).
pub(crate) fn parse_cef(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.trim().split('.').map(|p| p.parse::<u32>().ok());
    let cef = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(cef)
}

/// The folder holding all cached CEF runtime builds (`<engines_root>/cef`).
pub(crate) fn cef_root(engines_root: &Path) -> PathBuf {
    engines_root.join(CEF_DIR_NAME)
}

/// The folder for one CEF runtime build (`<engines_root>/cef/<X.Y.Z>`).
pub(crate) fn cef_dir(engines_root: &Path, cef: [u32; 3]) -> PathBuf {
    cef_root(engines_root).join(format_cef(cef))
}

/// True when `dir` is a non-link directory holding every platform binary and Chromium asset
/// required for a complete CEF runtime install.
pub(crate) fn is_complete(dir: &Path) -> bool {
    let bundle = dir.join(CEF_BUNDLE_NAME);
    if is_reparse_or_symlink(dir) || is_reparse_or_symlink(&bundle) || !bundle.is_dir() {
        return false;
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let required: &[&str] = &[
        "Chromium Embedded Framework",
        "Libraries/libcef_sandbox.dylib",
        "Resources/icudtl.dat",
        "Resources/resources.pak",
        "Resources/v8_context_snapshot.arm64.bin",
    ];
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    let required: &[&str] = &[
        "Chromium Embedded Framework",
        "Libraries/libcef_sandbox.dylib",
        "Resources/icudtl.dat",
        "Resources/resources.pak",
        "Resources/v8_context_snapshot.x86_64.bin",
    ];
    #[cfg(all(target_os = "macos", not(any(target_arch = "aarch64", target_arch = "x86_64"))))]
    let required: &[&str] = &[
        "Chromium Embedded Framework",
        "Libraries/libcef_sandbox.dylib",
        "Resources/icudtl.dat",
        "Resources/resources.pak",
    ];
    #[cfg(windows)]
    let required: &[&str] = &[
        "libcef.dll",
        "dxcompiler.dll",
        "icudtl.dat",
        "resources.pak",
        "v8_context_snapshot.bin",
    ];
    #[cfg(target_os = "linux")]
    let required: &[&str] = &[
        "libcef.so",
        "libvulkan.so.1",
        "icudtl.dat",
        "resources.pak",
        "v8_context_snapshot.bin",
    ];
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    let required: &[&str] = &[];

    required.iter().all(|rel| {
        let path = bundle.join(rel);
        !is_reparse_or_symlink(&path) && path.is_file()
    })
}

/// True when CEF `cef` is completely installed under `engines_root` and accepted by this build's
/// CEF trust rule.
pub(crate) fn is_installed(engines_root: &Path, cef: [u32; 3]) -> bool {
    let dir = cef_dir(engines_root, cef);
    is_complete(&dir) && crate::source::accepts_cef_install(&dir)
}

/// macOS: true when `app_bundle`'s sealed `Contents/_CodeSignature/CodeResources` plist records
/// `Frameworks/Chromium Embedded Framework.framework`. A wrapper signed *without* the framework
/// omits this entry, so cloning the framework into `Contents/Frameworks/` breaks its code
/// signature seal and causes Gatekeeper to reject the bundle as damaged.
#[cfg(target_os = "macos")]
pub(crate) fn seals_framework(app_bundle: &Path) -> bool {
    use std::io::Read;

    let contents = app_bundle.join("Contents");
    let code_sig = contents.join("_CodeSignature");
    let path = code_sig.join("CodeResources");
    if is_reparse_or_symlink(app_bundle)
        || is_reparse_or_symlink(&contents)
        || is_reparse_or_symlink(&code_sig)
        || is_reparse_or_symlink(&path)
    {
        return false;
    }
    let Ok(file) = std::fs::File::open(&path) else {
        return false;
    };
    let mut text = String::new();
    // `CodeResources` is ~5 KiB; cap the read at 256 KiB.
    if file.take(256 * 1024).read_to_string(&mut text).is_err() {
        return false;
    }
    text.contains("<key>Frameworks/Chromium Embedded Framework.framework</key>")
}

/// macOS: clones `<cef_dir>/Chromium Embedded Framework.framework` into
/// `<app_bundle_dest>/Contents/Frameworks/Chromium Embedded Framework.framework` using APFS
/// `clonefile(2)` (instant CoW, zero extra disk space), falling back to a safe recursive copy on
/// non-APFS volumes. Returns the cloned framework path.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn clone_into_bundle(cef_dir: &Path, app_bundle_dest: &Path) -> Result<PathBuf, installer::Fault> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn clonefile(src: *const libc::c_char, dst: *const libc::c_char, flags: u32) -> libc::c_int;
    }

    let src = cef_dir.join(CEF_BUNDLE_NAME);
    let frameworks = app_bundle_dest.join("Contents/Frameworks");
    let dst = frameworks.join(CEF_BUNDLE_NAME);
    if is_reparse_or_symlink(cef_dir)
        || is_reparse_or_symlink(&src)
        || !src.is_dir()
        || is_reparse_or_symlink(app_bundle_dest)
        || is_reparse_or_symlink(&frameworks)
        || !frameworks.is_dir()
        || std::fs::symlink_metadata(&dst).is_ok()
    {
        return Err(installer::Fault::Corrupt);
    }

    let c_src = CString::new(src.as_os_str().as_bytes()).map_err(|_| installer::Fault::Corrupt)?;
    let c_dst = CString::new(dst.as_os_str().as_bytes()).map_err(|_| installer::Fault::Corrupt)?;
    // SAFETY: `c_src` and `c_dst` are valid NUL-terminated paths; `clonefile` creates `dst`
    // atomically as a CoW clone of `src` on APFS or returns -1 on non-APFS volumes.
    if unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) } == 0 {
        return Ok(dst);
    }
    // Non-APFS fallback (HFS+, exFAT, network volumes): clean recursive copy rejecting escaping symlinks.
    std::fs::remove_dir_all(&dst).ok();
    copy_tree_safe(&src, &dst)?;
    Ok(dst)
}

#[cfg(target_os = "macos")]
fn copy_tree_safe(src_root: &Path, dst_root: &Path) -> Result<(), installer::Fault> {
    use std::os::unix::fs::PermissionsExt;

    const MAX_DEPTH: usize = 8;
    let canon_root = src_root.canonicalize().map_err(|e| installer::err_write(&e))?;
    let mut stack = vec![(src_root.to_path_buf(), dst_root.to_path_buf(), 0usize)];
    while let Some((src_dir, dst_dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(installer::Fault::Corrupt);
        }
        std::fs::create_dir(&dst_dir).map_err(|e| installer::err_write(&e))?;
        let entries = std::fs::read_dir(&src_dir).map_err(|e| installer::err_write(&e))?;
        for entry in entries {
            let entry = entry.map_err(|e| installer::err_write(&e))?;
            let src_path = entry.path();
            let dst_path = dst_dir.join(entry.file_name());
            let meta = std::fs::symlink_metadata(&src_path).map_err(|e| installer::err_write(&e))?;
            if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&src_path).map_err(|e| installer::err_write(&e))?;
                if target.is_absolute() {
                    return Err(installer::Fault::Corrupt);
                }
                let resolved = src_path.canonicalize().map_err(|_| installer::Fault::Corrupt)?;
                if !resolved.starts_with(&canon_root) {
                    return Err(installer::Fault::Corrupt);
                }
                std::os::unix::fs::symlink(&target, &dst_path).map_err(|e| installer::err_write(&e))?;
            } else if meta.is_dir() {
                stack.push((src_path, dst_path, depth + 1));
            } else if meta.is_file() {
                std::fs::copy(&src_path, &dst_path).map_err(|e| installer::err_write(&e))?;
                let mode = meta.permissions().mode() & 0o777;
                std::fs::set_permissions(&dst_path, std::fs::Permissions::from_mode(mode))
                    .map_err(|e| installer::err_write(&e))?;
            }
        }
    }
    Ok(())
}

/// Windows & Linux: hard-links (or copies if hard-linking is unsupported on the volume) every file
/// from `<cef_dir>/OpenCode Browser Engine/` into `bundle_dest`, skipping files already unpacked
/// from the wrapper archive. Never follows symlinks or Windows reparse points.
#[cfg(not(target_os = "macos"))]
pub(crate) fn link_into_bundle(cef_dir: &Path, bundle_dest: &Path) -> Result<(), installer::Fault> {
    const MAX_DEPTH: usize = 4;
    let src_root = cef_dir.join(CEF_BUNDLE_NAME);
    if is_reparse_or_symlink(cef_dir) || is_reparse_or_symlink(&src_root) || !src_root.is_dir() {
        return Err(installer::Fault::Corrupt);
    }
    let mut stack = vec![(src_root, bundle_dest.to_path_buf(), 0usize)];
    while let Some((src_dir, dst_dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(installer::Fault::Corrupt);
        }
        std::fs::create_dir_all(&dst_dir).map_err(|e| installer::err_write(&e))?;
        let entries = std::fs::read_dir(&src_dir).map_err(|e| installer::err_write(&e))?;
        for entry in entries {
            let entry = entry.map_err(|e| installer::err_write(&e))?;
            let src_path = entry.path();
            if is_reparse_or_symlink(&src_path) {
                return Err(installer::Fault::Corrupt);
            }
            let meta = std::fs::symlink_metadata(&src_path).map_err(|e| installer::err_write(&e))?;
            let dst_path = dst_dir.join(entry.file_name());
            if meta.is_dir() {
                stack.push((src_path, dst_path, depth + 1));
            } else if meta.is_file() {
                if std::fs::symlink_metadata(&dst_path).is_ok() {
                    continue;
                }
                if std::fs::hard_link(&src_path, &dst_path).is_err() {
                    std::fs::copy(&src_path, &dst_path).map_err(|e| installer::err_write(&e))?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = meta.permissions().mode() & 0o777;
                        std::fs::set_permissions(&dst_path, std::fs::Permissions::from_mode(mode))
                            .map_err(|e| installer::err_write(&e))?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Removes a damaged or incomplete CEF runtime folder safely without following links or junctions.
pub(crate) fn discard(engines_root: &Path, cef: [u32; 3]) {
    let root = cef_root(engines_root);
    let name = format_cef(cef);
    let dir = root.join(&name);
    let Ok(meta) = std::fs::symlink_metadata(&dir) else { return };
    if is_reparse_or_symlink(&dir) {
        return;
    }
    if !meta.is_dir() {
        std::fs::remove_file(&dir).ok();
        return;
    }
    let seq = CEF_DISCARD_SEQ.fetch_add(1, Ordering::Relaxed);
    let trash = root.join(format!(".{name}.old-{}-{seq}", std::process::id()));
    if std::fs::rename(&dir, &trash).is_ok() {
        std::fs::remove_dir_all(&trash).ok();
    }
}

/// Removes cached CEF runtime folders that no kept/in-flight engine version references, keeping
/// any CEF newer than `keep_cef` or modified within the last 24 hours, and sweeps dead staging
/// folders and stale partial downloads under `<engines_root>/cef`.
pub(crate) fn remove_unused(engines_root: &Path, keep_cef: [u32; 3], keep: &[[u32; 3]]) {
    let root = cef_root(engines_root);
    let Ok(entries) = std::fs::read_dir(&root) else { return };
    for entry in entries.flatten() {
        let Some(cef) = entry.file_name().to_str().and_then(parse_cef) else { continue };
        if cef > keep_cef || keep.contains(&cef) {
            continue;
        }
        let dir = entry.path();
        if is_reparse_or_symlink(&dir) {
            continue;
        }
        // Keep recently modified CEF caches (24h grace window) so a concurrent install in another
        // process never loses a freshly unpacked CEF folder before its wrapper finishes.
        let recent = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < MIN_DELETE_AGE));
        if recent {
            continue;
        }
        let seq = CEF_DISCARD_SEQ.fetch_add(1, Ordering::Relaxed);
        let trash = root.join(format!(".{}.old-{}-{seq}", format_cef(cef), std::process::id()));
        if std::fs::rename(&dir, &trash).is_ok() {
            std::fs::remove_dir_all(&trash).ok();
        }
    }
    sweep_unpacking(&root);
    sweep_partials(&root);
}

/// Removes dead `staging` and `old` folders under `cef_root` left by an exited process.
pub(crate) fn sweep_unpacking(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let pid = name.strip_prefix('.').and_then(|name| {
            let (ver, pid) = if let Some((ver, rest)) = name.split_once(".staging-") {
                let (pid, seq) = rest.split_once('-')?;
                seq.parse::<u64>().ok()?;
                (ver, pid)
            } else {
                let (ver, rest) = name.split_once(".old-")?;
                let pid = match rest.split_once('-') {
                    Some((pid, seq)) => {
                        seq.parse::<u64>().ok()?;
                        pid
                    }
                    None => rest,
                };
                (ver, pid)
            };
            parse_cef(ver)?;
            pid.parse::<u32>().ok()
        });
        if pid.is_some_and(|pid| pid != std::process::id() && !crate::background::pid_alive(pid)) {
            let path = entry.path();
            if !is_reparse_or_symlink(&path) {
                std::fs::remove_dir_all(path).ok();
            }
        }
    }
}

/// Removes stale partial CEF downloads (`.<X.Y.Z>-<16 hex>.part`) older than 24 hours.
pub(crate) fn sweep_partials(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let ours = name
            .to_str()
            .and_then(|name| name.strip_prefix('.')?.strip_suffix(".part")?.rsplit_once('-'))
            .is_some_and(|(ver, hash)| {
                parse_cef(ver).is_some() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
            });
        let path = entry.path();
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= MIN_DELETE_AGE));
        if !ours || !stale || is_reparse_or_symlink(&path) {
            continue;
        }
        let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(&path) else { continue };
        if file.try_lock().is_ok() {
            std::fs::remove_file(&path).ok();
        }
    }
}
