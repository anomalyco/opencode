use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| {
        format!(
            "terminal build: failed to open `{}` for SHA256 ({e})",
            path.display()
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            format!(
                "terminal build: failed reading `{}` for SHA256 ({e})",
                path.display()
            )
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        write!(&mut hex, "{b:02x}").ok();
    }
    Ok(hex)
}

/// Verifies the whole file at `path` against `expected_hex`, returning a single-line error on mismatch.
pub fn verify_file_sha256(
    label: &str,
    url: &str,
    expected_hex: &str,
    path: &Path,
) -> Result<(), String> {
    let actual = sha256_file(path)?;
    if actual.eq_ignore_ascii_case(expected_hex) {
        Ok(())
    } else {
        Err(format!(
            "terminal build: SHA256 mismatch for {label} ({url}): expected {expected_hex}, got {actual}"
        ))
    }
}

/// Validates an explicit `GHOSTTY_VT_LIB=/path/libghostty-vt.a` offline override.
pub fn resolve_lib_override(raw: &Path) -> Result<PathBuf, String> {
    let meta = fs::metadata(raw).map_err(|e| {
        format!(
            "terminal build: GHOSTTY_VT_LIB does not exist at `{}` ({e})",
            raw.display()
        )
    })?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(format!(
            "terminal build: GHOSTTY_VT_LIB at `{}` is not a non-empty archive file",
            raw.display()
        ));
    }
    if raw.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        fs::canonicalize(raw).map_err(|e| {
            format!(
                "terminal build: failed to resolve GHOSTTY_VT_LIB `{}` ({e})",
                raw.display()
            )
        })
    } else {
        Ok(raw.to_path_buf())
    }
}

pub fn archive_present(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// Exclusive cross-process/cross-thread lock on `<cache_root>/.build.lock` (`flock` on Unix,
/// `LockFileEx` on Windows). Both lock per open file, so two threads or processes opening the same
/// lock file serialize cleanly, and closing the file releases the lock.
pub struct CacheLock {
    file: File,
}

impl CacheLock {
    pub fn acquire(lock_path: &Path) -> Result<Self, String> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "terminal build: failed to create cache directory `{}` ({e})",
                    parent.display()
                )
            })?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)
            .map_err(|e| {
                format!(
                    "terminal build: failed to open lock file `{}` ({e})",
                    lock_path.display()
                )
            })?;
        file.lock().map_err(|e| {
            format!(
                "terminal build: failed to lock `{}` ({e})",
                lock_path.display()
            )
        })?;
        Ok(Self { file })
    }
}

impl Drop for CacheLock {
    fn drop(&mut self) {
        self.file.unlock().ok();
    }
}

/// Returns `archive_path` immediately on a warm cache hit without locking or downloading;
/// on a miss, acquires `<cache_root>/.build.lock`, re-checks `archive_path`, and calls `produce`
/// at most once to write `archive_path`.
pub fn ensure_cached_archive(
    cache_root: &Path,
    archive_path: &Path,
    produce: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    if archive_present(archive_path) {
        return Ok(archive_path.to_path_buf());
    }
    let _guard = CacheLock::acquire(&cache_root.join(".build.lock"))?;
    if archive_present(archive_path) {
        return Ok(archive_path.to_path_buf());
    }
    produce(archive_path)?;
    if !archive_present(archive_path) {
        return Err(format!(
            "terminal build: producer completed without writing `{}`",
            archive_path.display()
        ));
    }
    Ok(archive_path.to_path_buf())
}
