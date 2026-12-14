//! Atomic sibling-file writes for saving raw tool output without the `tempfile` crate.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

struct UnlinkGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for UnlinkGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn create_sibling_temp(dir: &Path) -> io::Result<(UnlinkGuard, File)> {
    let pid = std::process::id();
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    for _ in 0..64 {
        let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".opencode-output-{pid}-{seq}.tmp"));
        match opts.open(&path) {
            Ok(file) => return Ok((UnlinkGuard { path, armed: true }, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to allocate unique sibling temp file",
    ))
}

fn write_and_sync(mut file: File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

/// Atomically writes `bytes` to `path` via an exclusive sibling temp file (`create_new`),
/// `sync_all`, handle close, and `std::fs::rename` (which replaces an existing target on Unix and
/// Windows). Removes the sibling temp file automatically on any failure or unwind.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let (mut guard, file) = create_sibling_temp(dir)?;
    // Close `file` before renaming (or error cleanup) so Windows never hits
    // `ERROR_SHARING_VIOLATION` on an open handle.
    write_and_sync(file, bytes)?;
    std::fs::rename(&guard.path, path)?;
    guard.armed = false;
    Ok(())
}
