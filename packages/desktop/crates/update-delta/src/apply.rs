//! Streaming `ocpatch-v1` bundle patch applier.
//!
//! Reads unchanged and base files directly from the running install directory (`base_dir`),
//! streams compressed delta/literal payloads through Zstd and `bipatch::Reader` in O(1) memory,
//! writes the reconstructed bundle into `out_dir` in two passes (directories and regular files
//! first via `create_new`, then symlinks), and verifies every output file's exact byte length and
//! SHA-256 digest.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::format::{self, Entry, PatchManifest};

const IO_BUF_BYTES: usize = 64 * 1024;
const CACHE_PAGE_SIZE: usize = 8 * 1024;
const CACHE_SLOTS: usize = 256;

/// Reusable 2 MiB direct-mapped page cache shared across all `Entry::Patch` operations in a
/// single `apply_patch` run so client memory stays O(1) even when patching dozens of files.
struct PageCache {
    tags: [u64; CACHE_SLOTS],
    lens: [usize; CACHE_SLOTS],
    data: Vec<u8>,
}

impl PageCache {
    fn new() -> Self {
        Self {
            tags: [u64::MAX; CACHE_SLOTS],
            lens: [0; CACHE_SLOTS],
            data: vec![0u8; CACHE_SLOTS * CACHE_PAGE_SIZE],
        }
    }

    fn reset(&mut self) {
        self.tags.fill(u64::MAX);
        self.lens.fill(0);
    }
}

/// Seeking reader backed by [`PageCache`] for `bipatch::Reader`'s reads over the installed base
/// binary. Avoids `BufReader` discarding large buffers on every non-local seek.
struct PagedBaseReader<'a> {
    file: File,
    len: u64,
    pos: u64,
    file_pos: u64,
    cache: &'a mut PageCache,
}

