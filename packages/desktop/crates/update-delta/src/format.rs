//! Wire format (`ocpatch-v1`) for bundle-level binary delta patches.
//!
//! Layout:
//! - 8-byte magic: `OCPTCH01`
//! - 4-byte little-endian manifest byte length (`<= 4 MiB`)
//! - UTF-8 JSON [`PatchManifest`]
//! - Single Zstd frame containing concatenated raw payloads in exact `manifest.entries` order:
//!   - `Copy` / `Symlink`: 0 bytes
//!   - `Patch`: `payload_size` uncompressed `bidiff` bytes
//!   - `Replace`: `size` raw file bytes

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Builds an error message out of line, so the happy path keeps only a call on its error edges.
#[cold]
#[inline(never)]
fn fail(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

pub const MAGIC: &[u8; 8] = b"OCPTCH01";
pub const FORMAT_NAME: &str = "ocpatch-v1";
pub const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 16_384;
pub const MAX_DIRS: usize = 4_096;
pub const MAX_TOTAL_OUTPUT_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_TOTAL_PAYLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_SYMLINK_HOPS: usize = 16;
/// Maximum Zstd window log allowed when decoding patches (2^25 = 32 MiB; `diff` writes 2^23 = 8 MiB).
pub const MAX_WINDOW_LOG: u32 = 25;
pub const DIFF_WINDOW_LOG: u32 = 23;
pub const DEFAULT_FILE_MODE: u32 = 0o644;

fn default_mode() -> u32 {
    DEFAULT_FILE_MODE
}

/// Masks a file mode from a patch manifest to portable non-world-writable permissions:
/// always `rw-r--r--` plus execute bits only when requested (`0o644 | (mode & 0o111)`).
pub fn safe_file_mode(mode: u32) -> u32 {
    0o644 | (mode & 0o111)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PatchManifest {
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<String>,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Entry {
    Copy {
        path: String,
        source: String,
        size: u64,
        sha256: String,
        #[serde(default = "default_mode")]
        mode: u32,
    },
    Patch {
        path: String,
        source: String,
        base_size: u64,
        /// Expected SHA-256 of the installed base file; inspected on output hash mismatch to
        /// distinguish a locally modified install from a corrupt patch stream.
        base_sha256: String,
        size: u64,
        sha256: String,
        payload_size: u64,
        #[serde(default = "default_mode")]
        mode: u32,
    },
    Replace {
        path: String,
        size: u64,
        sha256: String,
        #[serde(default = "default_mode")]
        mode: u32,
    },
    Symlink {
        path: String,
        target: String,
    },
}

impl Entry {
    pub fn path(&self) -> &str {
        match self {
            Entry::Copy { path, .. }
            | Entry::Patch { path, .. }
            | Entry::Replace { path, .. }
            | Entry::Symlink { path, .. } => path,
        }
    }
}

pub fn validate_sha256(hex: &str, field: &str) -> Result<(), String> {
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(fail(format_args!("{field} must be 64 lowercase hex characters")));
    }
    Ok(())
}

/// Portable single path segment check (matching `crates/browser-pane/src/unpack.rs::safe_name`):
/// excludes dot components, control characters, Windows metacharacters, trailing dots/spaces, and
/// DOS reserved device names.
pub fn safe_name(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with(['.', ' '])
        || name.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    // ASCII case-insensitive compares on the borrowed stem: no uppercased copy per path segment.
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].iter().any(|r| stem.eq_ignore_ascii_case(r)) {
        return false;
    }
    let port = stem
        .get(..3)
        .filter(|p| p.eq_ignore_ascii_case("COM") || p.eq_ignore_ascii_case("LPT"))
        .map(|_| &stem[3..]);
    !port.is_some_and(|n| matches!(n.as_bytes(), [b'0'..=b'9']) || matches!(n, "¹" | "²" | "³"))
}

pub fn validate_rel_path(path: &str, field: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err(fail(format_args!("{field} must not be empty")));
    }
    if path.starts_with('/') || path.ends_with('/') {
        return Err(fail(format_args!("{field} must be a normalized relative path: {path}")));
    }
    if path.contains(['\0', '\\', ':']) {
        return Err(fail(format_args!("{field} contains forbidden characters: {path}")));
    }
    for segment in path.split('/') {
        if !safe_name(segment) {
            return Err(fail(format_args!("{field} contains unsafe path segment: {path}")));
        }
    }
    Ok(())
}

