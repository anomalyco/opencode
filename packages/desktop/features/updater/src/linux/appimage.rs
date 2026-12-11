//! Writable Linux AppImage helpers: ownership/writability probe, private staging directory,
//! `--appimage-extract-and-run --version` verification, single-pass SHA-256 verified atomic swap
//! via a sibling temp file, detached post-exit relaunch, receipt sync, and stale file sweeping.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, Permissions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::dirfd::{self, VerifiedDir};
use crate::engine;
use crate::feed;

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

const INSTALLED_RECEIPT: &str = "installed-appimage.json";
const VERIFY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_VERIFY_STDOUT: u64 = 4096;
const MAX_SYMLINK_HOPS: usize = 16;

/// Detached POSIX shell helper spawned by [`spawn_relaunch_helper`].
///
/// Waits up to 10 seconds for the exiting process to release the profile and exit, then replaces
/// itself with the atomically swapped AppImage and filtered launch arguments.
const RELAUNCH_HELPER_SCRIPT: &str = r#"pid="$1"
shift
i=0
while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 200 ]; do
    sleep 0.05
    i=$((i + 1))
done
exec "$@"
"#;

enum PathStep {
    Root,
    Parent,
    Normal(OsString),
}

fn path_steps(path: &Path) -> Result<Vec<PathStep>, String> {
    let mut steps = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => steps.push(PathStep::Root),
            Component::CurDir => {}
            Component::ParentDir => steps.push(PathStep::Parent),
            Component::Normal(seg) => steps.push(PathStep::Normal(seg.to_os_string())),
            Component::Prefix(_) => {
                return Err(format!("unsupported path prefix in {}", path.display()));
            }
        }
    }
    Ok(steps)
}

/// Verifies an ancestor directory strictly above the AppImage's parent directory. Rejects
/// non-directories, directories writable by group or others without the sticky bit (`0o1000`),
/// and directories owned by a different non-root user.
fn check_ancestor_meta(
    path: &Path,
    meta: &fs::Metadata,
    expected_uid: u32,
) -> Result<(), String> {
    if !meta.file_type().is_dir() {
        return Err(format!("ancestor {} is not a directory", path.display()));
    }
    let mode = meta.mode();
    if mode & 0o022 != 0 && mode & 0o1000 == 0 {
        return Err(format!(
            "ancestor {} is writable by group or others without sticky bit",
            path.display()
        ));
    }
    if meta.uid() != 0 && meta.uid() != expected_uid {
        return Err(format!("ancestor {} is owned by another user", path.display()));
    }
    Ok(())
}

/// Verifies the immediate parent directory of the AppImage: must be a real (non-symlink)
/// directory, never group- or world-writable, and owned by `expected_uid`.
fn check_parent_meta(
    parent: &Path,
    meta: &fs::Metadata,
    expected_uid: u32,
) -> Result<(u64, u64), String> {
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!("{} is not a real directory", parent.display()));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!("{} is writable by group or others", parent.display()));
    }
    if meta.uid() != expected_uid {
        return Err(format!("{} is owned by another user", parent.display()));
    }
    Ok((meta.dev(), meta.ino()))
}

