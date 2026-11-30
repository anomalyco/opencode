//! Bundle-level binary delta generator (`ocpatch-v1`).
//!
//! Walks `old_dir` and `new_dir` deterministically, classifies every entry as `Copy` (unchanged
//! or moved identical file), `Patch` (`bidiff` binary delta), `Replace` (new, tiny, or
//! low-similarity modified file), or `Symlink`, compresses all patch/replace payloads in one Zstd
//! frame, and writes the final self-verifying `.ocpatch` file.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use crate::format::{self, DEFAULT_FILE_MODE, DIFF_WINDOW_LOG, Entry, FORMAT_NAME, MAGIC, PatchManifest};

const IO_BUF_BYTES: usize = 64 * 1024;
const DEFAULT_ZSTD_LEVEL: i32 = 19;
const DEFAULT_MIN_PATCH_BYTES: u64 = 4096;
const DEFAULT_SCAN_CHUNK_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct DiffOptions {
    pub zstd_level: i32,
    pub sort_partitions: usize,
    pub scan_chunk_size: Option<usize>,
    pub min_patch_bytes: u64,
    pub from_sha256: Option<String>,
    pub to_sha256: Option<String>,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            zstd_level: DEFAULT_ZSTD_LEVEL,
            sort_partitions: 1,
            scan_chunk_size: Some(DEFAULT_SCAN_CHUNK_BYTES),
            min_patch_bytes: DEFAULT_MIN_PATCH_BYTES,
            from_sha256: None,
            to_sha256: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct DiffStats {
    pub copied_files: usize,
    pub patched_files: usize,
    pub replaced_files: usize,
    pub symlinks: usize,
    pub raw_payload_bytes: u64,
    pub patch_file_bytes: u64,
    pub patch_sha256: String,
}

#[derive(Clone, Debug, Default)]
pub struct ReheaderStats {
    pub patch_file_bytes: u64,
    pub patch_sha256: String,
}

/// Rewrites `from_sha256` and `to_sha256` in an existing `ocpatch-v1` patch header without
/// decompressing or recompressing the Zstd payload stream. Used in CI when `.tar.zst` and
/// `.zip` targets unpack to the exact same signed bundle tree.
pub fn reheader_patch(
    in_path: &Path,
    out_path: &Path,
    from_sha256: String,
    to_sha256: String,
) -> Result<ReheaderStats, String> {
    format::validate_sha256(&from_sha256, "from_sha256")?;
    format::validate_sha256(&to_sha256, "to_sha256")?;
    if let (Ok(cin), Ok(cout)) = (fs::canonicalize(in_path), fs::canonicalize(out_path))
        && cin == cout
    {
        return Err("reheader input and output paths must differ".to_owned());
    }
    let in_file = File::open(in_path).map_err(|e| format!("could not open {}: {e}", in_path.display()))?;
    let mut reader = BufReader::with_capacity(IO_BUF_BYTES, in_file);
    let mut manifest = format::read_header(&mut reader)?;
    manifest.from_sha256 = Some(from_sha256);
    manifest.to_sha256 = Some(to_sha256);
    format::validate_manifest(&manifest)?;
    let manifest_bytes = serde_json::to_vec(&manifest).map_err(|e| format!("manifest serialize failed: {e}"))?;
    if manifest_bytes.len() > format::MAX_MANIFEST_BYTES {
        return Err(format!("manifest exceeds {} bytes", format::MAX_MANIFEST_BYTES));
    }
    let manifest_len = u32::try_from(manifest_bytes.len())
        .map_err(|_| "manifest exceeds u32::MAX bytes".to_owned())?;
    let parent = out_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("could not create output dir: {e}"))?;
    let tmp_name = format!(
        ".{}.reheader-{}.tmp",
        out_path.file_name().and_then(|n| n.to_str()).unwrap_or("patch"),
        std::process::id(),
    );
    let tmp_path = parent.join(tmp_name);
    let write_res = (|| -> Result<(), String> {
        let out_file = File::create(&tmp_path).map_err(|e| format!("could not create {}: {e}", tmp_path.display()))?;
        let mut out = BufWriter::with_capacity(IO_BUF_BYTES, out_file);
        out.write_all(MAGIC).map_err(|e| format!("write magic failed: {e}"))?;
        out.write_all(&manifest_len.to_le_bytes()).map_err(|e| format!("write manifest len failed: {e}"))?;
        out.write_all(&manifest_bytes).map_err(|e| format!("write manifest failed: {e}"))?;
        let copied = io::copy(&mut reader, &mut out).map_err(|e| format!("copy payload failed: {e}"))?;
        if copied == 0 {
            return Err("reheader input has empty zstd payload".to_owned());
        }
        out.flush().map_err(|e| format!("flush output failed: {e}"))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        fs::remove_file(&tmp_path).ok();
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, out_path) {
        fs::remove_file(&tmp_path).ok();
        return Err(format!("could not move reheadered patch into {}: {err}", out_path.display()));
    }
    let (patch_file_bytes, patch_sha256) = format::sha256_file(out_path)?;
    Ok(ReheaderStats { patch_file_bytes, patch_sha256 })
}

struct ScannedFile {
    full: PathBuf,
    size: u64,
    sha256: String,
    mode: u32,
}

enum ScannedEntry {
    File(ScannedFile),
    Symlink(String),
}

struct ScannedTree {
    dirs: Vec<String>,
    entries: BTreeMap<String, ScannedEntry>,
}

pub fn create_patch(
    old_dir: &Path,
    new_dir: &Path,
    out_path: &Path,
    opts: &DiffOptions,
) -> Result<DiffStats, String> {
    if let Some(sha) = &opts.from_sha256 {
        format::validate_sha256(sha, "from_sha256")?;
    }
    if let Some(sha) = &opts.to_sha256 {
        format::validate_sha256(sha, "to_sha256")?;
    }
    let diff_params = bidiff::DiffParams::new(opts.sort_partitions, opts.scan_chunk_size)
        .map_err(|e| format!("invalid bidiff params: {e}"))?;

    let old_tree = scan_tree(old_dir)?;
    let new_tree = scan_tree(new_dir)?;

    let mut old_by_path: BTreeMap<&str, &ScannedFile> = BTreeMap::new();
    let mut old_by_sha: BTreeMap<&str, &str> = BTreeMap::new();
    for (rel, entry) in &old_tree.entries {
        if let ScannedEntry::File(f) = entry {
            old_by_path.insert(rel.as_str(), f);
            old_by_sha.entry(f.sha256.as_str()).or_insert(rel.as_str());
        }
    }

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("could not create output dir: {e}"))?;
    }

    let tmp_payload = out_path.with_extension(format!("payload-{}.tmp", std::process::id()));
    let result = build_patch_files(
        &old_by_path,
        &old_by_sha,
        &new_tree,
        &diff_params,
        opts,
        &tmp_payload,
        out_path,
    );
    fs::remove_file(&tmp_payload).ok();
    result
}