/// Validates a single symlink target syntax and bounds without following other symlinks.
pub fn validate_symlink_syntax(link_path: &str, target: &str) -> Result<(), String> {
    if target.is_empty() || target.starts_with('/') || target.contains(['\0', '\\', ':']) || target.chars().any(char::is_control) {
        return Err(fail(format_args!("invalid symlink target for {link_path}: {target}")));
    }
    let mut depth: usize = link_path.split('/').count().saturating_sub(1);
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                let Some(next) = depth.checked_sub(1) else {
                    return Err(fail(format_args!("symlink {link_path} -> {target} escapes bundle root")));
                };
                depth = next;
            }
            seg => {
                if !safe_name(seg) {
                    return Err(fail(format_args!("symlink {link_path} -> {target} has unsafe segment '{seg}'")));
                }
                depth += 1;
            }
        }
    }
    Ok(())
}

/// Resolves `link_path` -> `target` through the full manifest symlink table (up to
/// `MAX_SYMLINK_HOPS`) and ensures the physical destination stays strictly inside the bundle root.
fn resolve_symlink_within_root(
    link_path: &str,
    target: &str,
    symlinks_ci: &HashMap<String, String>,
) -> Result<(), String> {
    let mut base_segments: Vec<String> = link_path.split('/').map(str::to_owned).collect();
    base_segments.pop();
    let mut pending: Vec<String> = target.split('/').rev().map(str::to_owned).collect();
    let mut hops = 0usize;
    let mut joined_ci = String::new();

    while let Some(seg) = pending.pop() {
        match seg.as_str() {
            "" | "." => continue,
            ".." => {
                if base_segments.pop().is_none() {
                    return Err(fail(format_args!("symlink {link_path} -> {target} escapes bundle root")));
                }
            }
            _ => {
                base_segments.push(seg);
                joined_ci.clear();
                for (i, part) in base_segments.iter().enumerate() {
                    if i > 0 {
                        joined_ci.push('/');
                    }
                    joined_ci.push_str(part);
                }
                joined_ci.make_ascii_lowercase();
                if let Some(next_target) = symlinks_ci.get(&joined_ci) {
                    hops += 1;
                    if hops > MAX_SYMLINK_HOPS {
                        return Err(fail(format_args!("symlink {link_path} exceeds max resolution depth ({MAX_SYMLINK_HOPS})")));
                    }
                    base_segments.pop();
                    for part in next_target.split('/').rev() {
                        pending.push(part.to_owned());
                    }
                }
            }
        }
    }
    Ok(())
}

fn record_ancestors_ci(path: &str, ancestors_ci: &mut HashSet<String>) {
    let lower = path.to_ascii_lowercase();
    let mut idx = 0;
    while let Some(slash) = lower[idx..].find('/') {
        let end = idx + slash;
        ancestors_ci.insert(lower[..end].to_owned());
        idx = end + 1;
    }
}

pub fn max_patch_payload_bytes(output_size: u64) -> u64 {
    output_size.saturating_mul(2).saturating_add(1024 * 1024)
}

