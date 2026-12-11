//! A read-only view of Official Desktop's `drafts.sqlite`, three ways, none of which writes to
//! Official's folder or makes a `-shm` in it:
//!
//! - **In place** ([`open_in_place`]), when nobody is writing the file: no `-wal` beside it (Desktop
//!   closed, its last connection checkpointed and removed it) and no rollback journal. SQLite
//!   opens it `immutable` (no lock, no `-shm`, no write) and reads only the pages the seed's rows
//!   are on, so a 120 MB file full of attachments costs what its few state rows cost. What was
//!   read counts only if the file is still as it was afterwards ([`Snapshot::held`]).
//! - **In memory** ([`super::image`]) otherwise (Desktop is running, or was killed: the WAL holds
//!   frames): the file's pages with the WAL's committed frames laid over them, read once into
//!   memory, nothing written to disk, and `PRAGMA integrity_check` run before a row is read.
//! - **A scratch copy** ([`open_copy`]) inside OUR profile directory when that fails: the whole
//!   file and its WAL copied, checked for mid-checkpoint DB/WAL skew, the WAL's frames recovered
//!   there by SQLite, and `PRAGMA integrity_check` run.

use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OpenFlags};

/// Size caps on Official Desktop files copied/read during first-run seed.
/// - In-place `immutable=1` reads only queried B-tree pages (never copies or loads full DB into RAM),
///   so heavy profiles with large attachment `blob` tables migrate cleanly up to 4 GiB.
/// - In-memory WAL overlay stays RAM-bounded at 128 MiB DB / 64 MiB WAL.
/// - Disk-backed scratch copy uses a 1 MiB streaming buffer and supports up to 1 GiB DB / 512 MiB WAL.
pub(super) const MAX_IN_PLACE_DB_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub(super) const MAX_IMAGE_DB_BYTES: u64 = 128 * 1024 * 1024;
pub(super) const MAX_IMAGE_WAL_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const MAX_SEED_DB_BYTES: u64 = 1024 * 1024 * 1024;
pub(super) const MAX_SEED_WAL_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const MAX_SETTINGS_JSON_BYTES: usize = 1024 * 1024; // Includes older 512 KiB SSH inventories.
pub(super) const MAX_WINDOW_STATE_BYTES: usize = 64 * 1024;

const COPY_DELAYS_MS: &[u64] = &[0, 50, 100, 150, 200, 250, 300, 400, 500];
const SEED_COPY_PREFIX: &str = ".seed-copy-";
/// Only sweep another process's `.seed-copy-*` once it is old enough that it cannot belong to a
/// simultaneous fresh launch racing in Stage A before the profile lease is held.
const STALE_COPY_AGE: Duration = Duration::from_secs(10 * 60);
static COPY_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Encode the filesystem bytes, leaving SQLite's URI authority empty. sqlite3ParseUri
/// removes the first two slashes after "file:"; the Windows VFS needs /C:/ or //host/share.
fn encode_uri_path(path: &Path) -> String {
    #[cfg(unix)]
    let (prefix, bytes) = {
        use std::os::unix::ffi::OsStrExt;
        let bytes = path.as_os_str().as_bytes();
        (if bytes.starts_with(b"/") { "file://" } else { "file:" }, bytes)
    };
    #[cfg(windows)]
    let normalized: Vec<u8> = path.as_os_str().as_encoded_bytes().iter()
        .map(|&b| if b == b'\\' { b'/' } else { b }).collect();
    #[cfg(windows)]
    let (prefix, bytes) = if normalized.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(b"//?/UNC/")) {
        ("file:////", &normalized[8..])
    } else {
        let path = normalized.strip_prefix(b"//?/").unwrap_or(&normalized);
        let prefix = if path.starts_with(b"//") { "file://" }
            else if path.get(1..3) == Some(b":/") { "file:///" }
            else { "file:" };
        (prefix, path)
    };
    let mut out = String::with_capacity(bytes.len() + 16);
    out.push_str(prefix);
    for &b in bytes {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'/' | b':' | b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// `"{verb}{path}: {e}"`: an I/O failure's message, outlined off the read and copy paths.
#[cold]
#[inline(never)]
fn path_err(verb: &str, path: &Path, e: &dyn std::fmt::Display) -> String {
    format!("{verb}{}: {e}", path.display())
}

/// Bounded plain shared read of a UTF-8 file (follows profile links to regular files, never reads past `max_bytes`).
pub(super) fn read_capped(path: &Path, max_bytes: usize) -> io::Result<Option<String>> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let invalid = |msg| io::Error::new(io::ErrorKind::InvalidData, msg);
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return Err(invalid(format!("{}: not a regular file within {max_bytes} B", path.display())));
    }
    let file = File::open(path)?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes as u64 + 1).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(invalid(format!("{}: grew past {max_bytes} B", path.display())));
    }
    String::from_utf8(buf).map(strip_bom).map(Some).map_err(|e| invalid(format!("invalid UTF-8: {e}")))
}

