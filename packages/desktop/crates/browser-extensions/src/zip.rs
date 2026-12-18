//! Bounded, symlink-free ZIP validator and unpacker for verified CRX3 payloads.
//!
//! Mirrors `packages/gui-plugins/src/browser/profile/extensions.ts:353-475` with stricter
//! hardening:
//! - Validates EVERY central directory entry and local file header before touching disk.
//! - Hard caps: `<= 10,000` entries, `<= 64 MiB` per entry, `<= 256 MiB` total uncompressed,
//!   path `<= 1024` bytes, segment `<= 255` bytes, nesting depth `<= 64`.
//! - Rejects ZIP64, multi-disk archives, unreferenced gaps before EOCD (`cd_end == eocd`),
//!   encrypted / strongly-encrypted entries, Unix/macOS symlinks and special device nodes,
//!   Windows reparse points, unsupported compression methods (only Store 0 and Deflate 8),
//!   central-vs-local header differentials (method, flags, filename, and non-DD CRC/sizes),
//!   full Unicode case + NFD normalized collisions, Windows 8.3 short-name aliases, and
//!   file/directory clashes.
//! - Rejects path traversal (`..`), backslashes, colons, all Unicode control chars (C0, DEL, C1),
//!   trailing dots/spaces, and Windows reserved device names (`CON`, `NUL`, `COM0..9`, `COM¹..³`,
//!   `LPT0..9`, `LPT¹..³`).
//! - Creates files atomically with `OpenOptions::create_new(true)` (plus `O_NOFOLLOW` on Unix)
//!   so filesystem-level collisions or symlink races fail closed instead of overwriting.
//! - Streams inflated bytes through a fixed 64 KiB buffer with `Read::take(entry.size + 1)` to
//!   stop zip bombs immediately and verifies CRC-32.

mod directory;

use std::fs::OpenOptions;
use std::io::{Read as _, Write as _};
use std::path::Path;

use rune_deflate::{Decoder, Format};

pub use directory::read_zip;

pub const MAX_ENTRIES: usize = 10_000;
pub const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_PATH_BYTES: usize = 1024;
pub const MAX_SEGMENT_BYTES: usize = 255;
pub const MAX_DEPTH: usize = 64;
pub const MAX_SEEN_DIRS: usize = 65_536;
const INFLATE_BUF_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct ZipEntry {
    pub segments: Vec<String>,
    pub directory: bool,
    pub method: u16,
    pub crc32: u32,
    pub data_start: usize,
    pub compressed: usize,
    pub size: u64,
}

/// Validates and splits a ZIP entry name into OS-safe path segments (`extensions.ts:372-387`).
/// Enforces `<= 1024` path bytes, `<= 255` segment bytes, `<= 64` depth, no control chars (C0/DEL/C1),
/// no Windows reserved device names (incl. `COM0`/`LPT0`/superscripts), and no Windows 8.3 aliases.
pub fn entry_path(name: &str) -> Option<Vec<String>> {
    let body = name.strip_suffix('/').unwrap_or(name);
    if body.len() > MAX_PATH_BYTES
        || body.starts_with('/')
        || body
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return None;
    }
    let mut segments = Vec::new();
    for seg in body.split('/') {
        if seg == "." {
            continue;
        }
        if seg.is_empty()
            || seg.len() > MAX_SEGMENT_BYTES
            || seg == ".."
            || seg.ends_with('.')
            || seg.ends_with(' ')
        {
            return None;
        }
        let stem = seg.split('.').next().unwrap_or(seg);
        if browser_policy::is_windows_device_name(stem) {
            return None;
        }
        segments.push(seg.to_owned());
        if segments.len() > MAX_DEPTH {
            return None;
        }
    }
    Some(segments)
}

/// Parses a syntactic Windows 8.3 short-name alias (`PREFIX~N[.EXT]`, `stem <= 8`, `ext <= 3`).
fn parse_windows_83_alias(name: &str) -> Option<(&str, u32, &str)> {
    let (stem, ext) = match name.split_once('.') {
        Some((s, e)) => (s, e),
        None => (name, ""),
    };
    if stem.len() > 8 || ext.len() > 3 || ext.contains('.') {
        return None;
    }
    let (prefix, digits) = stem.rsplit_once('~')?;
    if prefix.is_empty() || digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = digits.parse::<u32>().ok()?;
    if num == 0 {
        return None;
    }
    Some((prefix, num, ext))
}

