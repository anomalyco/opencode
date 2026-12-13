//! Streaming `ocpatch-v1` bundle patch applier.
//!
//! Reads unchanged and base files directly from the running install directory (`base_dir`),
//! streams compressed delta/literal payloads through Zstd and `bipatch::Reader` in O(1) memory,
//! writes the reconstructed bundle into `out_dir` in two passes (directories and regular files
//! first via `create_new` or optional OS copy-on-write cloning, then symlinks), and verifies every
//! output file's exact byte length and SHA-256 digest.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::format::{self, Entry, PatchManifest};

const IO_BUF_BYTES: usize = 64 * 1024;
#[cfg(unix)]
const DIRTY_BLOCK_BYTES: usize = 16 * 1024;
const CACHE_PAGE_SIZE: usize = 8 * 1024;
const CACHE_SLOTS: usize = 256;

/// Optional OS-level copy-on-write file clone hook (for example `fclonefileat(2)` on APFS).
///
/// Given an open regular source file, a non-existent destination path whose parent directory
/// already exists, and normalized file permissions (`format::safe_file_mode`), returns:
/// - `Ok(Some(file))`: cloned and opened read-write at `dst`, with normalized mode and scrubbed
///   extended attributes.
/// - `Ok(None)`: copy-on-write cloning is unsupported on this volume; the applier latches cloning
///   off for the rest of the patch and falls back to buffered writes.
/// - `Err(err)`: a hard I/O error (`AlreadyExists`, disk full, etc.).
pub type CloneFileFn<'a> = &'a dyn Fn(&File, &Path, u32) -> io::Result<Option<File>>;

/// Optional callbacks for [`apply_patch_reader_with`].
#[derive(Default)]
pub struct ApplyHooks<'a> {
    pub on_progress: Option<&'a mut dyn FnMut(u64, u64)>,
    pub clone_file: Option<CloneFileFn<'a>>,
}

/// Reusable 2 MiB direct-mapped page cache shared across all `Entry::Patch` operations in a
/// single `apply_patch` run so client memory stays O(1) even when patching dozens of files.
struct PageCache {
    tags: [u64; CACHE_SLOTS],
    lens: [usize; CACHE_SLOTS],
    data: Vec<u8>,
}

impl PageCache {
    fn new() -> Self {
        Self { tags: [u64::MAX; CACHE_SLOTS], lens: [0; CACHE_SLOTS], data: vec![0u8; CACHE_SLOTS * CACHE_PAGE_SIZE] }
    }

    fn reset(&mut self) {
        self.tags.fill(u64::MAX);
        self.lens.fill(0);
    }
}

#[cfg(unix)]
fn read_at_exact_or_eof(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt as _;
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read_at(&mut buf[filled..], offset + filled as u64) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Seeking reader backed by [`PageCache`] for `bipatch::Reader`'s reads over the installed base
/// binary. On Unix it uses `pread(2)` (`FileExt::read_at`) so the base `File` needs no seek state.
struct PagedBaseReader<'a> {
    #[cfg(unix)]
    file: &'a File,
    #[cfg(not(unix))]
    file: File,
    len: u64,
    pos: u64,
    #[cfg(not(unix))]
    file_pos: u64,
    cache: &'a mut PageCache,
}

impl<'a> PagedBaseReader<'a> {
    #[cfg(unix)]
    fn new(file: &'a File, len: u64, cache: &'a mut PageCache) -> Self {
        cache.reset();
        Self { file, len, pos: 0, cache }
    }

    #[cfg(not(unix))]
    fn new(file: File, len: u64, cache: &'a mut PageCache) -> Self {
        cache.reset();
        Self { file, len, pos: 0, file_pos: 0, cache }
    }

