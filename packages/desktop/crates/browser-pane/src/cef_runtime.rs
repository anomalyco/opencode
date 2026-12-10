//! Shared CEF runtime cache under `browser-engine/cef/<cef_build>/`.
//!
//! Splitting the ~127–142 MB CEF runtime from the ~1.8–3.4 MB wrapper lets `ENGINE_REVISION`
//! bumps reuse the already-verified CEF install on disk:
//! - macOS: `Chromium Embedded Framework.framework` is cached under `cef/<cef_build>/` and
//!   APFS-cloned (`clonefile(2)`, instant CoW; recursive-copy fallback on non-APFS volumes) into
//!   `OpenCode Browser Engine.app/Contents/Frameworks/`, then verified as a joined bundle.
//! - Windows & Linux: CEF files in `cef/<cef_build>/OpenCode Browser Engine/` are hard-linked into
//!   each version's `OpenCode Browser Engine/` folder (zero extra disk space, no reparse points).

use std::path::{Path, PathBuf};
use std::time::Duration;

use net_trust::sidecar::{
    discard_dir_to_trash, move_dir_to_trash, sweep_dead_staging_dirs, sweep_stale_part_files,
};
pub(crate) use net_trust::sidecar::parse_three_part_version as parse_cef;

use crate::installer;

/// Subdirectory under `engines_root()` holding one folder per cached CEF runtime build.
pub(crate) const CEF_DIR_NAME: &str = "cef";

/// Top-level unpacked bundle directory inside `<root>/cef/<cef_build>/`.
pub(crate) const CEF_BUNDLE_NAME: &str = if cfg!(target_os = "macos") {
    "Chromium Embedded Framework.framework"
} else {
    installer::ENGINE_BUNDLE_NAME
};

/// Never delete a cached CEF runtime modified within the last 24 hours, protecting concurrent
/// installs or active staging directories from another app instance.
const MIN_DELETE_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Formats a CEF build tuple as `X.Y.Z`.
pub(crate) fn format_cef(cef: [u32; 3]) -> String {
    let [a, b, c] = cef;
    format!("{a}.{b}.{c}")
}

/// The folder holding all cached CEF runtime builds (`<engines_root>/cef`).
pub(crate) fn cef_root(engines_root: &Path) -> PathBuf {
    engines_root.join(CEF_DIR_NAME)
}

/// The folder for one CEF runtime build (`<engines_root>/cef/<X.Y.Z>`).
pub(crate) fn cef_dir(engines_root: &Path, cef: [u32; 3]) -> PathBuf {
    cef_root(engines_root).join(format_cef(cef))
}

fn meta_is_reparse_or_symlink(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        meta.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    false
}

fn is_plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !meta_is_reparse_or_symlink(&m))
}

fn is_plain_file_single(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !meta_is_reparse_or_symlink(&m))
}

/// True when `dir` is a non-link directory holding every platform binary and Chromium asset
/// required for a complete CEF runtime install.
pub(crate) fn is_complete(dir: &Path) -> bool {
    let bundle = dir.join(CEF_BUNDLE_NAME);
    if !is_plain_dir(dir) || !is_plain_dir(&bundle) {
        return false;
    }
    #[cfg(target_os = "macos")]
    let required: &[&str] = &[
        "Chromium Embedded Framework",
        "Libraries/libcef_sandbox.dylib",
        "Resources/icudtl.dat",
        "Resources/resources.pak",
        #[cfg(target_arch = "aarch64")]
        "Resources/v8_context_snapshot.arm64.bin",
        #[cfg(target_arch = "x86_64")]
        "Resources/v8_context_snapshot.x86_64.bin",
    ];
    #[cfg(windows)]
    let required: &[&str] = &["libcef.dll", "dxcompiler.dll", "icudtl.dat", "resources.pak", "v8_context_snapshot.bin"];
    #[cfg(target_os = "linux")]
    let required: &[&str] = &["libcef.so", "libvulkan.so.1", "icudtl.dat", "resources.pak", "v8_context_snapshot.bin"];
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    let required: &[&str] = &[];

    required.iter().all(|rel| is_plain_file_single(&bundle.join(rel)))
}

/// True when CEF `cef` is completely installed under `engines_root` and accepted by this build's
/// CEF trust rule.
pub(crate) fn is_installed(engines_root: &Path, cef: [u32; 3]) -> bool {
    let dir = cef_dir(engines_root, cef);
    is_complete(&dir) && crate::source::accepts_cef_install(&dir)
}

/// macOS: true when `app_bundle`'s sealed `Contents/_CodeSignature/CodeResources` plist records
/// `Frameworks/Chromium Embedded Framework.framework`.
#[cfg(target_os = "macos")]
pub(crate) fn seals_framework(app_bundle: &Path) -> bool {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let contents = app_bundle.join("Contents");
    let code_sig = contents.join("_CodeSignature");
    let path = code_sig.join("CodeResources");
    if !is_plain_dir(app_bundle) || !is_plain_dir(&contents) || !is_plain_dir(&code_sig) {
        return false;
    }
    let Ok(file) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&path) else {
        return false;
    };
    let mut text = String::new();
    // `CodeResources` is ~5 KiB; cap the read at 256 KiB.
    file.take(256 * 1024).read_to_string(&mut text).is_ok()
        && text.contains("<key>Frameworks/Chromium Embedded Framework.framework</key>")
}