impl<'a> PagedBaseReader<'a> {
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
        if self.file_pos != offset {
            self.file.seek(SeekFrom::Start(offset))?;
            self.file_pos = offset;
        }
        let start = slot * CACHE_PAGE_SIZE;
        let mut filled = 0usize;
        while filled < CACHE_PAGE_SIZE {
            let n = self.file.read(&mut self.cache.data[start + filled..start + CACHE_PAGE_SIZE])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        self.file_pos = offset + filled as u64;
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
    pub patched_files: usize,
    pub replaced_files: usize,
    pub symlinks: usize,
    pub total_bytes: u64,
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
    let mut patch_reader = BufReader::with_capacity(IO_BUF_BYTES, patch_file);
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
    decoder
        .window_log_max(format::MAX_WINDOW_LOG)
        .map_err(|e| format!("could not cap zstd window: {e}"))?;

    let total = manifest.entries.iter().fold(0u64, |sum, entry| match entry {
        Entry::Copy { size, .. } | Entry::Patch { size, .. } | Entry::Replace { size, .. } => sum.saturating_add(*size),
        Entry::Symlink { .. } => sum,
    });
    let mut tally = Tally { done: 0, total, progress };
    let mut buf = vec![0u8; IO_BUF_BYTES];
    let mut page_cache: Option<PageCache> = None;
    let mut deferred_symlinks: Vec<(&str, &str)> = Vec::new();
    let mut stats = ApplyStats::default();

    // Pass 1: write all regular files (never through symlinks) in exact payload stream order.
    for entry in &manifest.entries {
        match entry {
            Entry::Copy { path, source, size, sha256, mode } => {
                copy_entry(base_dir, out_dir, &mut made_dirs, path, source, *size, sha256, *mode, &mut buf, &mut tally)?;
                stats.copied_files += 1;
                stats.add_bytes(*size)?;
            }
            Entry::Patch { path, source, base_size, base_sha256, size, sha256, payload_size, mode } => {
                let cache = page_cache.get_or_insert_with(PageCache::new);
                patch_entry(
                    base_dir,
                    out_dir,
                    &mut made_dirs,
                    &mut decoder,
                    path,
                    source,
                    *base_size,
                    base_sha256,
                    *size,
                    sha256,
                    *payload_size,
                    *mode,
                    cache,
                    &mut buf,
                    &mut tally,
                )?;
                stats.patched_files += 1;
                stats.add_bytes(*size)?;
            }
            Entry::Replace { path, size, sha256, mode } => {
                replace_entry(out_dir, &mut made_dirs, &mut decoder, path, *size, sha256, *mode, &mut buf, &mut tally)?;
                stats.replaced_files += 1;
                stats.add_bytes(*size)?;
            }
            Entry::Symlink { path, target } => {
                deferred_symlinks.push((path.as_str(), target.as_str()));
            }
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
        symlink_entry(out_dir, &mut made_dirs, path, target)?;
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
    builder
        .recursive(false)
        .create(path)
        .map_err(|e| format!("could not create dir {}: {e}", path.display()))?;
    made.insert(path.to_path_buf());
    Ok(())
}

fn open_base_regular_file(base_dir: &Path, source: &str) -> Result<(PathBuf, File, u64), String> {
    let src_path = format::join_rel(base_dir, source);
    let meta = fs::symlink_metadata(&src_path)
        .map_err(|e| format!("base file {source} unavailable: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(failed(format_args!("base file {source} is not a regular file")));
    }
    let file = File::open(&src_path).map_err(|e| format!("could not open base file {source}: {e}"))?;
    Ok((src_path, file, meta.len()))
}

fn create_new_output_file(
    out_dir: &Path,
    made_dirs: &mut HashSet<PathBuf>,
    path: &str,
    mode: u32,
) -> Result<BufWriter<File>, String> {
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

#[allow(clippy::too_many_arguments)]
fn copy_entry(
    base_dir: &Path,
    out_dir: &Path,
    made_dirs: &mut HashSet<PathBuf>,
    path: &str,
    source: &str,
    expected_size: u64,
    expected_sha256: &str,
    mode: u32,
    buf: &mut [u8],
    tally: &mut Tally<'_>,
) -> Result<(), String> {
    let (_, file, actual_len) = open_base_regular_file(base_dir, source)?;
    if actual_len != expected_size {
        return Err(failed(format_args!("base file {source} size {actual_len} differs from expected {expected_size}")));
    }
    let mut reader = BufReader::with_capacity(IO_BUF_BYTES, file);
    let mut writer = create_new_output_file(out_dir, made_dirs, path, mode)?;
    let (written, digest) = stream_hash_write(&mut reader, &mut writer, expected_size, path, buf, tally)?;
    if written != expected_size {
        return Err(failed(format_args!("{path}: copied {written} bytes, expected {expected_size}")));
    }
    if digest != expected_sha256 {
        return Err(failed(format_args!("{path}: SHA-256 mismatch after copy from base")));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn patch_entry(
    base_dir: &Path,
    out_dir: &Path,
    made_dirs: &mut HashSet<PathBuf>,
    decoder: &mut impl Read,
    path: &str,
    source: &str,
    expected_base_size: u64,
    expected_base_sha256: &str,
    expected_size: u64,
    expected_sha256: &str,
    payload_size: u64,
    mode: u32,
    cache: &mut PageCache,
    buf: &mut [u8],
    tally: &mut Tally<'_>,
) -> Result<(), String> {
    let (src_path, old_file, actual_base_len) = open_base_regular_file(base_dir, source)?;
    if actual_base_len != expected_base_size {
        return Err(failed(format_args!("base file {source} size {actual_base_len} differs from expected {expected_base_size}")));
    }
    let old_reader = PagedBaseReader::new(old_file, actual_base_len, cache);
    let mut limited = decoder.take(payload_size);
    let mut patcher = bipatch::Reader::new(&mut limited, old_reader)
        .map_err(|e| format!("{path}: invalid binary patch stream: {e}"))?;
    let mut writer = create_new_output_file(out_dir, made_dirs, path, mode)?;
    let (written, digest) = stream_hash_write(&mut patcher, &mut writer, expected_size, path, buf, tally)?;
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn replace_entry(
    out_dir: &Path,
    made_dirs: &mut HashSet<PathBuf>,
    decoder: &mut impl Read,
    path: &str,
    expected_size: u64,
    expected_sha256: &str,
    mode: u32,
    buf: &mut [u8],
    tally: &mut Tally<'_>,
) -> Result<(), String> {
    let mut limited = decoder.take(expected_size);
    let mut writer = create_new_output_file(out_dir, made_dirs, path, mode)?;
    let (written, digest) = stream_hash_write(&mut limited, &mut writer, expected_size, path, buf, tally)?;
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
        let n = reader.read(buf).map_err(|e| io_failed(path, "read", e))?;
        if n == 0 {
            break;
        }
        written = written
            .checked_add(n as u64)
            .ok_or_else(|| format!("{path}: output size overflow"))?;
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