    fn load_page(&mut self, page: u64) -> io::Result<usize> {
        let slot = (page as usize) & (CACHE_SLOTS - 1);
        if self.cache.tags[slot] == page {
            return Ok(slot);
        }
        let offset = page * CACHE_PAGE_SIZE as u64;
        let start = slot * CACHE_PAGE_SIZE;
        #[cfg(unix)]
        let filled = read_at_exact_or_eof(self.file, &mut self.cache.data[start..start + CACHE_PAGE_SIZE], offset)?;
        #[cfg(not(unix))]
        let filled = {
            if self.file_pos != offset {
                self.file.seek(SeekFrom::Start(offset))?;
                self.file_pos = offset;
            }
            let mut filled = 0usize;
            while filled < CACHE_PAGE_SIZE {
                match self.file.read(&mut self.cache.data[start + filled..start + CACHE_PAGE_SIZE]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            self.file_pos = offset + filled as u64;
            filled
        };
        self.cache.tags[slot] = page;
        self.cache.lens[slot] = filled;
        Ok(slot)
    }
}

impl Read for PagedBaseReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let remaining = self.len.saturating_sub(self.pos);
        let page = self.pos / CACHE_PAGE_SIZE as u64;
        let within = (self.pos % CACHE_PAGE_SIZE as u64) as usize;
        let slot = self.load_page(page)?;
        let avail = (self.cache.lens[slot].saturating_sub(within) as u64).min(remaining) as usize;
        if avail == 0 {
            return Ok(0);
        }
        let n = avail.min(buf.len());
        let start = slot * CACHE_PAGE_SIZE + within;
        buf[..n].copy_from_slice(&self.cache.data[start..start + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for PagedBaseReader<'_> {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let next = match style {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        let Some(pos) = next else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start of base file"));
        };
        self.pos = pos;
        Ok(pos)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ApplyStats {
    pub copied_files: usize,
    pub cloned_files: usize,
    pub patched_files: usize,
    pub replaced_files: usize,
    pub symlinks: usize,
    pub total_bytes: u64,
    pub cow_reused_bytes: u64,
    pub written_bytes: u64,
}

impl ApplyStats {
    fn add_bytes(&mut self, size: u64) -> Result<(), String> {
        self.total_bytes = self.total_bytes.checked_add(size).ok_or_else(overflow)?;
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn overflow() -> String {
    "total byte count overflow".to_owned()
}

/// An error message, outlined so each error edge in the entry writers keeps only a call.
#[cold]
#[inline(never)]
fn failed(args: fmt::Arguments<'_>) -> String {
    fmt::format(args)
}

pub fn inspect_patch(patch_path: &Path) -> Result<PatchManifest, String> {
    let file = File::open(patch_path).map_err(|e| format!("could not open patch {}: {e}", patch_path.display()))?;
    let mut reader = BufReader::with_capacity(IO_BUF_BYTES, file);
    format::read_header(&mut reader)
}

/// Counts the bytes written so far of the reconstructed bundle for [`apply_patch`]'s `progress`.
struct Tally<'p> {
    done: u64,
    total: u64,
    progress: Option<&'p mut dyn FnMut(u64, u64)>,
}

impl Tally<'_> {
    fn add(&mut self, n: u64) {
        self.done = self.done.saturating_add(n);
        if let Some(progress) = self.progress.as_deref_mut() {
            progress(self.done.min(self.total), self.total);
        }
    }
}

struct ApplyCtx<'a, 'h> {
    base_dir: &'a Path,
    out_dir: &'a Path,
    made_dirs: HashSet<PathBuf>,
    clone_file: Option<CloneFileFn<'h>>,
    can_clone: bool,
    buf: Vec<u8>,
    #[cfg(unix)]
    base_buf: Vec<u8>,
    page_cache: Option<PageCache>,
    tally: Tally<'h>,
}

/// Applies `patch_path` using `base_dir` as the installed base bundle and writes the
/// reconstructed target bundle into `out_dir`; `progress`, when given, hears the bundle's bytes
/// written so far and its total as each chunk lands.
///
/// Both `expected_from_sha256` and `expected_to_sha256` fail closed: when `Some(want)` is passed,
/// the patch manifest must carry a matching digest (a missing field is rejected).
pub fn apply_patch(
    base_dir: &Path,
    patch_path: &Path,
    out_dir: &Path,
    expected_from_sha256: Option<&str>,
    expected_to_sha256: Option<&str>,
    progress: Option<&mut dyn FnMut(u64, u64)>,
) -> Result<ApplyStats, String> {
    let patch_file = File::open(patch_path).map_err(|e| format!("could not open patch {}: {e}", patch_path.display()))?;
    apply_patch_reader_with(
        base_dir,
        patch_file,
        out_dir,
        expected_from_sha256,
        expected_to_sha256,
        ApplyHooks { on_progress: progress, clone_file: None },
    )
}

/// Streaming variant of [`apply_patch`] that reads the `ocpatch-v1` stream directly from any
/// [`Read`] source (such as a verified HTTP response body) and optionally uses copy-on-write
/// file cloning via [`ApplyHooks::clone_file`].
pub fn apply_patch_reader_with<R: Read>(
    base_dir: &Path,
    patch_reader: R,
    out_dir: &Path,
    expected_from_sha256: Option<&str>,
    expected_to_sha256: Option<&str>,
    hooks: ApplyHooks<'_>,
) -> Result<ApplyStats, String> {
    let mut patch_reader = BufReader::with_capacity(IO_BUF_BYTES, patch_reader);
    let manifest = format::read_header(&mut patch_reader)?;

    if let Some(want) = expected_from_sha256 {
        match manifest.from_sha256.as_deref() {
            Some(got) if got.eq_ignore_ascii_case(want) => {}
            Some(got) => return Err(failed(format_args!("patch base SHA-256 {got} does not match expected {want}"))),
            None => return Err(failed(format_args!("patch manifest missing required from_sha256 (expected {want})"))),
        }
    }
    if let Some(want) = expected_to_sha256 {
        match manifest.to_sha256.as_deref() {
            Some(got) if got.eq_ignore_ascii_case(want) => {}
            Some(got) => return Err(failed(format_args!("patch target SHA-256 {got} does not match expected {want}"))),
            None => return Err(failed(format_args!("patch manifest missing required to_sha256 (expected {want})"))),
        }
    }

    prepare_out_root(out_dir)?;
    let mut made_dirs = HashSet::from([out_dir.to_path_buf()]);
    for dir in &manifest.dirs {
        let dst = format::join_rel(out_dir, dir);
        make_dir(&dst, out_dir, &mut made_dirs)?;
    }

    let mut decoder = zstd::stream::read::Decoder::with_buffer(patch_reader)
        .map_err(|e| format!("could not initialize zstd decoder: {e}"))?
        .single_frame();
    decoder.window_log_max(format::MAX_WINDOW_LOG).map_err(|e| format!("could not cap zstd window: {e}"))?;

    let total = manifest.entries.iter().fold(0u64, |sum, entry| match entry {
        Entry::Copy { size, .. } | Entry::Patch { size, .. } | Entry::Replace { size, .. } => sum.saturating_add(*size),
        Entry::Symlink { .. } => sum,
    });
    let mut ctx = ApplyCtx {
        base_dir,
        out_dir,
        made_dirs,
        clone_file: hooks.clone_file,
        can_clone: hooks.clone_file.is_some(),
        buf: vec![0u8; IO_BUF_BYTES],
        #[cfg(unix)]
        base_buf: Vec::new(),
        page_cache: None,
        tally: Tally { done: 0, total, progress: hooks.on_progress },
    };
    let mut deferred_symlinks: Vec<(&str, &str)> = Vec::new();
    let mut stats = ApplyStats::default();

    // Pass 1: write all regular files (never through symlinks) in exact payload stream order.
    for entry in &manifest.entries {
        match entry {
            Entry::Copy { path, source, size, sha256, mode } => {
                let cloned = copy_entry(&mut ctx, path, source, *size, sha256, *mode)?;
                stats.copied_files += 1;
                if cloned {
                    stats.cloned_files += 1;
                    stats.cow_reused_bytes = stats.cow_reused_bytes.saturating_add(*size);
                } else {
                    stats.written_bytes = stats.written_bytes.saturating_add(*size);
                }
                stats.add_bytes(*size)?;
            }
            Entry::Patch { path, source, base_size, base_sha256, size, sha256, payload_size, mode } => {
                let outcome = patch_entry(&mut ctx, &mut decoder, path, source, *base_size, base_sha256, *size, sha256, *payload_size, *mode)?;
                stats.patched_files += 1;
                if outcome.cloned {
                    stats.cloned_files += 1;
                }
                stats.cow_reused_bytes = stats.cow_reused_bytes.saturating_add(outcome.cow_reused_bytes);
                stats.written_bytes = stats.written_bytes.saturating_add(outcome.written_bytes);
                stats.add_bytes(*size)?;
            }
            Entry::Replace { path, size, sha256, mode } => {
                replace_entry(&mut ctx, &mut decoder, path, *size, sha256, *mode)?;
                stats.replaced_files += 1;
                stats.written_bytes = stats.written_bytes.saturating_add(*size);
                stats.add_bytes(*size)?;
            }
            Entry::Symlink { path, target } => deferred_symlinks.push((path.as_str(), target.as_str())),
        }
    }

    let mut trailing = [0u8; 1];
    let extra_in_frame = decoder.read(&mut trailing).map_err(|e| format!("corrupt zstd payload trailer: {e}"))?;
    if extra_in_frame != 0 {
        return Err("unexpected trailing bytes inside zstd payload frame".into());
    }
    let mut raw_reader = decoder.finish();
    let extra_after_frame = raw_reader.read(&mut trailing).map_err(|e| format!("corrupt patch file trailer: {e}"))?;
    if extra_after_frame != 0 {
        return Err("unexpected trailing bytes after zstd payload frame".into());
    }

    // Pass 2: create symlinks only after every directory and regular file has been written.
    for (path, target) in deferred_symlinks {
        symlink_entry(ctx.out_dir, &mut ctx.made_dirs, path, target)?;
        stats.symlinks += 1;
    }

    Ok(stats)
}

fn prepare_out_root(out_dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(out_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(failed(format_args!("output root {} is not a real directory", out_dir.display())));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(out_dir).map_err(|err| format!("could not create output dir {}: {err}", out_dir.display()))
        }
        Err(e) => Err(failed(format_args!("could not inspect output dir {}: {e}", out_dir.display()))),
    }
}

/// Creates `path` and any missing parents under `root` one component at a time without recursion,
/// failing if any component collides with an existing file or symlink.
fn make_dir(path: &Path, root: &Path, made: &mut HashSet<PathBuf>) -> Result<(), String> {
    if made.contains(path) {
        return Ok(());
    }
    let Some(parent) = path.parent() else {
        return Err(failed(format_args!("directory {} has no parent", path.display())));
    };
    if !parent.starts_with(root) {
        return Err(failed(format_args!("directory {} escapes output root", path.display())));
    }
    make_dir(parent, root, made)?;
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o755);
    }
    builder.recursive(false).create(path).map_err(|e| format!("could not create dir {}: {e}", path.display()))?;
    made.insert(path.to_path_buf());
    Ok(())
}