#[allow(clippy::too_many_arguments)]
fn build_patch_files(
    old_by_path: &BTreeMap<&str, &ScannedFile>,
    old_by_sha: &BTreeMap<&str, &str>,
    new_tree: &ScannedTree,
    diff_params: &bidiff::DiffParams,
    opts: &DiffOptions,
    tmp_payload: &Path,
    out_path: &Path,
) -> Result<DiffStats, String> {
    let payload_file = File::create(tmp_payload).map_err(|e| format!("could not create temp payload: {e}"))?;
    let mut encoder = zstd::stream::write::Encoder::new(BufWriter::with_capacity(IO_BUF_BYTES, payload_file), opts.zstd_level)
        .map_err(|e| format!("could not create zstd encoder: {e}"))?;
    encoder
        .window_log(DIFF_WINDOW_LOG)
        .map_err(|e| format!("could not set zstd window_log: {e}"))?;
    if let Ok(threads) = std::thread::available_parallelism() {
        let workers = u32::try_from(threads.get().min(8)).unwrap_or(1);
        encoder.multithread(workers).ok();
    }

    let mut entries = Vec::with_capacity(new_tree.entries.len());
    let mut stats = DiffStats::default();

    for (rel, scanned) in &new_tree.entries {
        match scanned {
            ScannedEntry::Symlink(target) => {
                format::validate_symlink_syntax(rel, target)?;
                entries.push(Entry::Symlink { path: rel.clone(), target: target.clone() });
                stats.symlinks += 1;
            }
            ScannedEntry::File(new_file) => {
                if let Some(old_same) = old_by_path.get(rel.as_str())
                    && old_same.sha256 == new_file.sha256
                {
                    entries.push(Entry::Copy {
                        path: rel.clone(),
                        source: rel.clone(),
                        size: new_file.size,
                        sha256: new_file.sha256.clone(),
                        mode: new_file.mode,
                    });
                    stats.copied_files += 1;
                    continue;
                }
                if let Some(old_rel) = old_by_sha.get(new_file.sha256.as_str()) {
                    entries.push(Entry::Copy {
                        path: rel.clone(),
                        source: (*old_rel).to_owned(),
                        size: new_file.size,
                        sha256: new_file.sha256.clone(),
                        mode: new_file.mode,
                    });
                    stats.copied_files += 1;
                    continue;
                }
                if let Some(old_same) = old_by_path.get(rel.as_str())
                    && new_file.size >= opts.min_patch_bytes
                    && old_same.size >= opts.min_patch_bytes
                {
                    let old_bytes = fs::read(&old_same.full)
                        .map_err(|e| format!("could not read {}: {e}", old_same.full.display()))?;
                    let new_bytes = fs::read(&new_file.full)
                        .map_err(|e| format!("could not read {}: {e}", new_file.full.display()))?;
                    let mut raw_patch = Vec::new();
                    bidiff::simple_diff_with_params(&old_bytes, &new_bytes, &mut raw_patch, diff_params)
                        .map_err(|e| format!("bidiff failed for {rel}: {e}"))?;
                    let payload_size = raw_patch.len() as u64;
                    if patch_is_worthwhile(&raw_patch, new_file.size) {
                        encoder.write_all(&raw_patch).map_err(|e| format!("zstd write failed for {rel}: {e}"))?;
                        entries.push(Entry::Patch {
                            path: rel.clone(),
                            source: rel.clone(),
                            base_size: old_same.size,
                            base_sha256: old_same.sha256.clone(),
                            size: new_file.size,
                            sha256: new_file.sha256.clone(),
                            payload_size,
                            mode: new_file.mode,
                        });
                        stats.patched_files += 1;
                        stats.raw_payload_bytes = stats
                            .raw_payload_bytes
                            .checked_add(payload_size)
                            .ok_or_else(|| "raw payload byte overflow".to_owned())?;
                        continue;
                    }
                }
                stream_file_exact(&new_file.full, new_file.size, &mut encoder)?;
                entries.push(Entry::Replace {
                    path: rel.clone(),
                    size: new_file.size,
                    sha256: new_file.sha256.clone(),
                    mode: new_file.mode,
                });
                stats.replaced_files += 1;
                stats.raw_payload_bytes = stats
                    .raw_payload_bytes
                    .checked_add(new_file.size)
                    .ok_or_else(|| "raw payload byte overflow".to_owned())?;
            }
        }
    }

    let mut payload_writer = encoder.finish().map_err(|e| format!("zstd finish failed: {e}"))?;
    payload_writer.flush().map_err(|e| format!("temp payload flush failed: {e}"))?;
    drop(payload_writer);

    let manifest = PatchManifest {
        format: FORMAT_NAME.to_owned(),
        from_sha256: opts.from_sha256.clone(),
        to_sha256: opts.to_sha256.clone(),
        dirs: new_tree.dirs.clone(),
        entries,
    };
    format::validate_manifest(&manifest)?;
    let manifest_bytes = serde_json::to_vec(&manifest).map_err(|e| format!("manifest serialize failed: {e}"))?;
    let manifest_len = u32::try_from(manifest_bytes.len())
        .map_err(|_| "manifest exceeds u32::MAX bytes".to_owned())?;

    let out_file = File::create(out_path).map_err(|e| format!("could not create {}: {e}", out_path.display()))?;
    let mut out = BufWriter::with_capacity(IO_BUF_BYTES, out_file);
    out.write_all(MAGIC).map_err(|e| format!("write magic failed: {e}"))?;
    out.write_all(&manifest_len.to_le_bytes()).map_err(|e| format!("write manifest len failed: {e}"))?;
    out.write_all(&manifest_bytes).map_err(|e| format!("write manifest failed: {e}"))?;
    let mut compressed = BufReader::with_capacity(
        IO_BUF_BYTES,
        File::open(tmp_payload).map_err(|e| format!("open temp payload failed: {e}"))?,
    );
    io::copy(&mut compressed, &mut out).map_err(|e| format!("copy payload failed: {e}"))?;
    out.flush().map_err(|e| format!("flush output failed: {e}"))?;
    drop(out);

    let (patch_bytes, patch_sha) = format::sha256_file(out_path)?;
    stats.patch_file_bytes = patch_bytes;
    stats.patch_sha256 = patch_sha;
    Ok(stats)
}