/// Verifies that `parent` is a real (non-symlink), non-group/world-writable directory owned by
/// `expected_uid`, and walks every ancestor directory from `parent` up to `/` via
/// `symlink_metadata` (resolving any ancestor symlinks step-by-step with a hop limit so symlink
/// ancestors cannot point into untrusted directories). Rejects any ancestor directory writable by
/// group or others without the sticky bit (`0o1000`) or owned by a different non-root user.
/// Returns `parent`'s `(dev, ino)` so callers can pin and verify the exact same directory handle
/// before `renameat(2)`.
pub(super) fn check_parent_dir(parent: &Path, expected_uid: u32) -> Result<(u64, u64), String> {
    if !parent.is_absolute()
        || parent.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(format!("{} is not a normalized absolute directory", parent.display()));
    }
    let root = Path::new("/");
    let root_meta =
        fs::symlink_metadata(root).map_err(|e| format!("cannot inspect /: {e}"))?;
    if parent == root {
        return check_parent_meta(root, &root_meta, expected_uid);
    }
    if root_meta.file_type().is_symlink() {
        return Err("/ is a symlink".into());
    }
    check_ancestor_meta(root, &root_meta, expected_uid)?;

    let mut queue: VecDeque<PathStep> = path_steps(parent)?.into();
    if matches!(queue.front(), Some(PathStep::Root)) {
        queue.pop_front();
    }
    if queue.is_empty() {
        return check_parent_meta(root, &root_meta, expected_uid);
    }

    let mut cur = PathBuf::from("/");
    let mut hops: usize = 0;

    while let Some(step) = queue.pop_front() {
        match step {
            PathStep::Root => {
                cur = PathBuf::from("/");
                let meta = fs::symlink_metadata(&cur)
                    .map_err(|e| format!("cannot inspect /: {e}"))?;
                if meta.file_type().is_symlink() {
                    return Err("/ is a symlink".into());
                }
                check_ancestor_meta(&cur, &meta, expected_uid)?;
            }
            PathStep::Parent => {
                cur.pop();
            }
            PathStep::Normal(seg) => {
                let next = cur.join(&seg);
                let meta = fs::symlink_metadata(&next)
                    .map_err(|e| format!("cannot inspect {}: {e}", next.display()))?;
                if queue.is_empty() {
                    let resolved_id = check_parent_meta(&next, &meta, expected_uid)?;
                    if hops > 0 {
                        let direct_meta = fs::symlink_metadata(parent).map_err(|e| {
                            format!("cannot inspect {}: {e}", parent.display())
                        })?;
                        if direct_meta.file_type().is_symlink()
                            || (direct_meta.dev(), direct_meta.ino()) != resolved_id
                        {
                            return Err(format!(
                                "{} changed during verification",
                                parent.display()
                            ));
                        }
                    }
                    return Ok(resolved_id);
                }
                if meta.file_type().is_symlink() {
                    if meta.uid() != 0 && meta.uid() != expected_uid {
                        return Err(format!(
                            "ancestor symlink {} is owned by another user",
                            next.display()
                        ));
                    }
                    hops += 1;
                    if hops > MAX_SYMLINK_HOPS {
                        return Err(format!(
                            "too many symlinks resolving ancestors of {}",
                            parent.display()
                        ));
                    }
                    let target = fs::read_link(&next).map_err(|e| {
                        format!("cannot read ancestor symlink {}: {e}", next.display())
                    })?;
                    let target_steps = path_steps(&target)?;
                    for tstep in target_steps.into_iter().rev() {
                        queue.push_front(tstep);
                    }
                    continue;
                }
                check_ancestor_meta(&next, &meta, expected_uid)?;
                cur = next;
            }
        }
    }

    Err(format!("{} did not resolve to a directory", parent.display()))
}

/// Verifies that `path` is a regular (non-symlink) AppImage file in a real, non-group/world-
/// writable parent directory owned by this process's effective user, with safe ancestor
/// directories up to `/`. Probes writability strictly through a pinned `dirfd` and returns the
/// verified parent directory's `(dev, ino)`.
pub(super) fn check_writable(path: &Path) -> Result<(u64, u64), String> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err("AppImage has no parent directory".into());
    };
    let file_name = path
        .file_name()
        .ok_or_else(|| "AppImage has no file name".to_owned())?;
    let dest_name = dirfd::entry_name_cstring(file_name, "AppImage file name")?;
    let uid = dirfd::effective_uid();
    let parent_id = check_parent_dir(parent, uid)?;
    let dir = VerifiedDir::open_pinned(parent, parent_id, uid)?;
    let meta = dir
        .stat_entry(&dest_name)
        .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
    if !meta.is_regular {
        return Err("AppImage path is not a regular file".into());
    }
    if uid != 0 && meta.uid != uid {
        return Err(format!("{} is owned by another user", path.display()));
    }
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe_str = format!(".opencode-rune-update-probe-{}-{seq}", std::process::id());
    let probe_name = dirfd::entry_name_cstring(OsStr::new(&probe_str), "probe file name")?;
    let probe_file = dir
        .create_new_file(&probe_name, 0o600)
        .map_err(|e| format!("{} is not writable ({e})", parent.display()))?;
    drop(probe_file);
    dir.unlink_entry(&probe_name).ok();
    dir.verify_pinned(parent, parent_id, uid)?;
    Ok(parent_id)
}

