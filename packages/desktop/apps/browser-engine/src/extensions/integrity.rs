//! Hardware-accelerated parallel SHA-256 tree digest verification and inert-stub exemption builder.
//!
//! Delegates file-handle confinement and parallel SHA-256 tree hashing to `crates/browser-extensions`
//! (`super::shared::integrity`), retaining only CEF-specific `--disable-extensions-except` comma-free
//! `.ext-exempt-` stub preparation and sanitized runtime mirror staging.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

pub use super::shared::integrity::{
    derive_id_from_manifest_bytes, extension_tree_digest_and_manifest, open_regular_no_follow,
    read_regular_file_bounded,
};
use super::shared::integrity::{
    MAX_MANIFEST_BYTES, copy_dir_safe, create_dir_user_only, is_hex_sha256, is_real_dir,
    is_reparse_or_symlink, verify_extension_dir_bytes,
};
use super::shared::manifest::{constant_time_eq, derive_id_from_key_b64};
use crate::extensions::manifest::{
    DISALLOWED_REQUIRED_PERMS, ExtensionManifest, checked_string_array, is_valid_ext_id,
    strip_disallowed_perms_from_manifest,
};

const STUB_PREFIX: &str = ".ext-exempt-";
static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// A parsed `--extension <id>:<sha256>:<dir>` specification awaiting full SHA-256 verification.
#[derive(Clone, Debug)]
pub struct ExtensionCandidate {
    pub id: String,
    pub sha256: String,
    pub dir: PathBuf,
}

/// Result of fast pre-CEF stub preparation (<1 ms).
#[derive(Debug, Default)]
pub struct PreparedStartup {
    pub stub_root: Option<PathBuf>,
    /// Exclusive lock held on `<stub_root>/.lock` for the lifetime of the CEF runtime so shared
    /// comma-fallback directories (`%LOCALAPPDATA%` / `$TMPDIR`) sweep dead runs safely.
    pub stub_lock: Option<File>,
    pub stub_dirs: Vec<PathBuf>,
    pub stub_dirs_by_id: HashMap<String, PathBuf>,
    pub candidates: Vec<ExtensionCandidate>,
    pub pre_rejected_ids: Vec<String>,
}

/// A cryptographically verified startup extension ready for async `Extensions.loadUnpacked`.
#[derive(Clone, Debug)]
pub struct VerifiedExtension {
    pub id: String,
    pub sha256: String,
    /// Original immutable user-approved extension directory (re-hashed on reload).
    pub dir: PathBuf,
    /// Directory passed to Chromium `Extensions.loadUnpacked` — either `dir` directly, or a
    /// private per-PID runtime mirror inside `stub_root` whose `manifest.json` has disallowed
    /// permissions removed so Chromium C++ never grants them.
    pub load_dir: PathBuf,
    pub manifest: ExtensionManifest,
}

/// Outcome of background parallel SHA-256 verification for all `--extension` candidates.
#[derive(Clone, Debug, Default)]
pub struct StartupExtensions {
    pub verified: Vec<VerifiedExtension>,
    pub rejected_ids: Vec<String>,
}

pub fn parse_spec(raw: &str) -> Option<ExtensionCandidate> {
    let (id, rest) = raw.split_once(':')?;
    let (sha, dir_str) = rest.split_once(':')?;
    if !is_valid_ext_id(id) || !is_hex_sha256(sha) || dir_str.is_empty() {
        return None;
    }
    Some(ExtensionCandidate {
        id: id.to_owned(),
        sha256: sha.to_ascii_lowercase(),
        dir: PathBuf::from(dir_str),
    })
}