/// Returns the NTFS/FAT 8.3 short-name basis `(stripped_upper_stem, upper_ext3)` if and only if
/// `name` is NOT already a valid 8.3 filename (so Windows would synthesize a `~N` alias for it).
fn windows_83_long_basis(name: &str) -> Option<(String, String)> {
    let valid_83_char = |b: u8| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'(' | b')' | b'-' | b'@' | b'^' | b'_' | b'`' | b'{' | b'}' | b'~')
    };
    let already_83 = match name.split_once('.') {
        Some((s, e)) => {
            !s.is_empty()
                && s.len() <= 8
                && !e.is_empty()
                && e.len() <= 3
                && !e.contains('.')
                && s.bytes().all(valid_83_char)
                && e.bytes().all(valid_83_char)
        }
        None => !name.is_empty() && name.len() <= 8 && name.bytes().all(valid_83_char),
    };
    if already_83 {
        return None;
    }
    let (raw_stem, raw_ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s, e),
        None => (name, ""),
    };
    let clean_stem: String = raw_stem
        .bytes()
        .filter(|&b| valid_83_char(b) && b != b'.' && b != b' ')
        .map(|b| (b as char).to_ascii_uppercase())
        .collect();
    let clean_ext: String = raw_ext
        .bytes()
        .filter(|&b| valid_83_char(b) && b != b'.' && b != b' ')
        .take(3)
        .map(|b| (b as char).to_ascii_uppercase())
        .collect();
    Some((clean_stem, clean_ext))
}