pub(super) fn strip_bom(mut text: String) -> String {
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    text
}

/// Bounded plain shared copy (`File::open` takes no exclusive lock and never writes to `src`'s dir).
/// Returns `Ok(false)` if `src` does not exist.
fn copy_file_capped(src: &Path, dst: &Path, max_bytes: u64) -> Result<bool, String> {
    let meta = match fs::metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(path_err("stat ", src, &e)),
    };
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", src.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!("{}: exceeds {} B cap ({} B)", src.display(), max_bytes, meta.len()));
    }
    let mut reader = File::open(src).map_err(|e| path_err("open ", src, &e))?.take(max_bytes + 1);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut writer = opts.open(dst).map_err(|e| path_err("create ", dst, &e))?;
    // 1 MiB a read: `io::copy` moves 8 KiB at a time here (a `Take` has no fast path), 16,000
    // reads and as many writes for a 128 MB database.
    let mut chunk = vec![0u8; 1 << 20];
    let mut copied: u64 = 0;
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(path_err("copy ", src, &e)),
        };
        writer.write_all(&chunk[..n]).map_err(|e| path_err("copy ", src, &e))?;
        copied += n as u64;
    }
    if copied > max_bytes {
        return Err(format!("{}: grew past {} B cap during copy", src.display(), max_bytes));
    }
    writer.flush().map_err(|e| path_err("flush ", dst, &e))?;
    Ok(true)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct DbWalStamp {
    pub(super) db_len: u64,
    db_change_counter: [u8; 4],
    pub(super) wal_len: u64,
    /// First 24 bytes of `-wal` (magic, format, page size, checkpoint seq, salt1, salt2).
    wal_header: Option<[u8; 24]>,
}

fn read_prefix<const N: usize>(path: &Path) -> Result<Option<(u64, [u8; N])>, String> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(path_err("stat ", path, &e)),
    };
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    let len = meta.len();
    let mut buf = [0u8; N];
    if len >= N as u64 {
        let mut f = File::open(path).map_err(|e| path_err("open ", path, &e))?;
        f.read_exact(&mut buf).map_err(|e| path_err("read header ", path, &e))?;
    }
    Ok(Some((len, buf)))
}

pub(super) fn read_stamp(src_db: &Path, src_wal: &Path) -> Result<DbWalStamp, String> {
    let Some((db_len, db_hdr)) = read_prefix::<28>(src_db)? else {
        return Err("drafts.sqlite vanished".into());
    };
    let db_change_counter = [db_hdr[24], db_hdr[25], db_hdr[26], db_hdr[27]];
    let (wal_len, wal_header) = match read_prefix::<24>(src_wal)? {
        Some((len, hdr)) if len >= 24 => (len, Some(hdr)),
        Some((len, _)) => (len, None),
        None => (0, None),
    };
    Ok(DbWalStamp { db_len, db_change_counter, wal_len, wal_header })
}

/// True when no checkpoint or WAL reset/truncation happened between `before` and `after`.
/// Normal concurrent WAL appends keep `db_len`, `db_change_counter`, and WAL header salts identical
/// while `wal_len` stays the same or grows (SQLite validates each copied frame's salt + checksum).
fn stamp_consistent(before: &DbWalStamp, after: &DbWalStamp) -> bool {
    before.db_len == after.db_len
        && before.db_change_counter == after.db_change_counter
        && before.wal_header == after.wal_header
        && after.wal_len >= before.wal_len
}

