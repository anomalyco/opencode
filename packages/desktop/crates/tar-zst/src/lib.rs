//! Safe streaming `.tar.zst` archive unpacker for desktop updates, Windows setup, and engine sidecars.
//!
//! Unpacks POSIX ustar / restricted PAX (`paxr`) plus GNU `L`/`K` long-name/link tar streams
//! wrapped in Zstandard (bounded to an 8 MiB window, matching `zstd -19`). [`Policy::strict_bundle`]
//! tightens parsing to strict POSIX `ustar` (no extended headers or symlinks), portable component
//! names on every OS, and confinement under an exact retained top-level directory. Refuses path
//! traversal, absolute paths, duplicate entries, special device/FIFO/hardlink nodes, truncated
//! streams, oversized payloads, symlinks on non-Unix (or when disabled by policy), and symlink
//! chains or cycles that escape the destination root.
#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

/// Zstandard frame magic number (little-endian `0xFD2FB528`).
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// Largest zstd window permitted (2^23 = 8 MiB, matching `zstd -19`).
const MAX_WINDOW_LOG: u32 = 23;
const DEFAULT_MAX_ENTRY_BYTES: u64 = 1024 * 1024 * 1024;
const DEFAULT_MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const DEFAULT_MAX_ENTRIES: usize = 32_768;
const MAX_EXTENDED_HEADER_BYTES: u64 = 64 * 1024;
const MAX_TRAILER_BYTES: usize = 64 * 1024;
const DEFAULT_IO_BUF_BYTES: usize = 256 * 1024;
const STREAM_IN_BUF_BYTES: usize = 128 * 1024;

/// Thin-boxed failure returned by [`unpack_with`], [`unpack_file_with`], and [`unpack_reader_with`].
#[derive(Debug)]
pub struct Error(Box<ErrorKind>);

/// Failure classification carried inside [`Error`].
#[derive(Debug)]
pub enum ErrorKind {
    /// Archive syntax, checksum, path confinement, policy limit, duplicate entry, or decompression error.
    Format(Box<str>),
    /// Filesystem I/O failure opening the archive, inspecting `dest`, or writing entries (excluding `AlreadyExists`).
    Write { context: Box<str>, source: io::Error },
    /// Allocation failure initializing zstd, reserving a copy buffer, or decompressing (`ZSTD_error_memory_allocation`).
    Memory(Box<str>),
}

impl Error {
    #[cold]
    #[inline(never)]
    pub fn format(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(ErrorKind::Format(msg.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn write(context: impl Into<Box<str>>, source: io::Error) -> Self {
        Self(Box::new(ErrorKind::Write { context: context.into(), source }))
    }

    #[cold]
    #[inline(never)]
    pub fn memory(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(ErrorKind::Memory(msg.into())))
    }

    #[inline]
    pub fn kind(&self) -> &ErrorKind {
        &self.0
    }

    #[inline]
    pub fn into_kind(self) -> ErrorKind {
        *self.0
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            ErrorKind::Format(msg) | ErrorKind::Memory(msg) => f.write_str(msg),
            ErrorKind::Write { context, source } => write!(f, "{context}: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self.kind() {
            ErrorKind::Write { source, .. } => Some(source),
            ErrorKind::Format(_) | ErrorKind::Memory(_) => None,
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Error>() == 8);
    assert!(std::mem::size_of::<Result<(), Error>>() == 8);
};

/// Extraction policy for `.tar.zst` archives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy<'a> {
    /// Allow relative intra-root symlinks on Unix (always rejected on non-Unix).
    pub symlinks: bool,
    /// Allow PAX (`x`/`g`) and GNU (`L`/`K`) extended headers, base-256 sizes, and empty octal fields.
    pub allow_extended_headers: bool,
    /// Enforce Windows-portable component names on every OS, not only Windows.
    pub portable_names: bool,
    /// Require every entry beneath this exact retained top-level directory (no `./`, at most one trailing `/`).
    pub required_root: Option<&'a str>,
    /// Maximum number of tar header blocks (including extended headers when enabled).
    pub max_entries: usize,
    /// Maximum uncompressed byte size of any single regular file.
    pub max_entry_bytes: u64,
    /// Maximum cumulative uncompressed byte size across all extracted regular files.
    pub max_total_bytes: u64,
    /// Size in bytes of the streaming copy buffer reserved fallibly via `try_reserve_exact`.
    pub io_buf_bytes: usize,
}

impl Default for Policy<'_> {
    fn default() -> Self {
        Self { allow_extended_headers: true, portable_names: false, required_root: None, ..Self::strict_bundle("") }
    }
}

impl<'a> Policy<'a> {
    /// Strict sidecar bundle policy: POSIX `ustar` only (no extended headers or symlinks),
    /// portable component names on every OS, and every entry under the retained top-level `root`.
    pub const fn strict_bundle(root: &'a str) -> Self {
        Self {
            symlinks: false,
            allow_extended_headers: false,
            portable_names: true,
            required_root: Some(root),
            max_entries: DEFAULT_MAX_ENTRIES,
            max_entry_bytes: DEFAULT_MAX_ENTRY_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            io_buf_bytes: DEFAULT_IO_BUF_BYTES,
        }
    }
}

/// Optional callbacks fired during streaming extraction.
#[derive(Default)]
pub struct Hooks<'a> {
    /// Invoked immediately after each extracted regular file is flushed and closed.
    pub on_file: Option<&'a mut dyn FnMut(&Path)>,
    /// Invoked immediately before each output chunk write (for example, harness fault injection).
    pub before_write: Option<&'a mut dyn FnMut() -> io::Result<()>>,
}