/// Detects actual Windows 8.3 alias collisions within the same directory (e.g. `background.js` +
/// `BACKGR~1.JS` or `manifest.json` + `MANIFE~1.JSO`), while allowing non-colliding filenames like
/// standalone Webpack chunks (`app~1.js`).
fn has_windows_83_collision(entries: &[String]) -> bool {
    let mut long_bases: Vec<(String, String)> = Vec::new();
    let mut aliases: Vec<(&str, u32, &str)> = Vec::new();
    for name in entries {
        if let Some(alias) = parse_windows_83_alias(name) {
            aliases.push(alias);
        } else if let Some(basis) = windows_83_long_basis(name) {
            long_bases.push(basis);
        }
    }
    if aliases.is_empty() || long_bases.is_empty() {
        return false;
    }
    for &(prefix, num, ext) in &aliases {
        for (long_stem, long_ext) in &long_bases {
            if !long_ext.eq_ignore_ascii_case(ext) {
                continue;
            }
            if num <= 4 {
                let expected_len = long_stem.len().min(6);
                if prefix.eq_ignore_ascii_case(&long_stem[..expected_len]) {
                    return true;
                }
            } else {
                // NTFS switches to 2-char stem prefix + 4 hex hash chars starting at `~5`.
                let min_prefix = long_stem.len().min(2);
                if min_prefix > 0
                    && prefix
                        .as_bytes()
                        .get(..min_prefix)
                        .is_some_and(|head| head.eq_ignore_ascii_case(&long_stem.as_bytes()[..min_prefix]))
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Unpacks a validated ZIP archive into a dedicated empty `dest_dir`, refusing any zip bomb,
/// CRC mismatch, filesystem collision, or symlink along the destination path.
/// On mid-archive error, removes every entry it created inside `dest_dir`.
pub fn unpack_zip(zip: &[u8], dest_dir: &Path) -> Result<(), String> {
    let entries = read_zip(zip).ok_or_else(|| "The extension package is damaged or unsafe.".to_owned())?;
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("Could not create staging folder: {e}"))?;
    let root_meta = std::fs::symlink_metadata(dest_dir)
        .map_err(|e| format!("Could not verify staging folder: {e}"))?;
    if !root_meta.is_dir() || crate::integrity::is_reparse_or_symlink(&root_meta) {
        return Err("Staging folder is not a regular directory.".into());
    }

    let mut created_files: Vec<std::path::PathBuf> = Vec::new();
    let mut created_dirs: Vec<std::path::PathBuf> = Vec::new();

    let result = (|| -> Result<(), String> {
        let mut inflate_buf: Vec<u8> = Vec::new();
        for entry in entries {
            if entry.segments.is_empty() {
                continue;
            }
            let mut target = dest_dir.to_path_buf();
            for seg in &entry.segments {
                target.push(seg);
            }
            if entry.directory {
                create_dir_no_symlink(dest_dir, &entry.segments, &mut created_dirs)?;
                continue;
            }
            if entry.segments.len() > 1 {
                create_dir_no_symlink(
                    dest_dir,
                    &entry.segments[..entry.segments.len() - 1],
                    &mut created_dirs,
                )?;
            }
            let body = &zip[entry.data_start..entry.data_start + entry.compressed];
            if entry.method == 0 {
                if body.len() as u64 != entry.size {
                    return Err("The extension package size did not match its header.".into());
                }
                if crc32fast::hash(body) != entry.crc32 {
                    return Err("The extension package failed CRC-32 verification.".into());
                }
                // Atomic exclusive creation (`O_CREAT | O_EXCL | O_NOFOLLOW` on Unix, `CREATE_NEW` on
                // Windows): never follows symlinks and never silently overwrites colliding filenames.
                let mut file = open_new_no_follow(&target)
                    .map_err(|e| format!("Could not create extension file cleanly: {e}"))?;
                created_files.push(target);
                file.write_all(body)
                    .map_err(|e| format!("Could not write extension file: {e}"))?;
            } else {
                // Create exclusively and record in `created_files` before streaming so any decode,
                // size, CRC, or write error deletes the partial file once `file` drops on exit.
                let mut file = open_new_no_follow(&target)
                    .map_err(|e| format!("Could not create extension file cleanly: {e}"))?;
                created_files.push(target);
                if inflate_buf.is_empty() {
                    inflate_buf.resize(INFLATE_BUF_BYTES, 0);
                }
                inflate_to_file(body, entry.size, entry.crc32, &mut file, &mut inflate_buf)?;
            }
        }
        Ok(())
    })();

    if result.is_err() {
        for f in created_files.into_iter().rev() {
            std::fs::remove_file(f).ok();
        }
        for d in created_dirs.into_iter().rev() {
            std::fs::remove_dir(d).ok();
        }
    }
    result
}

fn inflate_to_file(
    body: &[u8],
    expected_size: u64,
    expected_crc32: u32,
    file: &mut std::fs::File,
    buf: &mut [u8],
) -> Result<(), String> {
    let mut reader = Decoder::new(body, Format::Raw).take(expected_size.saturating_add(1));
    let mut hasher = crc32fast::Hasher::new();
    let mut written: u64 = 0;
    loop {
        let n = match reader.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("The extension package is damaged.".into()),
        };
        written = written.saturating_add(n as u64);
        if written > expected_size {
            return Err("The extension package size did not match its header.".into());
        }
        let chunk = &buf[..n];
        hasher.update(chunk);
        file.write_all(chunk)
            .map_err(|e| format!("Could not write extension file: {e}"))?;
    }
    if written != expected_size {
        return Err("The extension package size did not match its header.".into());
    }
    if hasher.finalize() != expected_crc32 {
        return Err("The extension package failed CRC-32 verification.".into());
    }
    Ok(())
}

fn open_new_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

fn create_dir_no_symlink(
    root: &Path,
    segments: &[String],
    created_dirs: &mut Vec<std::path::PathBuf>,
) -> Result<(), String> {
    let mut cur = root.to_path_buf();
    for seg in segments {
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if !meta.is_dir() || crate::integrity::is_reparse_or_symlink(&meta) {
                    return Err("Refusing to traverse non-directory or symlink while unpacking.".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&cur).map_err(|e| format!("Could not create directory: {e}"))?;
                created_dirs.push(cur.clone());
            }
            Err(e) => return Err(format!("Could not inspect directory while unpacking: {e}")),
        }
    }
    Ok(())
}
