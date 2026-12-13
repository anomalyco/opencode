//! Persistent `ready-*` staging receipts (`staged-linux.json`), installed identity receipts
//! (`installed-linux.json` + legacy `installed-appimage.json` fallback), `apply-error.json`,
//! same-volume staging root selection, and dead-PID workspace sweeping.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::dirfd::{self, VerifiedDir};
use crate::engine;

const STAGED_RECEIPT: &str = "staged-linux.json";
const INSTALLED_RECEIPT: &str = "installed-linux.json";
const LEGACY_INSTALLED_RECEIPT: &str = "installed-appimage.json";
const APPLY_ERROR_RECEIPT: &str = "apply-error.json";

/// O(1) file identity recorded immediately after full AppImage verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StagedMeta {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub ctime_nsec: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StagedKind {
    #[default]
    AppImage,
    Unpacked,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StagedLinux {
    #[serde(default)]
    pub kind: StagedKind,
    pub version: String,
    pub sha256: String,
    pub dir: String,
    pub payload: String,
    /// Optional target-volume staging root (e.g. `<dest_parent>/.opencode-rune.updates-<uid>`)
    /// when `updates` is on a different volume or mounted `noexec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub ctime_nsec: i64,
    #[serde(default)]
    pub needs_extract_and_run: bool,
}

impl StagedLinux {
    pub fn meta(&self) -> StagedMeta {
        StagedMeta {
            dev: self.dev,
            ino: self.ino,
            size: self.size,
            ctime_nsec: self.ctime_nsec,
        }
    }