/// Fast (<1 ms) pre-CEF preparation: reads only each candidate's `manifest.json` (MV3, key -> id,
/// and no disallowed required permissions) and emits a 100-byte inert stub manifest (0 perms,
/// 0 scripts, 0 DNR) in a comma-free user-only directory for `--disable-extensions-except`.
pub fn prepare_startup_stubs(specs: &[String], profile_root: &Path) -> PreparedStartup {
    sweep_stale_stubs(profile_root, false);
    if let Some(fallback_parent) = comma_fallback_parent()
        && fallback_parent != profile_root
    {
        sweep_stale_stubs(&fallback_parent, true);
    }
    let parsed: Vec<ExtensionCandidate> = specs.iter().filter_map(|s| parse_spec(s)).collect();
    if parsed.is_empty() {
        return PreparedStartup::default();
    }
    // Chromium splits `--disable-extensions-except` on commas; if `profile_root` contains a comma,
    // pick a user-owned comma-free parent (never rely on profile-overwritten `TMP` on Windows, and
    // create an atomic non-predictable `0o700` dir on Unix; fail closed if unavailable).
    let base_parent = if profile_root.to_string_lossy().contains(',') {
        match comma_fallback_parent() {
            Some(p) => p,
            None => {
                return PreparedStartup {
                    pre_rejected_ids: parsed.into_iter().map(|c| c.id).collect(),
                    ..PreparedStartup::default()
                };
            }
        }
    } else {
        profile_root.to_path_buf()
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stub_root = base_parent.join(format!("{STUB_PREFIX}{}-{nonce:x}", std::process::id()));
    if stub_root.to_string_lossy().contains(',') || create_dir_user_only(&stub_root).is_err() {
        return PreparedStartup {
            pre_rejected_ids: parsed.into_iter().map(|c| c.id).collect(),
            ..PreparedStartup::default()
        };
    }
    let stub_lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(stub_root.join(".lock"))
        .ok()
        .and_then(|f| f.try_lock().ok().map(|()| f));
    let mut out = PreparedStartup::default();
    for cand in parsed {
        let Some((version, key)) = read_mv3_stub_fields(&cand.dir, &cand.id) else {
            out.pre_rejected_ids.push(cand.id);
            continue;
        };
        let stub_dir = stub_root.join(&cand.id);
        if create_dir_user_only(&stub_dir).is_err() {
            out.pre_rejected_ids.push(cand.id);
            continue;
        }
        let stub = json!({
            "manifest_version": 3,
            "name": "_",
            "version": version,
            "key": key,
        });
        if std::fs::write(stub_dir.join("manifest.json"), stub.to_string()).is_err() {
            out.pre_rejected_ids.push(cand.id);
            continue;
        }
        out.stub_dirs.push(stub_dir.clone());
        out.stub_dirs_by_id.insert(cand.id.clone(), stub_dir);
        out.candidates.push(cand);
    }
    if out.stub_dirs.is_empty() {
        drop(stub_lock);
        let _ = std::fs::remove_dir_all(&stub_root);
    } else {
        out.stub_root = Some(stub_root);
        out.stub_lock = stub_lock;
    }
    out
}

fn comma_fallback_parent() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| !p.to_string_lossy().contains(','))
    }
    #[cfg(not(windows))]
    {
        let p = std::env::temp_dir();
        (!p.to_string_lossy().contains(',')).then_some(p)
    }
}

/// Removes the engine's temporary inert-stub directory on shutdown (called after `cef::shutdown()`).
pub fn cleanup_stub_root(stub_root: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(stub_root)
        && !is_reparse_or_symlink(&meta)
    {
        let _ = std::fs::remove_dir_all(stub_root);
    }
}

/// Removes one staged `_rt/<ext_id>-<seq>` runtime mirror directory on uninstall or failed verify.
pub fn cleanup_staged_dir(staged_dir: &Path) {
    if is_real_dir(staged_dir) {
        let _ = std::fs::remove_dir_all(staged_dir);
    }
}

/// Sweeps any leftover `.ext-exempt-<pid>` stub folders from earlier crashed engine processes.
fn sweep_stale_stubs(parent: &Path, is_shared_parent: bool) {
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    let my_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(pid_part) = name.strip_prefix(STUB_PREFIX) else { continue };
        let pid_str = pid_part.split('-').next().unwrap_or(pid_part);
        let path = entry.path();
        if !pid_str.parse::<u32>().ok().is_some_and(|p| p != my_pid) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.is_dir() || is_reparse_or_symlink(&meta) {
            continue;
        }
        if is_shared_parent {
            let lock_path = path.join(".lock");
            let can_remove = match std::fs::symlink_metadata(&lock_path) {
                Ok(lm) if lm.is_file() && !is_reparse_or_symlink(&lm) => {
                    OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(&lock_path)
                        .is_ok_and(|f| f.try_lock().is_ok())
                }
                Ok(_) => false,
                Err(_) => meta
                    .modified()
                    .ok()
                    .and_then(|m| m.elapsed().ok())
                    .is_some_and(|age| age > std::time::Duration::from_secs(3600)),
            };
            if !can_remove {
                continue;
            }
        }
        let _ = std::fs::remove_dir_all(path);
    }
}

fn read_mv3_stub_fields(dir: &Path, expected_id: &str) -> Option<(String, String)> {
    if !is_real_dir(dir) {
        return None;
    }
    let bytes = read_regular_file_bounded(&dir.join("manifest.json"), MAX_MANIFEST_BYTES)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let val: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let obj = val.as_object()?;
    if obj.get("manifest_version")?.as_u64()? != 3 || obj.get("theme").is_some_and(|v| !v.is_null()) {
        return None;
    }
    let perms = checked_string_array(obj.get("permissions"))?;
    if perms.iter().any(|p| DISALLOWED_REQUIRED_PERMS.contains(&p.as_str())) {
        return None;
    }
    let _hosts = checked_string_array(obj.get("host_permissions"))?;
    let version = obj.get("version")?.as_str()?.to_owned();
    let key = obj.get("key")?.as_str()?.trim().to_owned();
    (derive_id_from_key_b64(&key).as_deref() == Some(expected_id)).then_some((version, key))
}