fn open_base_regular_file(base_dir: &Path, source: &str) -> Result<(PathBuf, File, u64), String> {
    let src_path = format::join_rel(base_dir, source);
    let meta = fs::symlink_metadata(&src_path).map_err(|e| format!("base file {source} unavailable: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(failed(format_args!("base file {source} is not a regular file")));
    }
    let file = File::open(&src_path).map_err(|e| format!("could not open base file {source}: {e}"))?;
    Ok((src_path, file, meta.len()))
}

fn create_new_output_file(out_dir: &Path, made_dirs: &mut HashSet<PathBuf>, path: &str, mode: u32) -> Result<BufWriter<File>, String> {
    let dst = format::join_rel(out_dir, path);
    if let Some(parent) = dst.parent() {
        make_dir(parent, out_dir, made_dirs)?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(format::safe_file_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = mode;
    let file = opts.open(&dst).map_err(|e| format!("could not create {path}: {e}"))?;
    Ok(BufWriter::with_capacity(IO_BUF_BYTES, file))
}

fn stream_hash_only(reader: &mut impl Read, max_bytes: u64, path: &str, buf: &mut [u8]) -> Result<(u64, String), String> {
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    loop {
        let n = match reader.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_failed(path, "read", e)),
        };
        total = total.checked_add(n as u64).ok_or_else(|| format!("{path}: output size overflow"))?;
        if total > max_bytes {
            return Err(failed(format_args!("{path}: output exceeded expected {max_bytes} bytes")));
        }
        hasher.update(&buf[..n]);
    }
    Ok((total, format::hex_encode(&hasher.finalize())))
}

/// Copies or copy-on-write clones an unchanged base file; returns `Ok(true)` when cloned.
fn copy_entry(
    ctx: &mut ApplyCtx<'_, '_>,
    path: &str,
    source: &str,
    expected_size: u64,
    expected_sha256: &str,
    mode: u32,
) -> Result<bool, String> {
    let (_, mut file, actual_len) = open_base_regular_file(ctx.base_dir, source)?;
    if actual_len != expected_size {
        return Err(failed(format_args!("base file {source} size {actual_len} differs from expected {expected_size}")));
    }
    if ctx.can_clone && let Some(clone_fn) = ctx.clone_file {
        // Verify source integrity before creating `dst` so a bad base file leaves 0 bytes written.
        let (read_bytes, digest) = stream_hash_only(&mut file, expected_size, path, &mut ctx.buf)?;
        if read_bytes != expected_size {
            return Err(failed(format_args!("{path}: copied {read_bytes} bytes, expected {expected_size}")));
        }
        if digest != expected_sha256 {
            return Err(failed(format_args!("{path}: SHA-256 mismatch after copy from base")));
        }
        let dst = format::join_rel(ctx.out_dir, path);
        if let Some(parent) = dst.parent() {
            make_dir(parent, ctx.out_dir, &mut ctx.made_dirs)?;
        }
        match clone_fn(&file, &dst, format::safe_file_mode(mode)) {
            Ok(Some(_cloned)) => {
                ctx.tally.add(expected_size);
                return Ok(true);
            }
            Ok(None) => {
                ctx.can_clone = false;
                file.seek(SeekFrom::Start(0)).map_err(|e| io_failed(path, "rewind", e))?;
            }
            Err(e) => return Err(io_failed(path, "clone", e)),
        }
    }
    let mut reader = BufReader::with_capacity(IO_BUF_BYTES, file);
    let mut writer = create_new_output_file(ctx.out_dir, &mut ctx.made_dirs, path, mode)?;
    let (written, digest) = stream_hash_write(&mut reader, &mut writer, expected_size, path, &mut ctx.buf, &mut ctx.tally)?;
    if written != expected_size {
        return Err(failed(format_args!("{path}: copied {written} bytes, expected {expected_size}")));
    }
    if digest != expected_sha256 {
        return Err(failed(format_args!("{path}: SHA-256 mismatch after copy from base")));
    }
    Ok(false)
}

struct PatchOutcome {
    cloned: bool,
    cow_reused_bytes: u64,
    written_bytes: u64,
}

#[cfg(unix)]
fn read_full_window(reader: &mut impl Read, buf: &mut [u8], path: &str) -> Result<usize, String> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_failed(path, "read", e)),
        }
    }
    Ok(filled)
}