    pub fn ready_dir(&self, updates: &Path) -> Option<PathBuf> {
        let uid = dirfd::effective_uid();
        match self.root.as_deref() {
            None => Some(updates.join(&self.dir)),
            Some(root) => {
                let root_path = Path::new(root);
                (root_path.is_absolute() && is_private_owned_dir(root_path, uid))
                    .then(|| root_path.join(&self.dir))
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InstalledLinux {
    pub version: String,
    pub sha256: String,
    pub dev: u64,
    pub ino: u64,
}

#[derive(Deserialize, Serialize)]
struct ApplyError {
    version: String,
    message: String,
}

pub fn file_id(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

pub fn file_dev(path: &Path) -> Option<u64> {
    fs::metadata(path).ok().map(|m| m.dev())
}

pub fn is_private_owned_dir(path: &Path, expected_uid: u32) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        !m.file_type().is_symlink()
            && m.is_dir()
            && (m.mode() & 0o777) == 0o700
            && m.uid() == expected_uid
    })
}

pub fn ensure_private_dir(path: &Path, expected_uid: u32) -> Result<(), String> {
    if fs::symlink_metadata(path).is_err() {
        fs::create_dir_all(path).map_err(|e| format!("could not create {}: {e}", path.display()))?;
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{} is not a real directory", path.display()));
    }
    if meta.uid() != expected_uid {
        return Err(format!("{} is not owned by the current user", path.display()));
    }
    fs::set_permissions(path, Permissions::from_mode(0o700))
        .map_err(|e| format!("could not set 0700 on {}: {e}", path.display()))?;
    Ok(())
}

/// Name of the hidden target-volume staging root inside `dest_parent` when `updates` lives on a
/// different filesystem or a `noexec` mount.
pub fn target_volume_root_name(uid: u32) -> String {
    format!(".opencode-rune.updates-{uid}")
}

/// Picks the staging root for `dest_parent`:
/// - Uses `updates_dir` when `stat(dest_parent).st_dev == stat(updates_dir).st_dev` AND
///   `updates_dir` is NOT mounted `ST_NOEXEC`.
/// - Otherwise creates/verifies `<dest_parent>/.opencode-rune.updates-<uid>/` (`0700`) strictly
///   through the pinned `VerifiedDir` of `dest_parent` so `RENAME_EXCHANGE` stays O(1) same-volume.
pub fn choose_stage_root(
    updates_dir: &Path,
    dest_parent: &Path,
    expected_parent: (u64, u64),
    expected_uid: u32,
) -> Result<PathBuf, String> {
    let dir = VerifiedDir::open_pinned(dest_parent, expected_parent, expected_uid)?;
    if ensure_private_dir(updates_dir, expected_uid).is_ok()
        && file_dev(updates_dir) == Some(expected_parent.0)
        && !dirfd::path_is_noexec(updates_dir)
    {
        return Ok(updates_dir.to_path_buf());
    }
    let sub_name_str = target_volume_root_name(expected_uid);
    let sub_name = dirfd::entry_name_cstring(OsStr::new(&sub_name_str), "stage root name")?;
    let _sub = dir.ensure_private_subdir(&sub_name, expected_uid)?;
    Ok(dest_parent.join(sub_name_str))
}

/// Creates a private `0700` `stage-<label>-<pid>-<seq>/` directory under `root`.
pub fn create_stage_dir(root: &Path, label: &str, seq: u64) -> Result<PathBuf, String> {
    let uid = dirfd::effective_uid();
    ensure_private_dir(root, uid)?;
    let safe: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .take(48)
        .collect();
    let safe = if safe.is_empty() { "release" } else { safe.as_str() };
    let dir = root.join(format!("stage-{safe}-{}-{seq}", std::process::id()));
    let mut b = DirBuilder::new();
    b.mode(0o700);
    b.create(&dir).map_err(|e| format!("could not create stage dir: {e}"))?;
    fs::set_permissions(&dir, Permissions::from_mode(0o700))
        .map_err(|e| format!("could not secure stage dir: {e}"))?;
    Ok(dir)
}

/// O(1) verification of a `0700` `ready-*` directory and its staged payload against `expected`.
pub fn verify_ready_meta(
    ready_dir: &Path,
    payload_name: &str,
    expected: StagedMeta,
    expected_uid: u32,
) -> Result<(), String> {
    let dir = VerifiedDir::open_private_0700(ready_dir, expected_uid)?;
    let cname = dirfd::entry_name_cstring(OsStr::new(payload_name), "staged payload")?;
    let st = dir
        .stat_entry(&cname)
        .map_err(|e| format!("could not inspect staged payload: {e}"))?;
    if !st.is_regular {
        return Err("staged payload is not a regular file".into());
    }
    if st.uid != expected_uid {
        return Err("staged payload is owned by another user".into());
    }
    let actual = StagedMeta {
        dev: st.dev,
        ino: st.ino,
        size: st.size,
        ctime_nsec: st.ctime_nsec,
    };
    if actual != expected {
        return Err("staged payload inode, size, or ctime changed since verification".into());
    }
    Ok(())
}

/// O(1) verification of a `0700` `ready-*` directory containing a staged unpacked tree
/// (`ready_dir/<subdir>/bin/<bin_name>` + `install.json`) against `expected`.
pub fn verify_ready_unpacked(
    ready_dir: &Path,
    subdir: &str,
    bin_name: &str,
    expected: StagedMeta,
    expected_uid: u32,
) -> Result<(), String> {
    let dir = VerifiedDir::open_private_0700(ready_dir, expected_uid)?;
    let sub_c = dirfd::entry_name_cstring(OsStr::new(subdir), "staged unpacked dir")?;
    let sub_dir = dir.open_subdir(&sub_c, expected_uid)?;
    let receipt_st = sub_dir
        .stat_entry(c"install.json")
        .map_err(|e| format!("staged install.json missing: {e}"))?;
    if !receipt_st.is_regular || (expected_uid != 0 && receipt_st.uid != expected_uid) {
        return Err("staged install.json is not a user-owned regular file".into());
    }
    let bin_dir = sub_dir.open_subdir(c"bin", expected_uid)?;
    let bin_c = dirfd::entry_name_cstring(OsStr::new(bin_name), "staged binary")?;
    let st = bin_dir
        .stat_entry(&bin_c)
        .map_err(|e| format!("could not inspect staged binary: {e}"))?;
    if !st.is_regular {
        return Err("staged binary is not a regular file".into());
    }
    if expected_uid != 0 && st.uid != expected_uid {
        return Err("staged binary is owned by another user".into());
    }
    let actual = StagedMeta {
        dev: st.dev,
        ino: st.ino,
        size: st.size,
        ctime_nsec: st.ctime_nsec,
    };
    if actual != expected {
        return Err("staged binary inode, size, or ctime changed since verification".into());
    }
    Ok(())
}

/// Stats `ready_dir/<subdir>/bin/<bin_name>` through pinned non-symlink directory descriptors.
pub fn stat_staged_unpacked_bin(
    ready_dir: &Path,
    subdir: &str,
    bin_name: &str,
) -> Result<StagedMeta, String> {
    let uid = dirfd::effective_uid();
    let dir = VerifiedDir::open_private_0700(ready_dir, uid)?;
    let sub_c = dirfd::entry_name_cstring(OsStr::new(subdir), "staged unpacked dir")?;
    let sub_dir = dir.open_subdir(&sub_c, uid)?;
    let bin_dir = sub_dir.open_subdir(c"bin", uid)?;
    let bin_c = dirfd::entry_name_cstring(OsStr::new(bin_name), "staged binary")?;
    let st = bin_dir
        .stat_entry(&bin_c)
        .map_err(|e| format!("could not stat staged binary: {e}"))?;
    if !st.is_regular || (uid != 0 && st.uid != uid) {
        return Err("staged binary is not a user-owned regular file".into());
    }
    Ok(StagedMeta {
        dev: st.dev,
        ino: st.ino,
        size: st.size,
        ctime_nsec: st.ctime_nsec,
    })
}

/// Appends a single stage telemetry line (e.g. delta/CoW reuse metrics) to `updates/apply.log`.
pub fn append_stage_log(updates: &Path, line: &str) {
    fs::create_dir_all(updates).ok();
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(updates.join("apply.log")) {
        writeln!(f, "[pid {}] stage: {line}", std::process::id()).ok();
    }
}

pub fn stat_staged_payload(ready_dir: &Path, payload_name: &str) -> Result<StagedMeta, String> {
    let uid = dirfd::effective_uid();
    let dir = VerifiedDir::open_private_0700(ready_dir, uid)?;
    let cname = dirfd::entry_name_cstring(OsStr::new(payload_name), "staged payload")?;
    let st = dir
        .stat_entry(&cname)
        .map_err(|e| format!("could not stat staged payload: {e}"))?;
    if !st.is_regular || st.uid != uid {
        return Err("staged payload is not a user-owned regular file".into());
    }
    Ok(StagedMeta {
        dev: st.dev,
        ino: st.ino,
        size: st.size,
        ctime_nsec: st.ctime_nsec,
    })
}

fn is_valid_ready_dir_name(name: &str, sha256: &str) -> bool {
    let Some(rest) = name.strip_prefix("ready-") else { return false };
    let Some(tail) = rest.strip_prefix(sha256).and_then(|s| s.strip_prefix('-')) else {
        return false;
    };
    parse_pid_prefix(tail).is_some()
        && !name.contains(['/', '\\', '\0', ':'])
        && !name.contains("..")
}

fn parse_pid_prefix(rest: &str) -> Option<u32> {
    rest.split_once('-')?.0.parse().ok()
}

fn parse_stage_pid(rest: &str) -> Option<u32> {
    let (prefix, _seq) = rest.rsplit_once('-')?;
    let (_, pid) = prefix.rsplit_once('-')?;
    pid.parse().ok()
}

fn parse_ready_pid(rest: &str) -> Option<u32> {
    let (_, tail) = rest.split_once('-')?;
    parse_pid_prefix(tail)
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    if Path::new("/proc/self").exists() {
        Path::new(&format!("/proc/{pid}")).exists()
    } else {
        false
    }
}

fn write_json_atomic(
    updates: &Path,
    filename: &str,
    tmp_prefix: &str,
    bytes: &[u8],
) -> Result<(), String> {
    fs::create_dir_all(updates).map_err(|e| format!("could not create update dir: {e}"))?;
    let tmp = updates.join(format!("{tmp_prefix}-{}", std::process::id()));
    if let Err(e) = fs::write(&tmp, bytes) {
        fs::remove_file(&tmp).ok();
        return Err(format!("could not write {filename}: {e}"));
    }
    if let Err(e) = fs::rename(&tmp, updates.join(filename)) {
        fs::remove_file(&tmp).ok();
        return Err(format!("could not persist {filename}: {e}"));
    }
    Ok(())
}

pub fn read_staged_receipt(updates: &Path) -> Option<StagedLinux> {
    let text = fs::read_to_string(updates.join(STAGED_RECEIPT)).ok()?;
    let r: StagedLinux = serde_json::from_str(&text).ok()?;
    let valid_payload = !r.payload.is_empty()
        && !r.payload.contains(['/', '\\', '\0'])
        && r.payload != "."
        && r.payload != "..";
    (r.sha256.len() == 64 && valid_payload && is_valid_ready_dir_name(&r.dir, &r.sha256))
        .then_some(r)
}

pub fn write_staged_receipt(updates: &Path, receipt: &StagedLinux) -> Result<(), String> {
    let json = serde_json::to_vec(receipt)
        .map_err(|e| format!("could not encode {STAGED_RECEIPT}: {e}"))?;
    write_json_atomic(updates, STAGED_RECEIPT, "staged-linux.tmp", &json)
}

pub fn clear_staged_receipt(updates: &Path) {
    fs::remove_file(updates.join(STAGED_RECEIPT)).ok();
}

pub fn read_installed_receipt(updates: &Path) -> Option<InstalledLinux> {
    for name in [INSTALLED_RECEIPT, LEGACY_INSTALLED_RECEIPT] {
        let Ok(text) = fs::read_to_string(updates.join(name)) else { continue };
        if let Ok(r) = serde_json::from_str::<InstalledLinux>(&text)
            && r.sha256.len() == 64
        {
            return Some(r);
        }
    }
    None
}

pub fn write_installed_receipt(updates: &Path, placed: &Path, version: &str, sha256: &str) {
    let Some((dev, ino)) = file_id(placed) else { return };
    let Ok(json) = serde_json::to_vec(&InstalledLinux {
        version: version.to_owned(),
        sha256: sha256.to_owned(),
        dev,
        ino,
    }) else {
        return;
    };
    write_json_atomic(updates, INSTALLED_RECEIPT, "installed-linux.tmp", &json).ok();
    fs::remove_file(updates.join(LEGACY_INSTALLED_RECEIPT)).ok();
}

pub fn sync_installed_receipt(updates: &Path, appimage: &Path, running_version: &str) {
    let Some(r) = read_installed_receipt(updates) else { return };
    if file_id(appimage) == Some((r.dev, r.ino)) {
        if r.version == running_version {
            engine::record_installed(&r.version, &r.sha256);
        }
    } else {
        fs::remove_file(updates.join(INSTALLED_RECEIPT)).ok();
        fs::remove_file(updates.join(LEGACY_INSTALLED_RECEIPT)).ok();
        if engine::read_installed_sha(&r.version).as_deref() == Some(r.sha256.as_str()) {
            opencode_platform::storage::write_json(
                engine::NAMESPACE,
                "rune.installedRelease",
                &serde_json::Value::Null,
            );
        }
    }
}

pub fn record_apply_failure(updates: &Path, version: &str, message: &str) {
    let Ok(json) = serde_json::to_vec(&ApplyError {
        version: version.to_owned(),
        message: message.to_owned(),
    }) else {
        return;
    };
    write_json_atomic(updates, APPLY_ERROR_RECEIPT, "apply-error.tmp", &json).ok();
}

pub fn clear_apply_failure(updates: &Path) {
    fs::remove_file(updates.join(APPLY_ERROR_RECEIPT)).ok();
}

pub fn take_apply_failure(updates: &Path) -> Option<String> {
    let path = updates.join(APPLY_ERROR_RECEIPT);
    let text = fs::read_to_string(&path).ok()?;
    fs::remove_file(&path).ok();
    let r: ApplyError = serde_json::from_str(&text).ok()?;
    Some(format!("Could not install {}: {}", r.version, r.message))
}

/// Removes dead-PID `stage-*` and orphaned `ready-*` directories inside `stage_root` while
/// preserving the single active `ready-*` directory referenced by `staged-linux.json`.
pub fn sweep_old_stages(stage_root: &Path, updates_dir: &Path) {
    let is_real_dir =
        fs::symlink_metadata(stage_root).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir());
    if !is_real_dir {
        return;
    }
    let active_ready = read_staged_receipt(updates_dir).and_then(|r| {
        let dir = r.ready_dir(updates_dir)?;
        (dir.parent() == Some(stage_root)).then_some(r.dir)
    });
    let Ok(entries) = fs::read_dir(stage_root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if !entry.file_type().is_ok_and(|ft| ft.is_dir() && !ft.is_symlink()) {
            continue;
        }
        let sweep = if let Some(rest) = name_str.strip_prefix("stage-") {
            !parse_stage_pid(rest).is_some_and(pid_alive)
        } else if let Some(rest) = name_str.strip_prefix("ready-") {
            active_ready.as_deref() != Some(name_str)
                && !parse_ready_pid(rest).is_some_and(pid_alive)
        } else {
            false
        };
        if sweep {
            fs::remove_dir_all(entry.path()).ok();
        }
    }
}

/// Removes dead-PID sibling swap temp/rollback files beside `appimage` strictly through its
/// pinned `VerifiedDir`, never following symlinks or touching active processes' files.
pub fn sweep_swap_leftovers(appimage: &Path, expected_parent: (u64, u64)) {
    let Some(parent) = appimage.parent().filter(|p| !p.as_os_str().is_empty()) else { return };
    let Some(name) = appimage.file_name().and_then(|n| n.to_str()) else { return };
    let uid = dirfd::effective_uid();
    let Ok(dir) = VerifiedDir::open_pinned(parent, expected_parent, uid) else { return };
    let Ok(entries) = fs::read_dir(parent) else { return };
    let update_prefix = format!(".{name}.update-");
    let rollback_prefix = format!(".{name}.rollback-");
    for entry in entries.flatten() {
        let n = entry.file_name();
        let Some(s) = n.to_str() else { continue };
        let pid = s
            .strip_prefix(&update_prefix)
            .and_then(|r| r.strip_suffix(".tmp"))
            .and_then(|r| r.split_once('-').map(|(p, _)| p).unwrap_or(r).parse::<u32>().ok())
            .or_else(|| {
                s.strip_prefix(&rollback_prefix)
                    .and_then(|r| r.strip_suffix(".bak"))
                    .and_then(|r| r.parse::<u32>().ok())
            });
        if !pid.is_some_and(|p| !pid_alive(p)) {
            continue;
        }
        let Ok(c_name) = dirfd::entry_name_cstring(&n, "swap leftover") else { continue };
        if let Ok(st) = dir.stat_entry(&c_name)
            && (uid == 0 || st.uid == uid)
        {
            if st.is_regular {
                dir.unlink_entry(&c_name).ok();
            } else if st.is_dir {
                fs::remove_dir_all(entry.path()).ok();
            }
        }
    }
}