/// Uncompressed `bidiff` streams contain `add` byte deltas (`new - old`) whose length is roughly
/// `new_size + control_overhead`, compressing dramatically only when matching spans yield dense
/// `0x00` runs. Rejects patches that violate the format cap or lack meaningful zero-delta runs
/// (falling back to `Entry::Replace`).
fn patch_is_worthwhile(raw_patch: &[u8], new_size: u64) -> bool {
    let payload_size = raw_patch.len() as u64;
    if payload_size == 0 || payload_size > format::max_patch_payload_bytes(new_size) {
        return false;
    }
    if payload_size < new_size {
        return true;
    }
    let zeros = raw_patch.iter().filter(|&&b| b == 0).count();
    zeros.saturating_mul(100) >= raw_patch.len().saturating_mul(15)
}

fn stream_file_exact(path: &Path, expected_size: u64, dst: &mut impl Write) -> Result<(), String> {
    let mut reader = BufReader::with_capacity(IO_BUF_BYTES, File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?);
    let mut buf = vec![0u8; IO_BUF_BYTES];
    let mut written = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        written = written
            .checked_add(n as u64)
            .ok_or_else(|| format!("size overflow streaming {}", path.display()))?;
        dst.write_all(&buf[..n]).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    if written != expected_size {
        return Err(format!("{} changed on disk during diff ({written} != {expected_size})", path.display()));
    }
    Ok(())
}