/// Streams reconstructed bytes from `patcher`, writing only 16 KiB sub-blocks that differ from
/// `old_file` onto the APFS-cloned `dst_file` via coalesced `pwrite` (`write_all_at`).
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn stream_hash_patch_cow(
    patcher: &mut impl Read,
    old_file: &File,
    actual_base_len: u64,
    dst_file: &File,
    max_bytes: u64,
    path: &str,
    out_buf: &mut [u8],
    base_buf: &mut Vec<u8>,
    tally: &mut Tally<'_>,
) -> Result<(u64, String, u64, u64), String> {
    use std::os::unix::fs::FileExt as _;

    if base_buf.len() < out_buf.len() {
        base_buf.resize(out_buf.len(), 0);
    }
    let mut hasher = Sha256::new();
    let mut chunk_offset = 0u64;
    let mut cow_reused = 0u64;
    let mut dirty_written = 0u64;

    loop {
        let filled = read_full_window(patcher, out_buf, path)?;
        if filled == 0 {
            break;
        }
        let next_offset = chunk_offset.checked_add(filled as u64).ok_or_else(|| format!("{path}: output size overflow"))?;
        if next_offset > max_bytes {
            return Err(failed(format_args!("{path}: output exceeded expected {max_bytes} bytes")));
        }
        hasher.update(&out_buf[..filled]);

        let overlap = actual_base_len.saturating_sub(chunk_offset).min(filled as u64) as usize;
        let base_avail = if overlap > 0 {
            read_at_exact_or_eof(old_file, &mut base_buf[..overlap], chunk_offset).map_err(|e| io_failed(path, "base read", e))?
        } else {
            0
        };

        let mut dirty_start: Option<usize> = None;
        let mut sub_start = 0usize;
        while sub_start < filled {
            let sub_end = (sub_start + DIRTY_BLOCK_BYTES).min(filled);
            let clean = sub_end <= base_avail && out_buf[sub_start..sub_end] == base_buf[sub_start..sub_end];
            if clean {
                if let Some(run_start) = dirty_start.take() {
                    dst_file
                        .write_all_at(&out_buf[run_start..sub_start], chunk_offset + run_start as u64)
                        .map_err(|e| io_failed(path, "write", e))?;
                    dirty_written += (sub_start - run_start) as u64;
                }
                cow_reused += (sub_end - sub_start) as u64;
            } else if dirty_start.is_none() {
                dirty_start = Some(sub_start);
            }
            sub_start = sub_end;
        }
        if let Some(run_start) = dirty_start {
            dst_file
                .write_all_at(&out_buf[run_start..filled], chunk_offset + run_start as u64)
                .map_err(|e| io_failed(path, "write", e))?;
            dirty_written += (filled - run_start) as u64;
        }

        chunk_offset = next_offset;
        tally.add(filled as u64);
    }

    Ok((chunk_offset, format::hex_encode(&hasher.finalize()), cow_reused, dirty_written))
}

