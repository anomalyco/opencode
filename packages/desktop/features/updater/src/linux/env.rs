//! Linux AppImage & desktop environment scrubbing, `--appimage-extract-and-run` launch detection,
//! safe CWD escaping, and `noexec` `TMPDIR` fallback for update verification and relaunch.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, Permissions};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::dirfd;

/// Environment variables unconditionally stripped before invoking a staged or swapped AppImage.
const SCRUB_KEYS: &[&str] = &[
    "APPIMAGE",
    "APPDIR",
    "ARGV0",
    "OWD",
    "APPIMAGE_COMMAND",
    "TARGET_APPIMAGE",
    "APPIMAGE_UUID",
    "APPIMAGE_EXIT_AFTER_INSTALL",
    "DESKTOP_STARTUP_ID",
    "RUNE_INSTANCE_HANDED",
    "GIO_LAUNCHED_DESKTOP_FILE",
    "GIO_LAUNCHED_DESKTOP_FILE_PID",
    "OPENCODE_UPDATE_READY_FD",
    "OPENCODE_UPDATE_WAIT_FD",
    "OPENCODE_UPDATE_PREV_PID",
    "OPENCODE_UPDATE_WARMED",
    "OPENCODE_UPDATE_STDERR_PIPE",
    "OPENCODE_STAGE_WARM",
];

/// Colon-delimited search path variables from which `$OLD_APPDIR` segments must be stripped.
/// (`LD_PRELOAD` is handled separately because `ld.so(8)` splits it on both `:` and whitespace.)
const PATH_LIST_KEYS: &[&str] = &[
    "LD_LIBRARY_PATH",
    "PATH",
    "XDG_DATA_DIRS",
    "QT_PLUGIN_PATH",
    "GST_PLUGIN_SYSTEM_PATH",
];

/// Detects whether this process was launched in AppImage extract-and-run mode (either via
/// `APPIMAGE_EXTRACT_AND_RUN` env or CLI `--appimage-extract-and-run`, which sets `APPDIR` to
/// `.../appimage_extracted_<hash>`).
pub fn launched_extracted() -> bool {
    if std::env::var_os("APPIMAGE_EXTRACT_AND_RUN")
        .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    {
        return true;
    }
    std::env::var_os("APPDIR")
        .and_then(|v| {
            PathBuf::from(v)
                .file_name()
                .map(|n| n.as_bytes().starts_with(b"appimage_extracted_"))
        })
        .unwrap_or(false)
}

fn trim_trailing_slashes(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 1 && bytes[end - 1] == b'/' {
        end -= 1;
    }
    &bytes[..end]
}

fn path_is_inside(candidate: &Path, root: &Path) -> bool {
    let cand = trim_trailing_slashes(candidate.as_os_str().as_bytes());
    let base = trim_trailing_slashes(root.as_os_str().as_bytes());
    if base.is_empty() {
        return false;
    }
    if cand == base {
        return true;
    }
    cand.len() > base.len() && cand.starts_with(base) && cand[base.len()] == b'/'
}

/// Strips any colon-delimited segment pointing inside `old_appdir`. Returns `None` when no
/// segments remain (so `LD_LIBRARY_PATH` / `LD_PRELOAD` are removed rather than set to `""`).
fn strip_appdir_segments(val: &OsStr, old_appdir: &Path) -> Option<OsString> {
    let raw = val.as_bytes();
    let mut kept: Vec<&[u8]> = Vec::new();
    for seg in raw.split(|&b| b == b':') {
        if seg.is_empty() {
            continue;
        }
        if path_is_inside(Path::new(OsStr::from_bytes(seg)), old_appdir) {
            continue;
        }
        kept.push(seg);
    }
    if kept.is_empty() {
        return None;
    }
    let total_len: usize = kept.iter().map(|s| s.len()).sum::<usize>() + kept.len().saturating_sub(1);
    let mut out = Vec::with_capacity(total_len);
    for (i, seg) in kept.iter().enumerate() {
        if i > 0 {
            out.push(b':');
        }
        out.extend_from_slice(seg);
    }
    Some(OsString::from(OsStr::from_bytes(&out)))
}

/// Strips `$OLD_APPDIR` entries from `LD_PRELOAD`, splitting on both `:` and ASCII whitespace
/// (`ld.so(8)` treats spaces/tabs as delimiters in `LD_PRELOAD`). Returns `None` when empty.
fn strip_appdir_ld_preload(val: &OsStr, old_appdir: &Path) -> Option<OsString> {
    let raw = val.as_bytes();
    let mut kept: Vec<&[u8]> = Vec::new();
    for seg in raw.split(|&b| b == b':' || b.is_ascii_whitespace()) {
        if seg.is_empty() {
            continue;
        }
        if path_is_inside(Path::new(OsStr::from_bytes(seg)), old_appdir) {
            continue;
        }
        kept.push(seg);
    }
    if kept.is_empty() {
        return None;
    }
    let total_len: usize = kept.iter().map(|s| s.len()).sum::<usize>() + kept.len().saturating_sub(1);
    let mut out = Vec::with_capacity(total_len);
    for (i, seg) in kept.iter().enumerate() {
        if i > 0 {
            out.push(b':');
        }
        out.extend_from_slice(seg);
    }
    Some(OsString::from(OsStr::from_bytes(&out)))
}