/// Returns `true` when `bytes` starts with the Zstandard frame magic bytes.
pub fn is_zstd(bytes: &[u8]) -> bool { bytes.starts_with(&ZSTD_MAGIC) }
/// Returns `true` when `name` is a portable single path component safe on both Unix and Windows.
pub fn is_portable_component(name: &str) -> bool { safe_component(name, true) }
/// Unpacks a verified `.tar.zst` file at `archive` into a fresh real directory `dest`.
pub fn unpack_file(archive: &Path, dest: &Path, policy: Policy<'_>) -> Result<(), String> { unpack_file_with(archive, dest, policy, Hooks::default()).map_err(|e| e.to_string()) }
/// Unpacks an in-memory `.tar.zst` byte slice directly into a fresh real directory `dest`.
pub fn unpack_slice(bytes: &[u8], dest: &Path, policy: Policy<'_>) -> Result<(), String> { unpack_with(bytes, dest, policy, Hooks::default()).map_err(|e| e.to_string()) }
/// Unpacks a `.tar.zst` stream from a buffered reader into a fresh real directory `dest`.
pub fn unpack<R: BufRead>(reader: R, dest: &Path, policy: Policy<'_>) -> Result<(), String> { unpack_with(reader, dest, policy, Hooks::default()).map_err(|e| e.to_string()) }

/// Unpacks a `.tar.zst` file into a fresh real directory `dest` with typed errors and callbacks.
pub fn unpack_file_with(archive: &Path, dest: &Path, policy: Policy<'_>, hooks: Hooks<'_>) -> Result<(), Error> {
    let file = File::open(archive).map_err(|e| Error::write("could not open archive", e))?;
    unpack_with(BufReader::with_capacity(DEFAULT_IO_BUF_BYTES, file), dest, policy, hooks)
}

/// Unpacks an unbuffered `.tar.zst` `Read` stream into `dest` with typed errors and callbacks.
pub fn unpack_reader_with<R: Read>(reader: R, dest: &Path, policy: Policy<'_>, hooks: Hooks<'_>) -> Result<(), Error> {
    unpack_with(BufReader::with_capacity(STREAM_IN_BUF_BYTES, reader), dest, policy, hooks)
}

/// Unpacks a buffered `.tar.zst` stream into `dest` with typed errors and callbacks.
pub fn unpack_with<R: BufRead>(reader: R, dest: &Path, policy: Policy<'_>, mut hooks: Hooks<'_>) -> Result<(), Error> {
    if let Some(root) = policy.required_root
        && !safe_component(root, policy.portable_names)
    {
        return Err(Error::format(format!("invalid required archive root: {root:?}")));
    }
    let dest_meta = std::fs::symlink_metadata(dest).map_err(|e| Error::write("could not inspect unpack dir", e))?;
    if dest_meta.file_type().is_symlink() || !dest_meta.is_dir() {
        return Err(Error::format("unpack destination is not a real directory"));
    }
    // Use `with_buffer` directly on `R: BufRead` to avoid double-buffering. Creating the decoder
    // performs no reads; failure indicates its zstd context could not be allocated.
    let mut decoder = zstd::stream::read::Decoder::with_buffer(reader)
        .map_err(|e| Error::memory(format!("could not initialize zstd decoder: {e}")))?;
    decoder.window_log_max(MAX_WINDOW_LOG).map_err(|e| Error::format(format!("could not configure zstd window: {e}")))?;

    let mut made_dirs = HashSet::from([dest.to_owned()]);
    let mut symlinks = SymlinkTracker::new();
    let mut buf = alloc_buf(policy.io_buf_bytes.max(512), "could not allocate unpack buffer")?;
    let mut header = [0u8; 512];
    let mut overrides = NextEntryOverrides::default();
    let mut total_bytes: u64 = 0;
    let mut entry_count: usize = 0;

    loop {
        if !read_header_block(&mut decoder, &mut header)? {
            return Err(Error::format("archive ended before tar EOF marker"));
        }
        if header.iter().all(|&b| b == 0) {
            if overrides.is_pending() {
                return Err(Error::format("archive ended with dangling extended tar header"));
            }
            drain_trailing_zero_blocks(&mut decoder)?;
            break;
        }
        entry_count += 1;
        if entry_count > policy.max_entries {
            return Err(Error::format("archive exceeds maximum entry count"));
        }
        let raw = parse_raw_header(&header, policy.allow_extended_headers)?;
        if policy.allow_extended_headers && matches!(raw.typeflag, b'x' | b'g' | b'L' | b'K') {
            let data = read_bounded_bytes(&mut decoder, raw.size, MAX_EXTENDED_HEADER_BYTES)?;
            skip_padding(&mut decoder, raw.size)?;
            match raw.typeflag {
                b'x' => parse_pax_records(&data, &mut overrides)?,
                b'g' => {}
                b'L' => overrides.path = Some(decode_nul_trimmed(&data, "GNU long path")?),
                b'K' => overrides.linkpath = Some(decode_nul_trimmed(&data, "GNU long link")?),
                _ => unreachable!(),
            }
            continue;
        }

        let ov = std::mem::take(&mut overrides);
        let size = ov.size.unwrap_or(raw.size);
        let raw_path = ov.path.unwrap_or(raw.path);
        let raw_link = ov.linkpath.unwrap_or(raw.linkpath);

        match raw.typeflag {
            b'5' => {
                if size != 0 {
                    return Err(Error::format("archive directory entry has non-zero size"));
                }
                if let Some(rel) = normalize_rel_path(&raw_path, true, policy)? {
                    make_dir(&dest.join(&rel), &mut made_dirs)?;
                }
            }
            b'0' | 0 => {
                if size > policy.max_entry_bytes {
                    return Err(Error::format("archive file exceeds size limit"));
                }
                total_bytes = total_bytes
                    .checked_add(size)
                    .filter(|&t| t <= policy.max_total_bytes)
                    .ok_or_else(|| Error::format("archive exceeds total unpacked size limit"))?;
                let rel = normalize_rel_path(&raw_path, false, policy)?
                    .ok_or_else(|| Error::format("archive contains empty file path"))?;
                let path = dest.join(&rel);
                let parent = path.parent().ok_or_else(|| Error::format("archive file has no parent directory"))?;
                make_dir(parent, &mut made_dirs)?;
                let mut options = OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                options.mode(0o644 | (raw.mode & 0o111));
                let mut out = options.open(&path).map_err(|e| create_error(&rel, "file", e))?;
                let mut left = size;
                while left > 0 {
                    let n = left.min(buf.len() as u64) as usize;
                    read_exact_zstd(&mut decoder, &mut buf[..n])?;
                    if let Some(before_write) = hooks.before_write.as_deref_mut() {
                        before_write().map_err(|e| Error::write(format!("could not write {}", rel.display()), e))?;
                    }
                    out.write_all(&buf[..n]).map_err(|e| Error::write(format!("could not write {}", rel.display()), e))?;
                    left -= n as u64;
                }
                out.flush().map_err(|e| Error::write(format!("could not flush {}", rel.display()), e))?;
                drop(out);
                if let Some(on_file) = hooks.on_file.as_deref_mut() {
                    on_file(&path);
                }
                skip_padding(&mut decoder, size)?;
            }
            b'2' => {
                if size != 0 {
                    return Err(Error::format("archive symlink entry has non-zero size"));
                }
                symlinks.extract(dest, &raw_path, &raw_link, policy, &mut made_dirs)?;
            }
            other => {
                return Err(Error::format(format!("archive contains unsupported tar entry type '{}'", char::from(other))));
            }
        }
    }

    symlinks.validate_chains(dest, policy.required_root)
}

#[cfg(unix)]
mod symlink_support {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::path::{Path, PathBuf};

    use super::{Error, Policy, create_error, make_dir, normalize_rel_path};

    const MAX_SYMLINK_HOPS: usize = 40;
    const MAX_LINK_BYTES: usize = 1024;
    const MAX_CHAIN_STEPS: usize = 2048;

    fn path_segments(path: &Path) -> Vec<String> {
        path.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect()
    }

    fn folded_key(segments: &[String]) -> String {
        let cap = segments.iter().map(String::len).sum::<usize>() + segments.len().saturating_sub(1);
        let mut out = String::with_capacity(cap);
        for (i, seg) in segments.iter().enumerate() {
            if i > 0 {
                out.push('/');
            }
            if seg.is_ascii() {
                let start = out.len();
                out.push_str(seg);
                out[start..].make_ascii_lowercase();
            } else {
                out.push_str(&seg.to_lowercase());
            }
        }
        out
    }

    pub(super) struct SymlinkTracker {
        links: HashMap<String, (PathBuf, String)>,
    }

    impl SymlinkTracker {
        pub(super) fn new() -> Self {
            Self { links: HashMap::new() }
        }

        pub(super) fn extract(
            &mut self,
            dest: &Path,
            raw_path: &str,
            raw_link: &str,
            policy: Policy<'_>,
            made_dirs: &mut HashSet<PathBuf>,
        ) -> Result<(), Error> {
            if !policy.symlinks {
                return Err(Error::format(format!("archive contains disallowed symlink entry: {raw_path}")));
            }
            let rel = normalize_rel_path(raw_path, false, policy)?
                .ok_or_else(|| Error::format("archive contains empty symlink path"))?;
            validate_single_symlink(&rel, raw_link, isize::from(policy.required_root.is_some()))?;
            let segments = path_segments(&rel);
            let key = folded_key(&segments);
            if self.links.contains_key(&key) {
                return Err(Error::format(format!("archive contains duplicate symlink entry {}", rel.display())));
            }
            let path = dest.join(&rel);
            let parent = path.parent().ok_or_else(|| Error::format("archive symlink has no parent directory"))?;
            make_dir(parent, made_dirs)?;
            if std::fs::symlink_metadata(&path).is_ok() {
                return Err(Error::format(format!("archive contains duplicate entry {}", rel.display())));
            }
            std::os::unix::fs::symlink(raw_link, &path).map_err(|e| create_error(&rel, "symlink", e))?;
            self.links.insert(key, (rel, raw_link.to_owned()));
            Ok(())
        }

        /// Resolves every extracted symlink through the case-folded symlink table (and checks
        /// OS-canonicalized targets on disk), rejecting cycles and multi-hop escapes on both
        /// case-sensitive and case-insensitive (APFS) filesystems.
        pub(super) fn validate_chains(&self, dest: &Path, required_root: Option<&str>) -> Result<(), Error> {
            if self.links.is_empty() {
                return Ok(());
            }
            let canon_dest = std::fs::canonicalize(dest).map_err(|e| Error::write("could not canonicalize unpack root", e))?;
            let confine_root = match required_root {
                Some(root) => canon_dest.join(root),
                None => canon_dest,
            };
            for (start_rel, _) in self.links.values() {
                let mut pending: VecDeque<String> = path_segments(start_rel).into();
                let mut resolved: Vec<String> = Vec::new();
                let mut hops: usize = 0;
                let mut steps: usize = 0;
                while let Some(seg) = pending.pop_front() {
                    steps += 1;
                    if steps > MAX_CHAIN_STEPS {
                        return Err(Error::format(format!("archive symlink chain exceeds step limit: {}", start_rel.display())));
                    }
                    match seg.as_str() {
                        "" | "." => continue,
                        ".." => {
                            if resolved.pop().is_none() || (required_root.is_some() && resolved.is_empty()) {
                                return Err(Error::format(format!("archive symlink chain escapes root: {}", start_rel.display())));
                            }
                            continue;
                        }
                        _ => resolved.push(seg),
                    }
                    let key = folded_key(&resolved);
                    if let Some((_, target)) = self.links.get(&key) {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(Error::format(format!("archive symlink chain exceeds hop limit: {}", start_rel.display())));
                        }
                        resolved.pop();
                        for part in target.split('/').rev() {
                            pending.push_front(part.to_owned());
                        }
                    }
                }
                if let Some(root) = required_root
                    && resolved.first().map(String::as_str) != Some(root)
                {
                    return Err(Error::format(format!("archive symlink chain escapes root: {}", start_rel.display())));
                }
                if let Ok(canon_target) = std::fs::canonicalize(dest.join(start_rel))
                    && !canon_target.starts_with(&confine_root)
                {
                    return Err(Error::format(format!("archive symlink escapes root on disk: {}", start_rel.display())));
                }
            }
            Ok(())
        }
    }

    fn validate_single_symlink(entry_rel: &Path, raw_link: &str, min_depth: isize) -> Result<(), Error> {
        if raw_link.is_empty()
            || raw_link.len() > MAX_LINK_BYTES
            || raw_link.starts_with('/')
            || raw_link.contains(['\0', '\\'])
            || raw_link.chars().any(char::is_control)
        {
            return Err(Error::format(format!("archive contains unsafe symlink target: {raw_link:?}")));
        }
        let mut depth: isize = entry_rel.parent().map_or(0, |p| p.components().count() as isize);
        for seg in raw_link.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    depth -= 1;
                    if depth < min_depth {
                        return Err(Error::format(format!("archive symlink escapes root: {} -> {raw_link}", entry_rel.display())));
                    }
                }
                _ => depth += 1,
            }
        }
        Ok(())
    }
}

