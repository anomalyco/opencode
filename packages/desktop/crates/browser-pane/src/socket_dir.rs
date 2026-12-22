//! Linux browser IPC socket directory validation with User Private Group (UPG) support.
//!
//! Validates every component from `/` to the socket's immediate parent via `symlink_metadata`:
//! - Every component must be a real directory (no symlinks) owned by `root` or the effective UID.
//! - The immediate parent (`ipc`) must be owned by the effective UID with strict mode `0700`.
//! - Non-sticky ancestors may not be world-writable (`0o002`), and may be group-writable (`0o020`)
//!   only when owned by the effective UID and assigned to a verified single-user private group
//!   (e.g. `~/.cache` created as `0775` under a default Linux `umask 0002`), matching
//!   `rune-update`'s Linux directory policy (fail-closed).

#![forbid(unsafe_code)]

use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Component, Path, PathBuf};

/// Validates `path` for a Linux browser IPC socket and returns its absolutized form.
///
/// On failure returns a user-facing message naming the offending directory and mode/owner, plus a
/// copyable `chmod` command only for permission-mode failures on valid UTF-8 paths (prose guidance
/// otherwise).
pub(crate) fn validate(path: &Path, uid: u32) -> Result<PathBuf, String> {
    const FALLBACK: &str =
        "the browser IPC directory must be owned by you with mode 0700 and have secure parent directories";
    let path = std::path::absolute(path).map_err(|_| FALLBACK.to_owned())?;
    let parent = path.parent().ok_or_else(|| FALLBACK.to_owned())?;
    let mut prefix = PathBuf::new();
    let mut upg_cache: Option<(u32, bool)> = None;
    let mut is_upg = |gid: u32| -> bool {
        if let Some((cached_gid, ok)) = upg_cache
            && cached_gid == gid
        {
            return ok;
        }
        let ok = is_user_private_group(uid, gid);
        upg_cache = Some((gid, ok));
        ok
    };

    for component in parent.components() {
        prefix.push(component);
        let meta = prefix
            .symlink_metadata()
            .map_err(|err| format!("cannot inspect browser IPC directory {}: {err}", prefix.display()))?;
        if !meta.is_dir() {
            let what = if meta.file_type().is_symlink() {
                "a symlink"
            } else {
                "not a directory"
            };
            return Err(format!(
                "browser IPC path {} must be a directory (found {what})",
                prefix.display()
            ));
        }
        if meta.uid() != 0 && meta.uid() != uid {
            let (kind, expected) = if prefix == parent {
                ("browser IPC directory", format!("uid {uid}"))
            } else {
                ("parent directory", format!("root or uid {uid}"))
            };
            return Err(format!(
                "{kind} {} is owned by uid {}, expected {expected}",
                prefix.display(),
                meta.uid()
            ));
        }
        let mode = meta.mode() & 0o7777;
        if prefix == parent {
            if meta.uid() != uid {
                return Err(format!(
                    "browser IPC directory {} is owned by uid {}, expected uid {uid}",
                    prefix.display(),
                    meta.uid()
                ));
            }
            if mode != 0o700 {
                let hint = chmod_hint(&prefix, "0700", "set its mode to 0700");
                return Err(format!(
                    "browser IPC directory {} has mode {mode:04o}, expected 0700; {hint}",
                    prefix.display(),
                ));
            }
        } else if mode & 0o022 != 0 && mode & 0o1000 == 0 {
            // A sticky ancestor (e.g. /tmp) protects the next owned directory.
            // Otherwise allow group-write (never world-write) only for a verified UPG ancestor
            // owned by `uid`.
            let world_writable = mode & 0o002 != 0;
            if world_writable || meta.uid() != uid || !is_upg(meta.gid()) {
                let reason = if world_writable {
                    "writable by others"
                } else if meta.uid() == uid {
                    "group-writable, not a private user group"
                } else {
                    "group-writable"
                };
                let hint = chmod_hint(&prefix, "go-w", "remove group/other write permissions");
                return Err(format!(
                    "parent directory {} has mode {mode:04o} ({reason}); {hint}",
                    prefix.display(),
                ));
            }
        }
    }
    path.file_name().ok_or_else(|| FALLBACK.to_owned())?;
    Ok(path)
}
/// Validates the primary Linux socket `path`, falling back fail-closed to a private `0700`
/// `opencode` directory under `XDG_RUNTIME_DIR` when set to a non-empty absolute path without `..`.
///
/// Both `XDG_RUNTIME_DIR` (before directory creation) and the final socket path must pass
/// [`validate`]; symlink, ownership, and permission checks are never bypassed. When both fail,
/// returns an error naming the primary failure, the fallback failure, and configuration guidance.
pub(crate) fn validate_or_xdg_runtime(
    primary: &Path,
    socket_name: &str,
    uid: u32,
    fit: impl FnOnce(PathBuf) -> Result<PathBuf, &'static str>,
) -> Result<PathBuf, String> {
    let primary_err = match validate(primary, uid) {
        Ok(valid) => return Ok(valid),
        Err(err) => err,
    };
    match try_xdg_runtime_socket(socket_name, uid, fit) {
        Ok(valid) => Ok(valid),
        Err(fallback_err) => Err(format!(
            "{primary_err}; XDG_RUNTIME_DIR fallback failed ({fallback_err}); set XDG_RUNTIME_DIR or XDG_CACHE_HOME to a private 0700 directory (or OPENCODE_BROWSER_SOCKET in debug builds)"
        )),
    }
}