/// Sweeps leftover `.seed-copy-*` directories from dead launches, skipping both our own PID
/// and recently modified directories that may belong to a concurrent fresh launch.
fn sweep_stale_copies(scratch_parent: &Path) {
    let Ok(entries) = fs::read_dir(scratch_parent) else { return };
    let own_prefix = format!("{SEED_COPY_PREFIX}{}-", std::process::id());
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(SEED_COPY_PREFIX) || name.starts_with(&own_prefix) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let is_stale = meta
            .modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= STALE_COPY_AGE);
        if is_stale {
            drop(fs::remove_dir_all(&path));
        }
    }
}

/// What a database nobody is writing looks like from outside: its length, when it was last
/// written and its header (the change counter, the page count, the schema cookie), with no WAL
/// and no rollback journal beside it. Any write by Desktop starts by making one of those two
/// files, and ends by changing the database's own, so two equal looks with nothing beside the
/// file mean nothing was written between them.
#[derive(PartialEq, Eq)]
struct Quiet {
    len: u64,
    modified: Option<SystemTime>,
    header: [u8; 100],
}

/// `db` as nobody writing it leaves it; none when a non-empty WAL or rollback journal is beside
/// it, or it isn't a plain file of at most `MAX_IN_PLACE_DB_BYTES`.
/// A 0-byte `-wal` has no WAL header or frames (fully checkpointed), so main `db` holds the full
/// committed state; any concurrent write appends frames (`len > 0`) which `held()` detects.
fn quiet(db: &Path) -> Option<Quiet> {
    if nonempty_sidecar(db, "-wal").ok()? || nonempty_sidecar(db, "-journal").ok()? {
        return None;
    }
    let meta = fs::metadata(db).ok()?;
    if !meta.is_file() || meta.len() > MAX_IN_PLACE_DB_BYTES {
        return None;
    }
    let (len, header) = read_prefix::<100>(db).ok()??;
    (len == meta.len() && &header[..16] == b"SQLite format 3\0").then(|| Quiet { len, modified: meta.modified().ok(), header })
}

/// How a [`Snapshot`] reads Official Desktop's database.
enum Source {
    /// A verified private copy inside OUR profile directory, removed on drop.
    Copy { dir: PathBuf },
    /// The file itself, opened `immutable`: what it looked like when it was opened.
    InPlace { db: PathBuf, opened: Quiet },
    /// The file with its WAL applied, in memory ([`super::image`]).
    Image,
    /// Pre-SQLite or minimal profile holding legacy `*.dat`, `opencode.settings`, or `window-state-*.json`.
    LegacyOnly,
}

/// Official Desktop's `drafts.sqlite` (or legacy-only folder), read-only: the file in place,
/// its image in memory, a private verified copy, or no SQLite database for pre-SQLite installs.
/// Dropping closes the SQLite connection first, then deletes a copy's scratch folder.
pub(super) struct Snapshot {
    source: Source,
    conn: Option<Connection>,
}

impl Snapshot {
    pub(super) fn conn_opt(&self) -> Option<&Connection> {
        self.conn.as_ref()
    }