/// Creates a private `0700` staging directory `<root>/stage-<version>-<pid>-<seq>/`.
pub(super) fn create_stage_dir(root: &Path, version: &str) -> Result<PathBuf, String> {
    fs::create_dir_all(root).map_err(|e| format!("could not create update dir: {e}"))?;
    let safe_version: String = version
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .take(64)
        .collect();
    let label = if safe_version.is_empty() { "release" } else { safe_version.as_str() };
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = root.join(format!("stage-{label}-{}-{seq}", std::process::id()));
    let mut builder = DirBuilder::new();
    builder.mode(0o700);
    builder
        .create(&dir)
        .map_err(|e| format!("could not create stage dir: {e}"))?;
    fs::set_permissions(&dir, Permissions::from_mode(0o700))
        .map_err(|e| format!("could not secure stage dir: {e}"))?;
    Ok(dir)
}

/// Executes the staged AppImage with `--appimage-extract-and-run --version` (working without FUSE
/// 2/3) under a bounded timeout, asserting exit 0 and an exact expected version line.
pub(super) fn verify_version(
    staged: &Path,
    stage_dir: &Path,
    expected_version: &str,
    expected_channel: &str,
    allow_any_channel: bool,
) -> Result<(), String> {
    let mut cmd = Command::new(staged);
    cmd.args(["--appimage-extract-and-run", "--version"])
        .current_dir(stage_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    clear_appimage_env(&mut cmd);
    cmd.env_remove("APPIMAGE_EXIT_AFTER_INSTALL");
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not run staged AppImage --version: {e}"))?;
    let deadline = rune::time::Instant::now() + VERIFY_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(format!("staged AppImage --version exited with {status}"));
                }
                let mut raw = String::new();
                if let Some(stdout) = child.stdout.take() {
                    stdout.take(MAX_VERIFY_STDOUT).read_to_string(&mut raw).ok();
                }
                let reported = raw.trim();
                let expected = format!("opencode-rune {expected_version} ({expected_channel})");
                let matches = if allow_any_channel {
                    reported == expected
                        || reported.starts_with(&format!("opencode-rune {expected_version} ("))
                } else {
                    reported == expected
                };
                if !matches {
                    return Err(format!(
                        "staged AppImage reported '{reported}', expected '{expected}'"
                    ));
                }
                return Ok(());
            }
            Ok(None) if rune::time::Instant::now() >= deadline => {
                child.kill().ok();
                child.wait().ok();
                return Err("staged AppImage --version timed out".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                child.kill().ok();
                child.wait().ok();
                return Err(format!("failed waiting on staged AppImage --version: {e}"));
            }
        }
    }
}