#[cfg(not(unix))]
mod symlink_support {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use super::{Error, Policy};

    pub(super) struct SymlinkTracker;

    impl SymlinkTracker {
        pub(super) fn new() -> Self {
            Self
        }

        pub(super) fn extract(
            &mut self,
            _dest: &Path,
            raw_path: &str,
            _raw_link: &str,
            _policy: Policy<'_>,
            _made_dirs: &mut HashSet<PathBuf>,
        ) -> Result<(), Error> {
            Err(Error::format(format!("archive contains unsupported symlink entry: {raw_path}")))
        }

        pub(super) fn validate_chains(&self, _dest: &Path, _required_root: Option<&str>) -> Result<(), Error> {
            Ok(())
        }
    }
}

use symlink_support::SymlinkTracker;

#[derive(Default)]
struct NextEntryOverrides {
    path: Option<String>,
    linkpath: Option<String>,
    size: Option<u64>,
}

impl NextEntryOverrides {
    fn is_pending(&self) -> bool {
        self.path.is_some() || self.linkpath.is_some() || self.size.is_some()
    }
}

struct RawHeader {
    path: String,
    linkpath: String,
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: u32,
    size: u64,
    typeflag: u8,
}

fn parse_raw_header(h: &[u8; 512], allow_extended: bool) -> Result<RawHeader, Error> {
    if &h[257..262] != b"ustar" {
        return Err(Error::format("archive is not a valid ustar tar stream"));
    }
    let stored_sum = parse_octal(&h[148..156], allow_extended).ok_or_else(|| Error::format("archive has malformed header checksum"))?;
    let sum_bytes = |slice: &[u8]| slice.iter().map(|&b| u64::from(b)).sum::<u64>();
    let computed_sum: u64 = sum_bytes(&h[..148]) + 8 * 32 + sum_bytes(&h[156..]);
    if stored_sum != computed_sum {
        return Err(Error::format("archive tar header checksum mismatch"));
    }
    let mode_u64 = parse_octal(&h[100..108], allow_extended).ok_or_else(|| Error::format("archive has malformed file mode"))?;
    let mode = u32::try_from(mode_u64).map_err(|_| Error::format("archive mode out of range"))?;
    let size = if allow_extended { parse_size_field(&h[124..136]) } else { parse_octal(&h[124..136], false) }
        .ok_or_else(|| Error::format("archive has malformed file size"))?;
    let name = decode_nul_trimmed(&h[0..100], "path")?;
    // Only POSIX ustar ("ustar\0") uses bytes 345..500 as the path prefix; GNU tar ("ustar ")
    // stores atime/ctime/offset/sparse fields there.
    let path = if h[262] == 0 {
        let prefix = decode_nul_trimmed(&h[345..500], "path")?;
        if prefix.is_empty() { name } else { format!("{prefix}/{name}") }
    } else {
        name
    };
    let linkpath = decode_nul_trimmed(&h[157..257], "path")?;
    Ok(RawHeader { path, linkpath, mode, size, typeflag: h[156] })
}

