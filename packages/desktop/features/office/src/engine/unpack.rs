//! Downloads, verifies, unpacks, and atomically installs one `office-engine` release into
//! `<state>/office-engine/<version>/`.
//!
//! Mirrors `crates/browser-pane/src/unpack.rs`: acquires an inter-process lock file, caps zstd
//! window memory (8 MiB), enforces ustar magic/checksum, entry count and total unpacked size caps,
//! uses non-recursive `DirBuilder` + `create_new(true)`, and rejects unsafe filenames or links.

use std::collections::HashSet;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::installer::{
    ENGINE_BUNDLE_NAME, Fault, Installed, NO_DIRS, TRUST_MARKER, bin_in, err_write, installed,
    is_complete, is_reparse_or_symlink, remove_old, try_engines_root,
};
use super::source::{Release, marker};

const MAX_WINDOW_LOG: u32 = 23;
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
            if !name.to_str().is_some_and(safe_name) {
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
    let file = File::open(archive).map_err(|e| err_write(&e))?;
    let mut dec = zstd::stream::read::Decoder::new(file).map_err(|_| Fault::NoMemory)?;
    dec.window_log_max(MAX_WINDOW_LOG).map_err(|_| Fault::Corrupt)?;
    if !std::fs::symlink_metadata(dest).map_err(|e| err_write(&e))?.is_dir() {
        return Err(Fault::Corrupt);
    }
    let mut made = HashSet::from([dest.to_owned()]);
    let mut header = [0u8; 512];
    let mut buf = Vec::new();
    buf.try_reserve_exact(256 * 1024).map_err(|_| Fault::NoMemory)?;
    buf.resize(256 * 1024, 0);

    let mut entries_seen = 0usize;
    let mut total_bytes = 0u64;
    loop {
        if !read_header(&mut dec, &mut header)? {
            break;
        }
        if header.iter().all(|&b| b == 0) {
            break;
        }
        entries_seen += 1;
        if entries_seen > MAX_ENTRIES {
            return Err(Fault::Corrupt);
        }
        let entry = parse_ustar(&header).ok_or(Fault::Corrupt)?;
        total_bytes = total_bytes.checked_add(entry.size).ok_or(Fault::Corrupt)?;
        if total_bytes > MAX_UNPACKED_BYTES {
            return Err(Fault::Corrupt);
        }
        let target = dest.join(&entry.path);
        match entry.kind {
            TarKind::Dir => make_dir(&target, &mut made)?,
            TarKind::File { mode } => {
                make_dir(target.parent().ok_or(Fault::Corrupt)?, &mut made)?;
                let mut options = OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                options.mode(0o644 | (mode & 0o111));
                #[cfg(not(unix))]
                let _ = mode;
                let mut out = options.open(&target).map_err(create_error)?;
                let mut rem = entry.size;
                while rem > 0 {
                    let want = rem.min(buf.len() as u64) as usize;
                    read_exact_zstd(&mut dec, &mut buf[..want])?;
                    out.write_all(&buf[..want]).map_err(|e| err_write(&e))?;
                    rem -= want as u64;
                }
                out.flush().map_err(|e| err_write(&e))?;
            }
        }
        let pad = (512 - (entry.size % 512)) % 512;
        if pad > 0 {
            read_exact_zstd(&mut dec, &mut buf[..pad as usize])?;
        }
    }
    Ok(())
}

fn make_dir(path: &Path, made: &mut HashSet<PathBuf>) -> Result<(), Fault> {
    if made.contains(path) {
        return Ok(());
    }
    make_dir(path.parent().ok_or(Fault::Corrupt)?, made)?;
    let mut dir = DirBuilder::new();
    #[cfg(unix)]
    dir.mode(0o755);
    dir.recursive(false).create(path).map_err(create_error)?;
    made.insert(path.to_owned());
    Ok(())
}

fn create_error(e: io::Error) -> Fault {
    if e.kind() == io::ErrorKind::AlreadyExists {
        Fault::Corrupt
    } else {
        err_write(&e)
    }
}

fn read_header(reader: &mut impl Read, buf: &mut [u8; 512]) -> Result<bool, Fault> {
    let mut filled = 0;
    while filled < 512 {
        match reader.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(Fault::Corrupt),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.to_string().contains("Allocation") => return Err(Fault::NoMemory),
            Err(_) => return Err(Fault::Corrupt),
        }
    }
    Ok(true)
}

fn read_exact_zstd(reader: &mut impl Read, buf: &mut [u8]) -> Result<(), Fault> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => return Err(Fault::Corrupt),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.to_string().contains("Allocation") => return Err(Fault::NoMemory),
            Err(_) => return Err(Fault::Corrupt),
        }
    }
    Ok(())
}

enum TarKind {
    File { mode: u32 },
    Dir,
}

struct TarEntry {
    path: PathBuf,
    size: u64,
    kind: TarKind,
}

fn parse_ustar(h: &[u8; 512]) -> Option<TarEntry> {
    let field = |range: std::ops::Range<usize>| {
        let f = &h[range];
        std::str::from_utf8(&f[..f.iter().position(|&b| b == 0).unwrap_or(f.len())]).ok()
    };
    let octal = |range| u64::from_str_radix(field(range)?.trim(), 8).ok();
    if &h[257..262] != b"ustar" {
        return None;
    }
    let sum: u64 = h.iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { 32 } else { u64::from(b) }).sum();
    if octal(148..156)? != sum {
        return None;
    }
    let size = octal(124..136)?;
    let kind = match h[156] {
        b'0' | 0 => TarKind::File { mode: u32::try_from(octal(100..108)?).ok()? },
        b'5' if size == 0 => TarKind::Dir,
        _ => return None,
    };
    let (prefix, name) = (field(345..500)?, field(0..100)?);
    let full = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
    let full = match kind {
        TarKind::Dir => full.strip_suffix('/').unwrap_or(&full),
        TarKind::File { .. } => full.as_str(),
    };
    let mut parts = full.split('/');
    if parts.next()? != ENGINE_BUNDLE_NAME || !parts.all(safe_name) {
        return None;
    }
    if matches!(kind, TarKind::File { .. }) && full == ENGINE_BUNDLE_NAME {
        return None;
    }
    Some(TarEntry { path: PathBuf::from(full), size, kind })
}

fn safe_name(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return false;
    }
    let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    !port.is_some_and(|n| matches!(n.as_bytes(), [b'0'..=b'9']) || matches!(n, "¹" | "²" | "³"))
}