/// Streams `staged` into a unique hidden sibling temp file strictly inside `dest`'s pinned
/// parent directory descriptor (`VerifiedDir`) while recomputing SHA-256 in one pass (TOCTOU-safe
/// and `EXDEV`-safe). Every metadata probe (`fstatat`), temp creation (`openat`), atomic swap
/// (`renameat`), directory flush (`fsync`), and error cleanup (`unlinkat`) operates directly on
/// the held verified directory handle so concurrent parent-path mutations cannot redirect any
/// write, rename, or unlink.
pub(super) fn swap_atomic(
    staged: &Path,
    dest: &Path,
    expected_sha256: &str,
    expected_parent: (u64, u64),
) -> Result<(), String> {
    let staged_meta = fs::symlink_metadata(staged)
        .map_err(|e| format!("staged AppImage is missing: {e}"))?;
    if staged_meta.file_type().is_symlink() || !staged_meta.file_type().is_file() {
        return Err("staged AppImage is not a regular file".into());
    }
    let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err("AppImage has no parent directory".into());
    };
    let dest_file_name = dest
        .file_name()
        .ok_or_else(|| "AppImage has no file name".to_owned())?;
    let dest_name = dirfd::entry_name_cstring(dest_file_name, "AppImage file name")?;
    let expected_uid = dirfd::effective_uid();
    let dir = VerifiedDir::open_pinned(parent, expected_parent, expected_uid)?;

    let dest_stat = dir
        .stat_entry(&dest_name)
        .map_err(|e| format!("target AppImage is missing: {e}"))?;
    if !dest_stat.is_regular {
        return Err("target AppImage is not a regular file".into());
    }
    if expected_uid != 0 && dest_stat.uid != expected_uid {
        return Err(format!("{} is owned by another user", dest.display()));
    }
    let target_mode = (dest_stat.mode & 0o755) | 0o700;

    let name_lossy = dest_file_name.to_string_lossy();
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name_str = format!(".{name_lossy}.update-{}-{seq}.tmp", std::process::id());
    let tmp_name = dirfd::entry_name_cstring(OsStr::new(&tmp_name_str), "sibling temp file name")?;
    let mut created_tmp = false;

    let result = (|| -> Result<(), String> {
        let mut src = File::open(staged)
            .map_err(|e| format!("could not open staged AppImage: {e}"))?;
        let mut dst = dir
            .create_new_file(&tmp_name, 0o600)
            .map_err(|e| {
                format!("could not create sibling temp file in {}: {e}", parent.display())
            })?;
        created_tmp = true;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = src
                .read(&mut buf)
                .map_err(|e| format!("could not read staged AppImage: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            dst.write_all(&buf[..n])
                .map_err(|e| format!("could not write sibling temp file: {e}"))?;
        }
        dst.set_permissions(Permissions::from_mode(target_mode))
            .map_err(|e| format!("could not set permissions on sibling temp file: {e}"))?;
        dst.sync_all()
            .map_err(|e| format!("could not flush sibling temp file: {e}"))?;
        drop(dst);
        drop(src);
        let actual_sha = engine::hex(&hasher.finalize());
        if actual_sha != expected_sha256 {
            return Err("staged AppImage SHA-256 mismatch before install".into());
        }
        dir.verify_pinned(parent, expected_parent, expected_uid)?;
        let current_dest = dir
            .stat_entry(&dest_name)
            .map_err(|e| format!("target AppImage disappeared before swap: {e}"))?;
        if !current_dest.is_regular {
            return Err("target AppImage is not a regular file".into());
        }
        if expected_uid != 0 && current_dest.uid != expected_uid {
            return Err(format!("{} is owned by another user", dest.display()));
        }
        dir.rename_entry(&tmp_name, &dest_name)
            .map_err(|e| format!("could not replace {}: {e}", dest.display()))?;
        if let Err(err) = dir.sync() {
            eprintln!("updater: failed to fsync {} after AppImage swap: {err}", parent.display());
        }
        Ok(())
    })();

    if result.is_err() && created_tmp {
        dir.unlink_entry(&tmp_name).ok();
    }
    result
}

/// Spawns a detached `/bin/sh` helper in its own process group (`process_group(0)`, zero `unsafe`)
/// that waits for this process to exit and then `exec`s the swapped AppImage with filtered launch
/// arguments. Clears inherited AppImage runtime variables while preserving
/// `APPIMAGE_EXTRACT_AND_RUN` if set.
pub(super) fn spawn_relaunch_helper(appimage: &Path) -> Result<(), String> {
    let pid = std::process::id().to_string();
    let args: Vec<OsString> =
        rune::tooling::without_relaunch_drops(std::env::args_os().skip(1).collect());
    let appdir = feed::env("APPDIR").map(PathBuf::from);
    let safe_cwd = std::env::current_dir()
        .ok()
        .filter(|cwd| !appdir.as_deref().is_some_and(|ad| cwd.starts_with(ad)))
        .or_else(|| appimage.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("/"));

    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", RELAUNCH_HELPER_SCRIPT, "opencode-updater-relaunch"])
        .arg(&pid)
        .arg(appimage)
        .args(&args)
        .current_dir(safe_cwd)
        .env("RUNE_RELAUNCH_AFTER", &pid)
        .env_remove("RUNE_INSTANCE_HANDED")
        .env_remove("APPIMAGE_EXIT_AFTER_INSTALL")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    clear_appimage_env(&mut cmd);
    cmd.spawn()
        .map(drop)
        .map_err(|e| format!("could not start the relaunch helper: {e}"))
}