fn parse_octal(bytes: &[u8], allow_empty: bool) -> Option<u64> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let s = std::str::from_utf8(&bytes[..end]).ok()?.trim();
    if s.is_empty() {
        allow_empty.then_some(0)
    } else if s.starts_with('+') {
        None
    } else {
        u64::from_str_radix(s, 8).ok()
    }
}

/// Supports both standard ASCII octal sizes and GNU/POSIX base-256 positive sizes (high bit set).
fn parse_size_field(bytes: &[u8]) -> Option<u64> {
    if let Some((&first, tail)) = bytes.split_first()
        && first & 0x80 != 0
    {
        if first & 0x40 != 0 {
            return None;
        }
        let mut val = u64::from(first & 0x3f);
        for &b in tail {
            val = val.checked_mul(256)?.checked_add(u64::from(b))?;
        }
        Some(val)
    } else {
        parse_octal(bytes, true)
    }
}

fn parse_pax_records(data: &[u8], out: &mut NextEntryOverrides) -> Result<(), Error> {
    let mut rest = data;
    while !rest.is_empty() {
        let Some(sp) = rest.iter().position(|&b| b == b' ') else {
            return Err(Error::format("malformed PAX extended header"));
        };
        let len_str = std::str::from_utf8(&rest[..sp]).map_err(|_| Error::format("malformed PAX record length"))?;
        let len: usize = len_str.parse().map_err(|_| Error::format("invalid PAX record length"))?;
        if len <= sp + 1 || len > rest.len() || rest[len - 1] != b'\n' {
            return Err(Error::format("truncated PAX extended header record"));
        }
        let body = std::str::from_utf8(&rest[sp + 1..len - 1]).map_err(|_| Error::format("non-UTF-8 PAX record"))?;
        if let Some((key, val)) = body.split_once('=') {
            match key {
                "path" => out.path = Some(val.to_owned()),
                "linkpath" => out.linkpath = Some(val.to_owned()),
                "size" => out.size = Some(val.parse::<u64>().map_err(|_| Error::format("invalid PAX size"))?),
                _ => {}
            }
        }
        rest = &rest[len..];
    }
    Ok(())
}