#[allow(clippy::too_many_arguments)]
fn patch_entry(
    ctx: &mut ApplyCtx<'_, '_>,
    decoder: &mut impl Read,
    path: &str,
    source: &str,
    expected_base_size: u64,
    expected_base_sha256: &str,
    expected_size: u64,
    expected_sha256: &str,
    payload_size: u64,
    mode: u32,
) -> Result<PatchOutcome, String> {
    let (src_path, old_file, actual_base_len) = open_base_regular_file(ctx.base_dir, source)?;
    if actual_base_len != expected_base_size {
        return Err(failed(format_args!("base file {source} size {actual_base_len} differs from expected {expected_base_size}")));
    }

    #[cfg(unix)]
    let cloned_dst: Option<File> = if ctx.can_clone && let Some(clone_fn) = ctx.clone_file {
        let dst = format::join_rel(ctx.out_dir, path);
        if let Some(parent) = dst.parent() {
            make_dir(parent, ctx.out_dir, &mut ctx.made_dirs)?;
        }
        match clone_fn(&old_file, &dst, format::safe_file_mode(mode)) {
            Ok(Some(file)) => Some(file),
            Ok(None) => {
                ctx.can_clone = false;
                None
            }
            Err(e) => return Err(io_failed(path, "clone", e)),
        }
    } else {
        None
    };

    let cache = ctx.page_cache.get_or_insert_with(PageCache::new);
    #[cfg(unix)]
    let old_reader = PagedBaseReader::new(&old_file, actual_base_len, cache);
    #[cfg(not(unix))]
    let old_reader = PagedBaseReader::new(old_file, actual_base_len, cache);

    let mut limited = decoder.take(payload_size);
    let mut patcher = bipatch::Reader::new(&mut limited, old_reader)
        .map_err(|e| format!("{path}: invalid binary patch stream: {e}"))?;

    #[cfg(unix)]
    let (written, digest, outcome) = if let Some(dst_file) = cloned_dst.as_ref() {
        let (written, digest, cow_reused_bytes, written_bytes) = stream_hash_patch_cow(
            &mut patcher,
            &old_file,
            actual_base_len,
            dst_file,
            expected_size,
            path,
            &mut ctx.buf,
            &mut ctx.base_buf,
            &mut ctx.tally,
        )?;
        (written, digest, PatchOutcome { cloned: true, cow_reused_bytes, written_bytes })
    } else {
        let mut writer = create_new_output_file(ctx.out_dir, &mut ctx.made_dirs, path, mode)?;
        let (written, digest) = stream_hash_write(&mut patcher, &mut writer, expected_size, path, &mut ctx.buf, &mut ctx.tally)?;
        (written, digest, PatchOutcome { cloned: false, cow_reused_bytes: 0, written_bytes: written })
    };

    #[cfg(not(unix))]
    let (written, digest, outcome) = {
        let mut writer = create_new_output_file(ctx.out_dir, &mut ctx.made_dirs, path, mode)?;
        let (written, digest) = stream_hash_write(&mut patcher, &mut writer, expected_size, path, &mut ctx.buf, &mut ctx.tally)?;
        (written, digest, PatchOutcome { cloned: false, cow_reused_bytes: 0, written_bytes: written })
    };

    if limited.limit() != 0 {
        return Err(failed(format_args!("{path}: {} unread bytes left in patch payload", limited.limit())));
    }
    if written != expected_size {
        return Err(failed(format_args!("{path}: patched {written} bytes, expected {expected_size}")));
    }
    if digest != expected_sha256 {
        if let Ok((_, actual_base_sha)) = format::sha256_file(&src_path)
            && actual_base_sha != expected_base_sha256
        {
            return Err(failed(format_args!("{path}: installed base file {source} does not match expected SHA-256")));
        }
        return Err(failed(format_args!("{path}: SHA-256 mismatch after binary patch")));
    }
    #[cfg(unix)]
    if let Some(dst_file) = cloned_dst && expected_size < actual_base_len {
        dst_file.set_len(expected_size).map_err(|e| io_failed(path, "truncate", e))?;
    }
    Ok(outcome)
}