fn try_xdg_runtime_socket(
    socket_name: &str,
    uid: u32,
    fit: impl FnOnce(PathBuf) -> Result<PathBuf, &'static str>,
) -> Result<PathBuf, String> {
    let Some(raw) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) else {
        return Err("XDG_RUNTIME_DIR is unset or empty".to_owned());
    };
    let runtime_dir = PathBuf::from(raw);
    if !is_clean_absolute(&runtime_dir) {
        return Err(format!(
            "XDG_RUNTIME_DIR {} must be a clean absolute path",
            runtime_dir.display()
        ));
    }
    let dir = runtime_dir.join("opencode");
    // Validate `runtime_dir` (owned by `uid`, mode `0700`, real directory chain) before creating
    // `opencode/` so we never traverse a symlink or create directories inside an untrusted folder.
    validate(&dir, uid)?;
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(&dir) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(format!("cannot create {}: {err}", dir.display())),
    }
    let candidate = validate(&dir.join(socket_name), uid)?;
    let fitted = fit(candidate.clone()).map_err(str::to_owned)?;
    if fitted == candidate {
        Ok(candidate)
    } else if !is_clean_absolute(&fitted) {
        Err(format!(
            "shortened socket path {} must be a clean absolute path",
            fitted.display()
        ))
    } else {
        validate(&fitted, uid)
    }
}

fn is_clean_absolute(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|c| matches!(c, Component::ParentDir))
}

/// Returns `true` when `path` is a clean absolute path (no `..`) whose existing components are
/// all real directories (never symlinks, checked via `symlink_metadata`).
pub(crate) fn is_symlink_free(path: &Path) -> bool {
    if !is_clean_absolute(path) {
        return false;
    }
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        match prefix.symlink_metadata() {
            Ok(meta) if !meta.is_dir() => return false,
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return false,
        }
    }
    true
}

/// Returns `true` only when `gid` is a verified local User Private Group for `uid`:
/// - non-root (`uid != 0 && gid != 0`),
/// - `/etc/passwd` lists exactly one account with UID `uid` (with non-empty name `N`) and exactly
///   one account with primary GID `gid` (that same account),
/// - `/etc/group` contains at least one entry for GID `gid`, every such entry is named `N`, and
///   none lists any member other than `N`, and
/// - neither file uses NIS `+`/`-` compatibility entries.
///
/// Fail-closed: unreadable/missing files, non-local accounts, or shared groups return `false`.
fn is_user_private_group(uid: u32, gid: u32) -> bool {
    if uid == 0 || gid == 0 {
        return false;
    }
    let Ok(passwd) = std::fs::read("/etc/passwd") else {
        return false;
    };
    let mut my_user: Option<&[u8]> = None;
    let mut primary_gid_count: usize = 0;
    for line in iter_lines(&passwd) {
        if line.starts_with(b"+") || line.starts_with(b"-") {
            return false;
        }
        let mut fields = line.split(|&b| b == b':');
        let (Some(name), Some(_), Some(u_raw), Some(g_raw)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Some(u), Some(g)) = (parse_u32(u_raw), parse_u32(g_raw)) else {
            continue;
        };
        if u == uid {
            if name.is_empty() || my_user.is_some() {
                return false;
            }
            my_user = Some(name);
        }
        if g == gid {
            if u != uid {
                return false;
            }
            primary_gid_count += 1;
        }
    }
    let Some(my_name) = my_user else {
        return false;
    };
    if primary_gid_count != 1 {
        return false;
    }

    let Ok(group) = std::fs::read("/etc/group") else {
        return false;
    };
    let mut found_group = false;
    for line in iter_lines(&group) {
        if line.starts_with(b"+") || line.starts_with(b"-") {
            return false;
        }
        let mut fields = line.split(|&b| b == b':');
        let (Some(gname), Some(_), Some(g_raw), Some(members)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Some(g) = parse_u32(g_raw) else {
            continue;
        };
        if g != gid {
            continue;
        }
        if gname != my_name {
            return false;
        }
        found_group = true;
        if members
            .split(|&b| b == b',')
            .filter(|m| !m.is_empty())
            .any(|m| m != my_name)
        {
            return false;
        }
    }
    found_group
}

fn iter_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty() && !line.starts_with(b"#"))
}

fn parse_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn chmod_hint(path: &Path, args: &str, prose: &str) -> String {
    match path.to_str() {
        Some(s) => format!("run `chmod {args} {}`", shell_quote(s)),
        None => prose.to_owned(),
    }
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-:@%+".contains(&b)) {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}