fn decode_nul_trimmed(bytes: &[u8], label: &str) -> Result<String, Error> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).map(str::to_owned).map_err(|_| Error::format(format!("archive contains non-UTF-8 {label}")))
}

fn push_safe_parts<'a>(rel: &mut PathBuf, parts: impl Iterator<Item = &'a str>, raw: &str, portable: bool) -> Result<usize, Error> {
    let mut count = 0usize;
    for part in parts {
        if !safe_component(part, portable) {
            return Err(Error::format(format!("archive contains unsafe path component in {raw:?}")));
        }
        rel.push(part);
        count += 1;
    }
    Ok(count)
}

/// Validates and normalizes an archive-relative path. Returns `Ok(None)` only for a bare root
/// directory entry (`.` or `./`) when `policy.required_root` is `None`.
fn normalize_rel_path(raw: &str, is_dir: bool, policy: Policy<'_>) -> Result<Option<PathBuf>, Error> {
    if raw.starts_with('/') || raw.contains(['\0', '\\']) {
        return Err(Error::format(format!("archive contains unsafe path: {raw:?}")));
    }
    if let Some(root) = policy.required_root {
        let s = if is_dir { raw.strip_suffix('/').unwrap_or(raw) } else { raw };
        let mut parts = s.split('/');
        if parts.next() != Some(root) {
            return Err(Error::format(format!("archive entry {raw:?} escapes required root {root:?}")));
        }
        let mut rel = PathBuf::from(root);
        let depth = push_safe_parts(&mut rel, parts, raw, policy.portable_names)?;
        if !is_dir && depth == 0 {
            return Err(Error::format(format!("archive non-directory entry collides with required root {root:?}")));
        }
        return Ok(Some(rel));
    }
    let mut s = raw;
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped;
    }
    if is_dir {
        s = s.trim_end_matches('/');
    }
    if s.is_empty() || s == "." {
        return if is_dir { Ok(None) } else { Err(Error::format(format!("archive contains unsafe path: {raw:?}"))) };
    }
    let mut rel = PathBuf::new();
    push_safe_parts(&mut rel, s.split('/'), raw, policy.portable_names)?;
    Ok(Some(rel))
}