fn replace_entry(
    ctx: &mut ApplyCtx<'_, '_>,
    decoder: &mut impl Read,
    path: &str,
    expected_size: u64,
    expected_sha256: &str,
    mode: u32,
) -> Result<(), String> {
    let mut limited = decoder.take(expected_size);
    let mut writer = create_new_output_file(ctx.out_dir, &mut ctx.made_dirs, path, mode)?;
    let (written, digest) = stream_hash_write(&mut limited, &mut writer, expected_size, path, &mut ctx.buf, &mut ctx.tally)?;
    if written != expected_size {
        return Err(failed(format_args!("{path}: replaced {written} bytes, expected {expected_size}")));
    }
    if digest != expected_sha256 {
        return Err(failed(format_args!("{path}: SHA-256 mismatch after literal extraction")));
    }
    Ok(())
}

/// `"{path}: {op} failed: {e}"`, outlined so the per-chunk copy loop in [`stream_hash_write`]
/// keeps only a call on its error edges.
#[cold]
#[inline(never)]
fn io_failed(path: &str, op: &str, e: io::Error) -> String {
    format!("{path}: {op} failed: {e}")
}

fn stream_hash_write(
    reader: &mut impl Read,
    writer: &mut BufWriter<File>,
    max_bytes: u64,
    path: &str,
    buf: &mut [u8],
    tally: &mut Tally<'_>,
) -> Result<(u64, String), String> {
    let mut hasher = Sha256::new();
    let mut written = 0u64;
    loop {
        let n = match reader.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_failed(path, "read", e)),
        };
        written = written.checked_add(n as u64).ok_or_else(|| format!("{path}: output size overflow"))?;
        if written > max_bytes {
            return Err(failed(format_args!("{path}: output exceeded expected {max_bytes} bytes")));
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n]).map_err(|e| io_failed(path, "write", e))?;
        tally.add(n as u64);
    }
    writer.flush().map_err(|e| io_failed(path, "flush", e))?;
    Ok((written, format::hex_encode(&hasher.finalize())))
}

#[cfg(unix)]
fn symlink_entry(out_dir: &Path, made_dirs: &mut HashSet<PathBuf>, path: &str, target: &str) -> Result<(), String> {
    let dst = format::join_rel(out_dir, path);
    if let Some(parent) = dst.parent() {
        make_dir(parent, out_dir, made_dirs)?;
    }
    std::os::unix::fs::symlink(target, &dst).map_err(|e| format!("could not create symlink {path} -> {target}: {e}"))
}

#[cfg(not(unix))]
fn symlink_entry(_out_dir: &Path, _made_dirs: &mut HashSet<PathBuf>, path: &str, _target: &str) -> Result<(), String> {
    Err(failed(format_args!("symlinks are unsupported on this platform: {path}")))
}