    pub(super) fn has_table(&self, name: &str) -> rusqlite::Result<bool> {
        let Some(conn) = &self.conn else { return Ok(false) };
        conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)", [name], |r| r.get(0))
    }

    /// Whether what was read is what the database held all along: always for a copy, image, or
    /// legacy-only read; for the file in place, when it is still as it was when it was opened.
    /// Ask after the last read; what a snapshot that didn't hold gave is thrown away.
    pub(super) fn held(&self) -> bool {
        match &self.source {
            Source::Copy { .. } | Source::Image | Source::LegacyOnly => true,
            Source::InPlace { db, opened } => quiet(db).as_ref() == Some(opened),
        }
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        self.conn.take();
        if let Source::Copy { dir } = &self.source {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// SQLite's Unix VFS locates sidecars beside the resolved database, including when
/// only the database itself (rather than the whole profile directory) is a symlink.
fn source_db(official_dir: &Path) -> io::Result<PathBuf> {
    let path = official_dir.join("drafts.sqlite");
    #[cfg(unix)]
    { fs::canonicalize(path) }
    #[cfg(not(unix))]
    { Ok(path) }
}

/// Opens `official_dir/drafts.sqlite` where it is, when nobody is writing it ([`quiet`]): read-only
/// and `immutable`, so SQLite takes no lock, makes no `-shm` and reads only the pages asked for.
/// None when it can't be read this way (a WAL beside it, not a database): [`open_snapshot`] then.
pub(super) fn open_in_place(official_dir: &Path) -> Option<Snapshot> {
    let db = source_db(official_dir).ok()?;
    let opened = quiet(&db)?;
    let uri = format!("{}?mode=ro&immutable=1", encode_uri_path(&db));
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI;
    let conn = Connection::open_with_flags(&uri, flags).ok()?;
    // The schema reads: it is a database SQLite can open this way.
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).ok()?;
    Some(Snapshot { source: Source::InPlace { db, opened }, conn: Some(conn) })
}

pub(super) enum SnapshotErr {
    NotFound,
    Failed(Box<super::SeedFailure>),
}

impl SnapshotErr {
    fn retryable(msg: impl Into<String>) -> Self {
        Self::Failed(Box::new(super::SeedFailure::Transient(msg.into())))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<SnapshotErr>() <= 16);

pub(super) fn nonempty_sidecar(db: &Path, suffix: &str) -> Result<bool, String> {
    let path = sidecar(db, suffix);
    match fs::metadata(&path) {
        Ok(m) if m.is_file() => Ok(m.len() > 0),
        Ok(_) => Err(format!("{}: not a regular file", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(path_err("stat ", &path, &e)),
    }
}

/// Exclusively created: the directory is already private when its name becomes visible.
#[cfg(unix)]
pub(super) fn private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new().mode(0o700).create(path)
}

/// Exclusively created: fails if the directory already exists.
#[cfg(not(unix))]
pub(super) fn private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// `official_dir/drafts.sqlite` with whatever its WAL holds: the image in memory, or the scratch
/// copy when the image can't be built. Distinguishes true `NotFound` from stat errors, oversized
/// files, and active rollback journals so a preferred channel is never silently skipped.
pub(super) fn open_snapshot(official_dir: &Path, scratch_parent: &Path) -> Result<Snapshot, SnapshotErr> {
    let db = source_db(official_dir).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound { SnapshotErr::NotFound } else { SnapshotErr::retryable(e.to_string()) }
    })?;
    let meta = match fs::metadata(&db) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(SnapshotErr::NotFound),
        Err(e) => return Err(SnapshotErr::retryable(path_err("stat ", &db, &e))),
    };
    if !meta.is_file() {
        return Err(SnapshotErr::retryable(format!("{}: not a regular file", db.display())));
    }
    if meta.len() > MAX_SEED_DB_BYTES {
        return Err(SnapshotErr::retryable(format!(
            "{}: exceeds {} B copy cap ({} B) with active WAL",
            db.display(),
            MAX_SEED_DB_BYTES,
            meta.len()
        )));
    }
    if meta.len() >= 100
        && let Ok(conn) = super::image::open(&db)
    {
        return Ok(Snapshot { source: Source::Image, conn: Some(conn) });
    }
    open_copy(&db, scratch_parent)
}