fn clear_appimage_env(cmd: &mut Command) {
    for key in ["APPIMAGE", "APPDIR", "ARGV0", "OWD", "APPIMAGE_COMMAND"] {
        cmd.env_remove(key);
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct InstalledAppImage {
    pub(super) version: String,
    pub(super) sha256: String,
    pub(super) dev: u64,
    pub(super) ino: u64,
}

pub(super) fn file_id(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

pub(super) fn read_installed_receipt(updates: &Path) -> Option<InstalledAppImage> {
    let text = fs::read_to_string(updates.join(INSTALLED_RECEIPT)).ok()?;
    let r: InstalledAppImage = serde_json::from_str(&text).ok()?;
    (r.sha256.len() == 64).then_some(r)
}

/// Promotes `updates/installed-appimage.json` into `rune.installedRelease` when the running
/// AppImage's `(dev, ino)` and version match the receipt written by a post-close install-on-quit
/// swap.
pub(super) fn sync_installed_receipt(updates: &Path, appimage: &Path, running_version: &str) {
    let Some(r) = read_installed_receipt(updates) else { return };
    if file_id(appimage) == Some((r.dev, r.ino)) {
        if r.version == running_version {
            engine::record_installed(&r.version, &r.sha256);
        }
    } else {
        fs::remove_file(updates.join(INSTALLED_RECEIPT)).ok();
        if engine::read_installed_sha(&r.version).as_deref() == Some(r.sha256.as_str()) {
            opencode_platform::storage::write_json(
                engine::NAMESPACE,
                "rune.installedRelease",
                &serde_json::Value::Null,
            );
        }
    }
}

pub(super) fn write_installed_receipt(updates: &Path, placed: &Path, version: &str, sha256: &str) {
    let Some((dev, ino)) = file_id(placed) else { return };
    if fs::create_dir_all(updates).is_err() {
        return;
    }
    let tmp = updates.join(format!("installed-appimage.tmp-{}", std::process::id()));
    let Ok(json) = serde_json::to_vec(&InstalledAppImage {
        version: version.to_owned(),
        sha256: sha256.to_owned(),
        dev,
        ino,
    }) else {
        return;
    };
    if fs::write(&tmp, json).is_ok() {
        fs::rename(&tmp, updates.join(INSTALLED_RECEIPT)).ok();
    } else {
        fs::remove_file(&tmp).ok();
    }
}

fn pid_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    if Path::new("/proc/self").exists() {
        Path::new(&format!("/proc/{pid}")).exists()
    } else {
        false
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
}

/// Parses `<pid>` from a `stage-<version>-<pid>-<seq>` suffix.
fn parse_stage_pid(rest: &str) -> Option<u32> {
    let (prefix, _seq) = rest.rsplit_once('-')?;
    let (_, pid) = prefix.rsplit_once('-')?;
    pid.parse().ok()
}

/// Removes stale `stage-*` directories under `root` whose owning PID is no longer alive.
pub(super) fn sweep_old_stages(root: &Path) {
    if !is_real_dir(root) {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix("stage-")) else {
            continue;
        };
        if entry.file_type().is_ok_and(|ft| ft.is_dir() && !ft.is_symlink())
            && !parse_stage_pid(rest).is_some_and(pid_alive)
        {
            fs::remove_dir_all(entry.path()).ok();
        }
    }
}

/// Removes dead-PID sibling swap temp files (`.<name>.update-<pid>-<seq>.tmp`) beside `appimage`
/// strictly inside its verified parent directory handle, never following symlinks or touching
/// active processes' files.
pub(super) fn sweep_swap_leftovers(appimage: &Path, expected_parent: (u64, u64)) {
    let Some(parent) = appimage.parent().filter(|p| !p.as_os_str().is_empty()) else { return };
    let Some(name) = appimage.file_name().and_then(|n| n.to_str()) else { return };
    let uid = dirfd::effective_uid();
    let Ok(dir) = VerifiedDir::open_pinned(parent, expected_parent, uid) else { return };
    let Ok(entries) = fs::read_dir(parent) else { return };
    let prefix = format!(".{name}.update-");
    for entry in entries.flatten() {
        let n = entry.file_name();
        let Some(rest) = n
            .to_str()
            .and_then(|s| s.strip_prefix(&prefix))
            .and_then(|s| s.strip_suffix(".tmp"))
        else {
            continue;
        };
        let pid = rest.split_once('-').and_then(|(p, _)| p.parse::<u32>().ok());
        if !pid.is_some_and(|p| !pid_alive(p)) {
            continue;
        }
        let Ok(c_name) = dirfd::entry_name_cstring(&n, "swap leftover") else { continue };
        if dir
            .stat_entry(&c_name)
            .is_ok_and(|st| st.is_regular && (uid == 0 || st.uid == uid))
        {
            dir.unlink_entry(&c_name).ok();
        }
    }
}
