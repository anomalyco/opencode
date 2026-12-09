//! Downloads, verifies, unpacks, and atomically installs one `office-engine` release into
//! `<state>/office-engine/<version>/`.
//!
//! Acquires an inter-process lock file and delegates `.tar.zst` extraction to the shared `tar-zst`
//! crate under `Policy::strict_bundle` (8 MiB zstd window cap, strict ustar magic/checksum/octal,
//! entry count and total unpacked size caps, non-recursive `DirBuilder` + `create_new(true)`, and
//! portable component names with no symlinks or extended headers).

use std::fs::OpenOptions;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use super::installer::{
    ENGINE_BUNDLE_NAME, Fault, Installed, NO_DIRS, TRUST_MARKER, bin_in, err_write, installed,
    is_complete, is_reparse_or_symlink, remove_old, try_engines_root,
};
use super::source::{Release, marker};

const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 64;

static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn install(
    release: &Release,
    on_progress: impl FnMut(u64, Option<u64>),
    mut on_verifying: impl FnMut(),
) -> Result<Installed, Fault> {
    let root = try_engines_root().ok_or(Fault::Dirs(NO_DIRS))?;
    std::fs::create_dir_all(&root).map_err(|e| err_write(&e))?;

    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".install.lock"))
        .map_err(|e| err_write(&e))?;
    lock_file.try_lock().map_err(|_| Fault::Busy)?;

    // Re-check after acquiring lock: another window may have finished installing just before us.
    if let Some(existing) = installed()
        && existing.version == Some(release.version)
    {
        return Ok(existing);
    }

    let hash_prefix = &release.sha256[..16.min(release.sha256.len())];
    let partial = root.join(format!(".{}-{hash_prefix}.part", release.version));

    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = root.join(format!(".{}.staging-{}-{seq}", release.version, std::process::id()));
    std::fs::create_dir_all(&staging).map_err(|e| err_write(&e))?;

    let result = install_in(&root, &staging, &partial, release, on_progress, &mut on_verifying);
    if result.is_err() {
        std::fs::remove_dir_all(&staging).ok();
    }
    drop(lock_file);
    result
}

fn install_in(
    root: &Path,
    staging: &Path,
    partial: &Path,
    release: &Release,
    on_progress: impl FnMut(u64, Option<u64>),
    on_verifying: &mut dyn FnMut(),
) -> Result<Installed, Fault> {
    super::download::fetch_archive(release, partial, on_progress)?;
    on_verifying();

    let unpacked = staging.join("unpacked");
    std::fs::create_dir_all(&unpacked).map_err(|e| err_write(&e))?;
    let unpack_res = if cfg!(target_os = "macos") && release.url.to_ascii_lowercase().ends_with(".zip") {
        unpack_zip_macos(partial, &unpacked)
    } else {
        unpack_tar_zst(partial, &unpacked)
    };
    if let Err(err) = unpack_res {
        if matches!(err, Fault::Corrupt | Fault::Untrusted(_)) {
            std::fs::remove_file(partial).ok();
        }
        return Err(err);
    }

    let bundle = unpacked.join(ENGINE_BUNDLE_NAME);
    if !is_complete(&unpacked) {
        std::fs::remove_file(partial).ok();
        return Err(Fault::Corrupt);
    }
    if let Err(err) = super::trust::verify_bundle(&release.trust, &bundle) {
        std::fs::remove_file(partial).ok();
        return Err(err);
    }

    std::fs::write(unpacked.join(TRUST_MARKER), marker(&release.trust, &release.sha256)).map_err(|e| err_write(&e))?;

    let target = root.join(release.version.to_string());
    if is_reparse_or_symlink(&target) {
        return Err(Fault::Write("refusing to replace symlink/reparse point in office-engine directory".to_owned()));
    }
    if target.exists() {
        if is_complete(&target) && super::source::accepts_install(&target) {
            std::fs::remove_file(partial).ok();
            std::fs::remove_dir_all(staging).ok();
            remove_old(root, release.version);
            return Ok(Installed { version: Some(release.version), bin: bin_in(&target) });
        }
        std::fs::remove_dir_all(&target).ok();
    }
    std::fs::rename(&unpacked, &target).map_err(|e| err_write(&e))?;
    std::fs::remove_file(partial).ok();
    std::fs::remove_dir_all(staging).ok();
    remove_old(root, release.version);

    Ok(Installed { version: Some(release.version), bin: bin_in(&target) })
}

#[cfg(target_os = "macos")]
fn unpack_zip_macos(archive: &Path, dest: &Path) -> Result<(), Fault> {
    use std::process::{Command, Stdio};
    let ok = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(archive)
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return Err(Fault::Corrupt);
    }
    // Verify dest contains ONLY the expected top-level bundle directory, no links, safe names,
    // and bounded total file count and unpacked byte size.
    let top: Vec<_> = std::fs::read_dir(dest).map_err(|_| Fault::Corrupt)?.flatten().collect();
    if top.len() != 1 || top[0].file_name().to_str() != Some(ENGINE_BUNDLE_NAME) {
        return Err(Fault::Corrupt);
    }
    let root_path = top[0].path();
    if is_reparse_or_symlink(&root_path) || !root_path.is_dir() {
        return Err(Fault::Corrupt);
    }
    let mut stack = vec![root_path];
    let mut entries_seen = 0usize;
    let mut total_bytes = 0u64;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { return Err(Fault::Corrupt) };
        for entry in entries.flatten() {
            entries_seen += 1;
            if entries_seen > MAX_ENTRIES {
                return Err(Fault::Corrupt);
            }
            let name = entry.file_name();
            if !name.to_str().is_some_and(tar_zst::is_portable_component) {
                return Err(Fault::Corrupt);
            }
            let p = entry.path();
            if is_reparse_or_symlink(&p) {
                return Err(Fault::Corrupt);
            }
            let meta = std::fs::symlink_metadata(&p).map_err(|_| Fault::Corrupt)?;
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() {
                total_bytes = total_bytes.checked_add(meta.len()).ok_or(Fault::Corrupt)?;
                if total_bytes > MAX_UNPACKED_BYTES {
                    return Err(Fault::Corrupt);
                }
            } else {
                return Err(Fault::Corrupt);
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn unpack_zip_macos(_archive: &Path, _dest: &Path) -> Result<(), Fault> {
    Err(Fault::Corrupt)
}

fn unpack_tar_zst(archive: &Path, dest: &Path) -> Result<(), Fault> {
    let mut policy = tar_zst::Policy::strict_bundle(ENGINE_BUNDLE_NAME);
    policy.max_entries = MAX_ENTRIES;
    policy.max_entry_bytes = MAX_UNPACKED_BYTES;
    policy.max_total_bytes = MAX_UNPACKED_BYTES;
    tar_zst::unpack_file_with(archive, dest, policy, tar_zst::Hooks::default()).map_err(|err| match err {
        tar_zst::Error::Format(_) => Fault::Corrupt,
        tar_zst::Error::Write { source, .. } => err_write(&source),
        tar_zst::Error::Memory(_) => Fault::NoMemory,
    })
}