/// macOS: clones `<cef_dir>/Chromium Embedded Framework.framework` into
/// `<app_bundle_dest>/Contents/Frameworks/Chromium Embedded Framework.framework` via APFS
/// `clonefile(2)`, falling back to a safe recursive copy on non-APFS volumes.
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
    if !is_plain_dir(cef_dir)
        || !is_plain_dir(&src)
        || !is_plain_dir(app_bundle_dest)
        || !is_plain_dir(&frameworks)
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
        for entry in std::fs::read_dir(&src_dir).map_err(|e| installer::err_write(&e))? {
            let entry = entry.map_err(|e| installer::err_write(&e))?;
            let src_path = entry.path();
            let dst_path = dst_dir.join(entry.file_name());
            let ft = entry.file_type().map_err(|e| installer::err_write(&e))?;
            if ft.is_symlink() {
                let target = std::fs::read_link(&src_path).map_err(|e| installer::err_write(&e))?;
                if target.is_absolute() || !src_path.canonicalize().map_err(|_| installer::Fault::Corrupt)?.starts_with(&canon_root) {
                    return Err(installer::Fault::Corrupt);
                }
                std::os::unix::fs::symlink(&target, &dst_path).map_err(|e| installer::err_write(&e))?;
            } else if ft.is_dir() {
                stack.push((src_path, dst_path, depth + 1));
            } else if ft.is_file() {
                let meta = entry.metadata().map_err(|e| installer::err_write(&e))?;
                std::fs::copy(&src_path, &dst_path).map_err(|e| installer::err_write(&e))?;
                let mode = meta.permissions().mode() & 0o777;
                std::fs::set_permissions(&dst_path, std::fs::Permissions::from_mode(mode))
                    .map_err(|e| installer::err_write(&e))?;
            }
        }
    }
    Ok(())
}

/// Windows & Linux: hard-links (or copies if unsupported) every file from `<cef_dir>/OpenCode Browser Engine/`
/// into `bundle_dest`, skipping files already unpacked from the wrapper archive.
#[cfg(not(target_os = "macos"))]
pub(crate) fn link_into_bundle(cef_dir: &Path, bundle_dest: &Path) -> Result<(), installer::Fault> {
    const MAX_DEPTH: usize = 4;
    let src_root = cef_dir.join(CEF_BUNDLE_NAME);
    if !is_plain_dir(cef_dir) || !is_plain_dir(&src_root) {
        return Err(installer::Fault::Corrupt);
    }
    let mut stack = vec![(src_root, bundle_dest.to_path_buf(), 0usize)];
    while let Some((src_dir, dst_dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(installer::Fault::Corrupt);
        }
        std::fs::create_dir_all(&dst_dir).map_err(|e| installer::err_write(&e))?;
        for entry in std::fs::read_dir(&src_dir).map_err(|e| installer::err_write(&e))? {
            let entry = entry.map_err(|e| installer::err_write(&e))?;
            #[cfg(windows)]
            let (is_dir, is_file) = {
                let meta = entry.metadata().map_err(|e| installer::err_write(&e))?;
                if meta_is_reparse_or_symlink(&meta) {
                    return Err(installer::Fault::Corrupt);
                }
                (meta.is_dir(), meta.is_file())
            };
            #[cfg(not(windows))]
            let (is_dir, is_file) = {
                let ft = entry.file_type().map_err(|e| installer::err_write(&e))?;
                if ft.is_symlink() {
                    return Err(installer::Fault::Corrupt);
                }
                (ft.is_dir(), ft.is_file())
            };
            let src_path = entry.path();
            let dst_path = dst_dir.join(entry.file_name());
            if is_dir {
                stack.push((src_path, dst_path, depth + 1));
            } else if is_file {
                match std::fs::hard_link(&src_path, &dst_path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(_) if std::fs::symlink_metadata(&dst_path).is_err() => {
                        std::fs::copy(&src_path, &dst_path).map_err(|e| installer::err_write(&e))?;
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let meta = entry.metadata().map_err(|e| installer::err_write(&e))?;
                            let mode = meta.permissions().mode() & 0o777;
                            std::fs::set_permissions(&dst_path, std::fs::Permissions::from_mode(mode))
                                .map_err(|e| installer::err_write(&e))?;
                        }
                    }
                    Err(_) => {}
                }
            }
        }
    }
    Ok(())
}

/// Removes a damaged or incomplete CEF runtime folder safely without following links or junctions.
pub(crate) fn discard(engines_root: &Path, cef: [u32; 3]) {
    discard_dir_to_trash(&cef_root(engines_root), &format_cef(cef));
}

/// Removes cached CEF runtime folders unreferenced by any kept/in-flight engine version (keeping
/// any CEF newer than `keep_cef` or modified within 24 hours), then sweeps dead staging/partials.
pub(crate) fn remove_unused(engines_root: &Path, keep_cef: [u32; 3], keep: &[[u32; 3]]) {
    let root = cef_root(engines_root);
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let Some(cef) = entry.file_name().to_str().and_then(parse_cef) else { continue };
            if cef > keep_cef || keep.contains(&cef) {
                continue;
            }
            let skip = entry.metadata().is_ok_and(|m| {
                meta_is_reparse_or_symlink(&m)
                    || m.modified().is_ok_and(|at| at.elapsed().is_ok_and(|age| age < MIN_DELETE_AGE))
            });
            if skip {
                continue;
            }
            move_dir_to_trash(&root, &entry.path(), &format_cef(cef));
        }
    }
    sweep_unpacking(&root);
    sweep_partials(&root);
}

/// Removes dead `staging` and `old` folders under `cef_root` left by an exited process.
pub(crate) fn sweep_unpacking(root: &Path) {
    sweep_dead_staging_dirs(root, |v| parse_cef(v).is_some(), crate::background::pid_alive);
}

/// Removes stale partial CEF downloads (`.<X.Y.Z>-<16 hex>.part`) older than 24 hours.
pub(crate) fn sweep_partials(root: &Path) {
    sweep_stale_part_files(root, MIN_DELETE_AGE, |v| parse_cef(v).is_some());
}