/// Cryptographically verifies all startup candidates in parallel (per-file hardware SHA-256),
/// parsing each manifest directly from the exact hashed `manifest.json` bytes (zero re-read) and
/// staging a sanitized runtime mirror when stripped native permissions are declared.
pub fn verify_candidates_parallel(
    candidates: Vec<ExtensionCandidate>,
    stub_root: Option<&Path>,
) -> StartupExtensions {
    let mut out = StartupExtensions::default();
    for cand in candidates {
        if let Some((manifest, load_dir)) =
            verify_extension_dir_and_stage(&cand.dir, &cand.id, &cand.sha256, stub_root)
        {
            out.verified.push(VerifiedExtension {
                id: cand.id,
                sha256: cand.sha256,
                dir: cand.dir,
                load_dir,
                manifest,
            });
        } else {
            out.rejected_ids.push(cand.id);
        }
    }
    out
}

/// Verifies `dir` against `expected_id` and `expected_sha256`, parses `ExtensionManifest` from
/// the exact hashed `manifest.json` bytes, and stages an inode-isolated runtime mirror under
/// `<stub_root>/_rt/<expected_id>-<seq>` when stripped native permissions or keys are present.
pub fn verify_extension_dir_and_stage(
    dir: &Path,
    expected_id: &str,
    expected_sha256: &str,
    stub_root: Option<&Path>,
) -> Option<(ExtensionManifest, PathBuf)> {
    let manifest_bytes = verify_extension_dir_bytes(dir, expected_id, expected_sha256)?;
    let manifest = ExtensionManifest::from_verified_bytes(dir, &manifest_bytes)?;
    let (needs_strip, stripped_bytes) = strip_disallowed_perms_from_manifest(&manifest_bytes)?;
    if !needs_strip {
        return Some((manifest, dir.to_path_buf()));
    }
    let rt_root = stub_root?.join("_rt");
    let staged = stage_sanitized_mirror(dir, &rt_root, expected_id, expected_sha256, &stripped_bytes)?;
    Some((manifest, staged))
}

fn stage_sanitized_mirror(
    src_root: &Path,
    rt_root: &Path,
    ext_id: &str,
    expected_sha256: &str,
    stripped_manifest: &[u8],
) -> Option<PathBuf> {
    if !is_valid_ext_id(ext_id) {
        return None;
    }
    std::fs::create_dir_all(rt_root).ok()?;
    if !is_real_dir(rt_root) {
        return None;
    }
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let dst = rt_root.join(format!("{ext_id}-{seq}"));
    if std::fs::symlink_metadata(&dst).is_ok() {
        return None;
    }
    if copy_dir_safe(src_root, &dst).is_err() {
        let _ = std::fs::remove_dir_all(&dst);
        return None;
    }
    // Re-hash the private inode-isolated copy BEFORE replacing `manifest.json` so no concurrent
    // write to `src_root` can slip unverified bytes into the staged tree.
    let Some((staged_digest, _)) = extension_tree_digest_and_manifest(&dst) else {
        let _ = std::fs::remove_dir_all(&dst);
        return None;
    };
    if !constant_time_eq(staged_digest.as_bytes(), expected_sha256.to_ascii_lowercase().as_bytes())
        || std::fs::write(dst.join("manifest.json"), stripped_manifest).is_err()
    {
        let _ = std::fs::remove_dir_all(&dst);
        return None;
    }
    Some(dst)
}

pub(super) fn ext_json_path(storage_dir: Option<&Path>, ext_id: &str) -> Option<PathBuf> {
    is_valid_ext_id(ext_id).then_some(())?;
    Some(storage_dir?.join(format!("{ext_id}.json")))
}

pub(super) fn delete_ext_json(storage_dir: Option<&Path>, ext_id: &str) {
    if let Some(path) = ext_json_path(storage_dir, ext_id)
        && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && !is_reparse_or_symlink(&m))
    {
        let _ = std::fs::remove_file(path);
    }
}

pub(super) fn write_ext_json_atomic(
    storage_dir: Option<&Path>,
    ext_id: &str,
    bytes: &[u8],
    max_bytes: usize,
) {
    let Some(dir) = storage_dir else { return };
    let Some(path) = ext_json_path(Some(dir), ext_id) else { return };
    if bytes.len() > max_bytes || std::fs::create_dir_all(dir).is_err() || !is_real_dir(dir) {
        return;
    }
    let tmp = dir.join(format!("{ext_id}.json.tmp.{}", std::process::id()));
    if std::fs::symlink_metadata(&tmp).is_ok_and(|m| is_reparse_or_symlink(&m)) {
        return;
    }
    if std::fs::write(&tmp, bytes).is_ok() {
        if std::fs::symlink_metadata(&path).is_ok_and(|m| is_reparse_or_symlink(&m))
            || std::fs::rename(&tmp, &path).is_err()
        {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}