pub fn validate_manifest(manifest: &PatchManifest) -> Result<(), String> {
    if manifest.format != FORMAT_NAME {
        return Err(fail(format_args!("unsupported patch format: {}", manifest.format)));
    }
    if manifest.dirs.len() > MAX_DIRS {
        return Err(fail(format_args!("patch manifest exceeds max directories ({MAX_DIRS})")));
    }
    if manifest.entries.len() > MAX_ENTRIES {
        return Err(fail(format_args!("patch manifest exceeds max entries ({MAX_ENTRIES})")));
    }
    if let Some(sha) = &manifest.from_sha256 {
        validate_sha256(sha, "from_sha256")?;
    }
    if let Some(sha) = &manifest.to_sha256 {
        validate_sha256(sha, "to_sha256")?;
    }

    let mut seen_dirs_ci = HashSet::with_capacity(manifest.dirs.len());
    let mut ancestors_ci = HashSet::new();
    for dir in &manifest.dirs {
        validate_rel_path(dir, "dir")?;
        if !seen_dirs_ci.insert(dir.to_ascii_lowercase()) {
            return Err(fail(format_args!("duplicate dir in patch manifest: {dir}")));
        }
        record_ancestors_ci(dir, &mut ancestors_ci);
    }

    let mut seen_paths_ci = HashSet::with_capacity(manifest.entries.len());
    let mut symlinks_ci: HashMap<String, String> = HashMap::new();
    let mut total_output_bytes = 0u64;
    let mut total_payload_bytes = 0u64;

    for entry in &manifest.entries {
        let path = entry.path();
        validate_rel_path(path, "entry.path")?;
        let lower = path.to_ascii_lowercase();
        if !seen_paths_ci.insert(lower.clone()) {
            return Err(fail(format_args!("duplicate entry path in patch manifest: {path}")));
        }
        if seen_dirs_ci.contains(&lower) {
            return Err(fail(format_args!("entry path collides with directory: {path}")));
        }
        record_ancestors_ci(path, &mut ancestors_ci);

        match entry {
            Entry::Copy { source, size, sha256, .. } => {
                validate_rel_path(source, "entry.source")?;
                validate_sha256(sha256, "entry.sha256")?;
                total_output_bytes = checked_limit(total_output_bytes, *size, MAX_TOTAL_OUTPUT_BYTES, "total output size")?;
            }
            Entry::Patch { source, base_sha256, size, sha256, payload_size, .. } => {
                validate_rel_path(source, "entry.source")?;
                validate_sha256(base_sha256, "entry.base_sha256")?;
                validate_sha256(sha256, "entry.sha256")?;
                if *payload_size == 0 || *payload_size > max_patch_payload_bytes(*size) {
                    return Err(fail(format_args!("{path}: patch payload_size {payload_size} out of bounds for output size {size}")));
                }
                total_output_bytes = checked_limit(total_output_bytes, *size, MAX_TOTAL_OUTPUT_BYTES, "total output size")?;
                total_payload_bytes = checked_limit(total_payload_bytes, *payload_size, MAX_TOTAL_PAYLOAD_BYTES, "total payload size")?;
            }
            Entry::Replace { size, sha256, .. } => {
                validate_sha256(sha256, "entry.sha256")?;
                total_output_bytes = checked_limit(total_output_bytes, *size, MAX_TOTAL_OUTPUT_BYTES, "total output size")?;
                total_payload_bytes = checked_limit(total_payload_bytes, *size, MAX_TOTAL_PAYLOAD_BYTES, "total payload size")?;
            }
            Entry::Symlink { target, .. } => {
                validate_symlink_syntax(path, target)?;
                symlinks_ci.insert(lower, target.clone());
            }
        }
    }

    // No entry (file or symlink) may ever be a parent directory of another entry or directory.
    let mut lower = String::new();
    for entry in &manifest.entries {
        lower.clear();
        lower.push_str(entry.path());
        lower.make_ascii_lowercase();
        if ancestors_ci.contains(&lower) {
            return Err(fail(format_args!("entry path {} cannot be an ancestor of another entry or directory", entry.path())));
        }
    }

    // Verify every symlink resolves strictly inside the bundle root even across chained symlinks.
    for entry in &manifest.entries {
        if let Entry::Symlink { path, target } = entry {
            resolve_symlink_within_root(path, target, &symlinks_ci)?;
        }
    }

    Ok(())
}

fn checked_limit(acc: u64, add: u64, max: u64, label: &str) -> Result<u64, String> {
    let next = acc.checked_add(add).ok_or_else(|| fail(format_args!("{label} overflow")))?;
    if next > max {
        return Err(fail(format_args!("{label} exceeds maximum ({max} bytes)")));
    }
    Ok(next)
}

pub fn read_header(reader: &mut impl Read) -> Result<PatchManifest, String> {
    let mut magic = [0u8; 8];
    reader.read_exact(&mut magic).map_err(|e| fail(format_args!("could not read patch magic: {e}")))?;
    if &magic != MAGIC {
        return Err("invalid patch header magic".into());
    }
    let mut len_bytes = [0u8; 4];
    reader.read_exact(&mut len_bytes).map_err(|e| fail(format_args!("could not read manifest length: {e}")))?;
    let len = u32::from_le_bytes(len_bytes) as usize;
    if len == 0 || len > MAX_MANIFEST_BYTES {
        return Err(fail(format_args!("patch manifest length {len} out of bounds")));
    }
    let mut json_buf = vec![0u8; len];
    reader.read_exact(&mut json_buf).map_err(|e| fail(format_args!("could not read patch manifest: {e}")))?;
    let manifest: PatchManifest = serde_json::from_slice(&json_buf).map_err(|e| fail(format_args!("malformed patch manifest: {e}")))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

pub fn join_rel(root: &Path, rel: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for segment in rel.split('/') {
        out.push(segment);
    }
    out
}

pub fn hex_encode(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Computes `(byte_len, lowercase_hex_sha256)` for `path` using a caller-owned `scratch` buffer,
/// avoiding per-file heap scratch allocations and `BufReader` double-buffering.
pub fn sha256_file_with_buf(path: &Path, scratch: &mut [u8]) -> Result<(u64, String), String> {
    let mut file = File::open(path).map_err(|e| fail(format_args!("could not open {}: {e}", path.display())))?;
    let mut fallback = [0u8; 8 * 1024];
    let buf = if scratch.is_empty() { &mut fallback[..] } else { scratch };
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    loop {
        let n = match file.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(fail(format_args!("could not read {}: {e}", path.display()))),
        };
        hasher.update(&buf[..n]);
        total = total.checked_add(n as u64).ok_or_else(|| fail(format_args!("size overflow reading {}", path.display())))?;
    }
    Ok((total, hex_encode(&hasher.finalize())))
}

pub fn sha256_file(path: &Path) -> Result<(u64, String), String> {
    let mut buf = [0u8; 16 * 1024];
    sha256_file_with_buf(path, &mut buf)
}