fn safe_component(name: &str, portable: bool) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) || name.chars().any(char::is_control) {
        return false;
    }
    if portable || cfg!(windows) {
        if name.ends_with(['.', ' ']) || name.contains([':', '<', '>', '"', '|', '?', '*']) {
            return false;
        }
        let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
            return false;
        }
        let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
        if port.is_some_and(|n| matches!(n.as_bytes(), [b'0'..=b'9']) || matches!(n, "¹" | "²" | "³")) {
            return false;
        }
    }
    true
}

fn make_dir(path: &Path, made_dirs: &mut HashSet<PathBuf>) -> Result<(), Error> {
    if made_dirs.contains(path) {
        return Ok(());
    }
    let parent = path.parent().ok_or_else(|| Error::format("cannot create directory without parent"))?;
    make_dir(parent, made_dirs)?;
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o755);
    match builder.recursive(false).create(path) {
        Ok(()) => {
            made_dirs.insert(path.to_owned());
            Ok(())
        }
        Err(e) => Err(create_error(path, "directory", e)),
    }
}

fn create_error(path: &Path, kind: &str, source: io::Error) -> Error {
    if source.kind() == io::ErrorKind::AlreadyExists {
        Error::format(format!("archive contains duplicate entry {}", path.display()))
    } else {
        Error::write(format!("could not create {kind} {}", path.display()), source)
    }
}