/// Copies `official_dir/drafts.sqlite` (+ `-wal` if present; never `-shm`, which SQLite rebuilds
/// via `walIndexRecover` and which Windows locks on bytes 120..128) into a private directory under
/// `scratch_parent` (inside OUR profile), checks DB change counter + WAL salts across the copy to
/// detect mid-checkpoint skew, rejects active rollback journals, recovers the copied WAL, and
/// verifies `PRAGMA integrity_check(1) == "ok"`.
fn open_copy(src_db: &Path, scratch_parent: &Path) -> Result<Snapshot, SnapshotErr> {
    fs::create_dir_all(scratch_parent).map_err(|e| SnapshotErr::retryable(format!("scratch parent: {e}")))?;

    let src_wal = sidecar(src_db, "-wal");
    let mut last_err = super::SeedFailure::Transient("snapshot unavailable".into());
    for &delay in COPY_DELAYS_MS {
        if delay != 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        match nonempty_sidecar(src_db, "-journal") {
            Ok(false) => {}
            Ok(true) => {
                last_err = super::SeedFailure::Transient("active non-empty rollback journal".into());
                continue;
            }
            Err(why) => {
                last_err = super::SeedFailure::Transient(why);
                continue;
            }
        }
        let before = match read_stamp(src_db, &src_wal) {
            Ok(stamp) if stamp.db_len < 100 => {
                // Retry across COPY_DELAYS_MS for a torn DB still being created; if still
                // truncated when retries exhaust, surface Invalid so attempts stay bounded.
                last_err = super::SeedFailure::Invalid("drafts.sqlite is truncated or empty".into());
                continue;
            }
            Ok(stamp) => stamp,
            Err(why) => {
                last_err = super::SeedFailure::Transient(why);
                continue;
            }
        };
        let seq = COPY_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = scratch_parent.join(format!("{SEED_COPY_PREFIX}{}-{seq}", std::process::id()));
        if let Err(e) = private_dir(&dir) {
            last_err = super::SeedFailure::Transient(format!("create scratch dir: {e}"));
            continue;
        }
        let dst_db = dir.join("drafts.sqlite");
        let dst_wal = dir.join("drafts.sqlite-wal");

        let copied = (|| -> Result<(), String> {
            if !copy_file_capped(src_db, &dst_db, MAX_SEED_DB_BYTES)? {
                return Err("drafts.sqlite vanished".into());
            }
            let _ = copy_file_capped(&src_wal, &dst_wal, MAX_SEED_WAL_BYTES)?;
            if nonempty_sidecar(src_db, "-journal")? {
                return Err("rollback journal appeared during copy".into());
            }
            let after = read_stamp(src_db, &src_wal)?;
            if !stamp_consistent(&before, &after) {
                return Err("drafts.sqlite or WAL checkpointed mid-copy".into());
            }
            Ok(())
        })();
        if let Err(e) = copied {
            let _ = fs::remove_dir_all(&dir);
            last_err = super::SeedFailure::Transient(e);
            continue;
        }

        let uri = format!("{}?mode=rw", encode_uri_path(&dst_db));
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI;
        match Connection::open_with_flags(&uri, flags) {
            Ok(conn) => {
                conn.busy_timeout(Duration::from_millis(250)).ok();
                let check: Result<String, _> = conn.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0));
                match check {
                    Ok(ref s) if s.eq_ignore_ascii_case("ok") => {
                        return Ok(Snapshot { source: Source::Copy { dir }, conn: Some(conn) });
                    }
                    Ok(other) => {
                        drop(conn);
                        let _ = fs::remove_dir_all(&dir);
                        last_err = super::SeedFailure::Invalid(format!("integrity_check failed: {other}"));
                    }
                    Err(e) => {
                        drop(conn);
                        let _ = fs::remove_dir_all(&dir);
                        last_err = super::SeedFailure::sqlite(e);
                    }
                }
            }
            Err(e) => {
                let _ = fs::remove_dir_all(&dir);
                last_err = super::SeedFailure::sqlite(e);
            }
        }
        if matches!(last_err, super::SeedFailure::Invalid(_)) { break; }
    }
    Err(SnapshotErr::Failed(Box::new(last_err)))
}

pub(super) enum PickResult {
    None,
    Picked(PathBuf, Snapshot),
    Failed(super::SeedFailure),
}

enum DirProbe {
    Absent,
    HasDb,
    LegacyOnly,
    Error(String),
}

/// True when `name` matches Electron's per-window state filename (`/^window-state-.+\.json$/`,
/// `packages/desktop/src/main/storage/install-state.ts:8`).
fn is_window_state_name(name: &str) -> bool {
    name.starts_with("window-state-")
        && name.ends_with(".json")
        && name.len() > "window-state-.json".len()
}