/// Computes a safe working directory outside `old_appdir`: keeps `current_dir` when outside
/// `old_appdir`, otherwise falls back to `OWD` -> `$HOME` -> `fallback_dir` -> `/`.
pub fn safe_cwd(
    old_appdir: Option<&Path>,
    owd: Option<&Path>,
    fallback_dir: Option<&Path>,
) -> PathBuf {
    let usable = |p: &Path| {
        p.is_dir()
            && rustix::fs::access(p, rustix::fs::Access::EXEC_OK).is_ok()
            && !old_appdir.is_some_and(|ad| path_is_inside(p, ad))
    };
    if let Ok(cwd) = std::env::current_dir()
        && usable(&cwd)
    {
        return cwd;
    }
    if let Some(owd) = owd
        && usable(owd)
    {
        return owd.to_path_buf();
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && usable(&home)
    {
        return home;
    }
    if let Some(fb) = fallback_dir
        && usable(fb)
    {
        return fb.to_path_buf();
    }
    PathBuf::from("/")
}

/// Produces a completely scrubbed environment vector from `base_env`, preserving
/// `XDG_ACTIVATION_TOKEN` (if present), setting `APPIMAGELAUNCHER_DISABLE=1`, unsetting all
/// stale AppImage/desktop launcher keys, and stripping `$OLD_APPDIR` segments from loader paths.
pub fn scrub_appimage_env_vars(
    base_env: &[(OsString, OsString)],
    old_appdir: Option<&Path>,
) -> Vec<(OsString, OsString)> {
    let mut out = Vec::with_capacity(base_env.len() + 2);
    let mut has_ail_disable = false;
    for (k, v) in base_env {
        let key_str = k.to_str();
        if let Some(ks) = key_str {
            if SCRUB_KEYS.contains(&ks) {
                continue;
            }
            if ks == "APPIMAGELAUNCHER_DISABLE" {
                has_ail_disable = true;
                out.push((k.clone(), OsString::from("1")));
                continue;
            }
            if ks == "LD_PRELOAD"
                && let Some(ad) = old_appdir
            {
                if let Some(cleaned) = strip_appdir_ld_preload(v, ad) {
                    out.push((k.clone(), cleaned));
                }
                continue;
            }
            if PATH_LIST_KEYS.contains(&ks)
                && let Some(ad) = old_appdir
            {
                if let Some(cleaned) = strip_appdir_segments(v, ad) {
                    out.push((k.clone(), cleaned));
                }
                continue;
            }
        }
        out.push((k.clone(), v.clone()));
    }
    if !has_ail_disable {
        out.push((OsString::from("APPIMAGELAUNCHER_DISABLE"), OsString::from("1")));
    }
    out
}

/// Applies the full AppImage & desktop environment scrub onto `cmd` (`env_clear` + scrubbed env).
pub fn apply_scrubbed_env(cmd: &mut Command, old_appdir: Option<&Path>) {
    let base: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let scrubbed = scrub_appimage_env_vars(&base, old_appdir);
    cmd.env_clear();
    for (k, v) in scrubbed {
        cmd.env(k, v);
    }
}

fn dir_is_writable_and_exec(dir: &Path) -> bool {
    if !dir.is_dir() || dirfd::path_is_noexec(dir) {
        return false;
    }
    let probe = dir.join(format!(".opencode-exec-probe-{}", std::process::id()));
    if fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_ok() {
        fs::remove_file(&probe).ok();
        true
    } else {
        false
    }
}

/// Ensures a private `0700` executable temporary directory for `APPIMAGE_EXTRACT_AND_RUN=1` when
/// the default `TMPDIR` / `/tmp` is mounted `noexec` or unwritable. Returns `None` when the
/// current `TMPDIR` (or `/tmp`) is already writable and executable.
pub fn pick_exec_tmpdir(preferred_exec_parent: &Path) -> Option<PathBuf> {
    let current = std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    if dir_is_writable_and_exec(&current) {
        return None;
    }
    let fallback = preferred_exec_parent.join("extract-tmp");
    let uid = dirfd::effective_uid();
    if fs::symlink_metadata(&fallback).is_err() {
        let mut b = DirBuilder::new();
        b.mode(0o700);
        b.create(&fallback).ok()?;
    }
    let meta = fs::symlink_metadata(&fallback).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != uid {
        return None;
    }
    fs::set_permissions(&fallback, Permissions::from_mode(0o700)).ok()?;
    dir_is_writable_and_exec(&fallback).then_some(fallback)
}