fn classify_zstd_err(context: &str, err: io::Error) -> Error {
    let msg = format!("{context}: {err}");
    // libzstd surfaces ZSTD_error_memory_allocation with "Allocation" in the error message.
    if err.to_string().contains("Allocation") { Error::memory(msg) } else { Error::format(msg) }
}

fn read_zstd_buf(r: &mut dyn Read, buf: &mut [u8], allow_clean_eof: bool, eof_msg: &str) -> Result<bool, Error> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) if allow_clean_eof && filled == 0 => return Ok(false),
            Ok(0) => return Err(Error::format(eof_msg)),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(classify_zstd_err("could not decompress archive", e)),
        }
    }
    Ok(true)
}

fn read_header_block(r: &mut dyn Read, header: &mut [u8; 512]) -> Result<bool, Error> {
    read_zstd_buf(r, header, true, "archive ended mid-header")
}

fn read_exact_zstd(r: &mut dyn Read, buf: &mut [u8]) -> Result<(), Error> {
    read_zstd_buf(r, buf, false, "archive ended unexpectedly").map(|_| ())
}

fn alloc_buf(len: usize, msg: &str) -> Result<Vec<u8>, Error> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len).map_err(|_| Error::memory(msg))?;
    buf.resize(len, 0);
    Ok(buf)
}

fn read_bounded_bytes(r: &mut dyn Read, size: u64, limit: u64) -> Result<Vec<u8>, Error> {
    if size > limit {
        return Err(Error::format("archive extended header exceeds size limit"));
    }
    let mut data = alloc_buf(size as usize, "could not allocate extended header buffer")?;
    read_exact_zstd(r, &mut data)?;
    Ok(data)
}

fn skip_padding(r: &mut dyn Read, size: u64) -> Result<(), Error> {
    let pad = (512 - size % 512) % 512;
    if pad == 0 {
        return Ok(());
    }
    let mut discard = [0u8; 512];
    read_exact_zstd(r, &mut discard[..pad as usize])
}

/// Drains trailing tar zero-blocks and verifies the zstd frame finishes cleanly (including its
/// content checksum when present).
fn drain_trailing_zero_blocks(r: &mut dyn Read) -> Result<(), Error> {
    let mut buf = [0u8; 4096];
    let mut drained = 0usize;
    loop {
        match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                drained += n;
                if drained > MAX_TRAILER_BYTES || buf[..n].iter().any(|&b| b != 0) {
                    return Err(Error::format("archive has unexpected trailing data"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(classify_zstd_err("could not finish decompressing archive", e)),
        }
    }
}