/// Quick check whether `dir` contains at least one `window-state-*.json` file
/// (`packages/desktop/src/main/storage/install-state.ts:8`).
pub(super) fn has_window_state_files(dir: &Path) -> Result<bool, String> {
    let entries = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => {
            return Ok(false);
        }
        Err(e) => return Err(path_err("read_dir ", dir, &e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else { continue };
        if !is_window_state_name(name) {
            continue;
        }
        match fs::metadata(entry.path()) {
            Ok(meta) if meta.is_file() => return Ok(true),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(path_err("stat ", &entry.path(), &e)),
        }
    }
    Ok(false)
}

fn probe_dir(dir: &Path) -> DirProbe {
    let db = dir.join("drafts.sqlite");
    match fs::metadata(&db) {
        Ok(_) => return DirProbe::HasDb,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return DirProbe::Error(path_err("stat ", &db, &e)),
    }
    match super::legacy::has_legacy_dat_files(dir) {
        Ok(true) => return DirProbe::LegacyOnly,
        Ok(false) => {}
        Err(e) => return DirProbe::Error(e),
    }
    let settings = dir.join("opencode.settings");
    match fs::metadata(&settings) {
        Ok(m) if m.is_file() => return DirProbe::LegacyOnly,
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return DirProbe::Error(path_err("stat ", &settings, &e)),
    }
    match has_window_state_files(dir) {
        Ok(true) => DirProbe::LegacyOnly,
        Ok(false) => DirProbe::Absent,
        Err(e) => DirProbe::Error(e),
    }
}

/// Picks the **first** Official Desktop `userData` folder in `dirs` (deterministic channel
/// priority order supplied by `dirs::official()`) that contains a Desktop profile (`drafts.sqlite`,
/// legacy `*.dat` files, `opencode.settings`, or `window-state-*.json`).
///
/// **Strict channel isolation:** if the preferred channel's directory exists with a locked,
/// corrupt, oversized, or stat-failing `drafts.sqlite`, returns `PickResult::Failed` so the
/// next launch retries THAT channel instead of silently settling from a lower-priority channel.
pub(super) fn pick_dir(dirs: &[PathBuf], scratch_parent: &Path, in_place: bool) -> PickResult {
    sweep_stale_copies(scratch_parent);
    for dir in dirs {
        match probe_dir(dir) {
            DirProbe::Absent => continue,
            DirProbe::Error(why) => return PickResult::Failed(super::SeedFailure::Transient(why)),
            DirProbe::LegacyOnly => {
                return PickResult::Picked(dir.clone(), Snapshot { source: Source::LegacyOnly, conn: None });
            }
            DirProbe::HasDb => {
                let snap = match in_place
                    .then(|| open_in_place(dir))
                    .flatten()
                    .map_or_else(|| open_snapshot(dir, scratch_parent), Ok)
                {
                    Ok(s) => s,
                    Err(SnapshotErr::NotFound) => return PickResult::Failed(super::SeedFailure::Transient("drafts.sqlite vanished".into())),
                    Err(SnapshotErr::Failed(why)) => return PickResult::Failed(*why),
                };
                match snap.has_table("state").and_then(|state| if state { Ok(true) } else { snap.has_table("document") }) {
                    Ok(true) => return PickResult::Picked(dir.clone(), snap),
                    Err(_) if !snap.held() => return PickResult::Failed(super::SeedFailure::Transient("drafts.sqlite changed during schema read".into())),
                    Err(e) => return PickResult::Failed(super::SeedFailure::sqlite(e)),
                    Ok(false) => {}
                }
                if !snap.held() {
                    return PickResult::Failed(super::SeedFailure::Transient("drafts.sqlite changed during schema read".into()));
                }
                match super::legacy::has_legacy_dat_files(dir) {
                    Ok(true) => return PickResult::Picked(dir.clone(), Snapshot { source: Source::LegacyOnly, conn: None }),
                    Err(e) => return PickResult::Failed(super::SeedFailure::Transient(e)),
                    Ok(false) => {}
                }
                return PickResult::Failed(super::SeedFailure::Invalid(format!("{}: drafts.sqlite has no state or document table", dir.display())));
            }
        }
    }
    PickResult::None
}