fn scan_tree(root: &Path) -> Result<ScannedTree, String> {
    let meta = fs::metadata(root).map_err(|e| format!("could not inspect {}: {e}", root.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }
    let mut dirs = Vec::new();
    let mut entries = BTreeMap::new();
    walk_dir(root, "", &mut dirs, &mut entries)?;
    dirs.sort();
    Ok(ScannedTree { dirs, entries })
}

fn walk_dir(
    current: &Path,
    prefix: &str,
    dirs: &mut Vec<String>,
    entries: &mut BTreeMap<String, ScannedEntry>,
) -> Result<(), String> {
    let mut children: Vec<fs::DirEntry> = fs::read_dir(current)
        .map_err(|e| format!("could not read dir {}: {e}", current.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("could not list {}: {e}", current.display()))?;
    children.sort_by_key(fs::DirEntry::file_name);

    for child in children {
        let name = child.file_name();
        let Some(name_str) = name.to_str() else {
            return Err(format!("non-UTF-8 file name under {}", current.display()));
        };
        let rel = if prefix.is_empty() {
            name_str.to_owned()
        } else {
            format!("{prefix}/{name_str}")
        };
        let full = child.path();
        let meta = fs::symlink_metadata(&full)
            .map_err(|e| format!("could not stat {}: {e}", full.display()))?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&full)
                .map_err(|e| format!("could not read symlink {}: {e}", full.display()))?;
            let Some(target_str) = target.to_str() else {
                return Err(format!("non-UTF-8 symlink target for {rel}"));
            };
            entries.insert(rel, ScannedEntry::Symlink(target_str.to_owned()));
        } else if meta.is_dir() {
            dirs.push(rel.clone());
            walk_dir(&full, &rel, dirs, entries)?;
        } else if meta.is_file() {
            let (size, sha256) = format::sha256_file(&full)?;
            entries.insert(
                rel,
                ScannedEntry::File(ScannedFile {
                    full,
                    size,
                    sha256,
                    mode: file_mode(&meta),
                }),
            );
        } else {
            return Err(format!("unsupported special file in bundle: {rel}"));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn file_mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    format::safe_file_mode(meta.permissions().mode())
}

#[cfg(not(unix))]
fn file_mode(_meta: &fs::Metadata) -> u32 {
    DEFAULT_FILE_MODE
}
