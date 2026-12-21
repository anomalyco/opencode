//! Engine-owned private temp directory isolation (`TMPDIR` on Unix, `TMP`/`TEMP` on Windows).
//!
//! Chromium's `ProcessSingleton` creates a unique temp directory under `base::GetTempDir()`
//! (`TMPDIR` on Unix / `NSTemporaryDirectory()` on macOS) to bind `SingletonSocket`. Leaving
//! Unix `TMPDIR` at macOS's `/var/folders/.../T/` leaks a new singleton directory on every
//! crashed or killed engine; conversely, pointing Unix `TMPDIR` directly at `<profile>/Temp`
//! overflows `sockaddr_un.sun_path` (104 bytes on macOS, 108 bytes on Linux) for typical
//! profile paths under `~/Library/Application Support/...`.
//!
//! - Windows: keeps `<profile>/Temp` and sets `TMP`/`TEMP`.
//! - Unix: selects a short (`<= MAX_UNIX_TMPDIR_BYTES`), comma-free, mode `0700`, owner-verified
//!   directory (`<profile>/Temp` if it fits, else `/tmp/oc-<uid>-<16hex>` for lasting profiles
//!   or `/tmp/oc-<uid>-p<pid>` for throwaway profiles, with atomic `mkdtemp` fallback), acquires
//!   an exclusive `flock` inside that verified directory FD before sweeping via an independent
//!   `openat(dir_fd, ".")` + `fdopendir` / `openat(O_NOFOLLOW | O_DIRECTORY)` / `unlinkat`, holds
//!   both FDs until `CefRuntime::drop` finishes sweeping, and sets `TMPDIR`/`TMP`/`TEMP` strictly
//!   single-threaded before any worker thread, `NSApplication`, or CEF initializes. Fails startup
//!   cleanly if no valid short, comma-free, mode-`0700` directory is available.

#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

/// Maximum Unix `TMPDIR` byte length that leaves safe headroom inside `sockaddr_un.sun_path`
/// (104 bytes on macOS including NUL and `/tmp` -> `/private/tmp` canonicalization; 108 bytes
/// on Linux) for Chromium's `ProcessSingleton` temp dir and `SingletonSocket`.
#[cfg(target_os = "macos")]
const MAX_UNIX_TMPDIR_BYTES: usize = 36;
#[cfg(all(unix, not(target_os = "macos")))]
const MAX_UNIX_TMPDIR_BYTES: usize = 48;

#[cfg(unix)]
const UNIX_TEMP_PREFIX: &str = "oc-";
#[cfg(unix)]
const TEMP_LOCK_NAME: &[u8] = b".opencode-temp.lock";

/// Engine-owned temporary directory prepared before worker threads, `NSApplication`, or CEF start.
pub(crate) struct ProfileTemp {
    path: PathBuf,
    #[cfg(unix)]
    dir_fd: OwnedFd,
    #[cfg(unix)]
    _lock_fd: OwnedFd,
    #[cfg(unix)]
    dev_ino: (libc::dev_t, libc::ino_t),
    #[cfg(unix)]
    uid: u32,
    /// Remove the directory itself on clean shutdown (throwaway profiles and `mkdtemp` fallbacks);
    /// stable per-profile directories sweep only their children so the `0700` inode stays owned.
    remove_dir_on_drop: bool,
}

impl ProfileTemp {
    /// Cleans leftover temporary files and singleton directories strictly after `cef::shutdown()`
    /// while both `Profile::_lock` and `self._lock_fd` are still held.
    pub(crate) fn cleanup(&self) {
        #[cfg(unix)]
        {
            if self.remove_dir_on_drop {
                sweep_dir_fd_children(self.dir_fd.as_raw_fd(), None, 0);
                remove_verified_empty_dir(&self.path, self.dev_ino, self.uid);
            } else {
                sweep_dir_fd_children(self.dir_fd.as_raw_fd(), Some(TEMP_LOCK_NAME), 0);
            }
        }
        #[cfg(not(unix))]
        {
            if self.remove_dir_on_drop {
                let _ = std::fs::remove_dir_all(&self.path);
            } else {
                sweep_dir_children_win(&self.path);
            }
        }
    }
}

/// Prepares the engine's private temp directory and redirects `TMPDIR` (Unix) and `TMP`/`TEMP`
/// while strictly single-threaded, before spawning ANY worker thread (`preview-io`, `CdpPipe`,
/// `engine-ext-verify`, `engine-sock-accept`), `NSApplication`, or CEF.
///
/// Returns `Err` if no valid bounded, comma-free, mode-`0700` temp directory can be established
/// so startup fails closed instead of running with an invalid inherited `TMPDIR`.
#[allow(unsafe_code)]
pub(crate) fn prepare_profile_temp(
    profile: &crate::profile::Profile,
) -> Result<Option<ProfileTemp>, String> {
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` takes no pointers and returns this process's effective UID.
        let uid = unsafe { libc::geteuid() };
        sweep_dead_throwaway_temps(uid);
        if let Some(temp) = resolve_unix_temp_dir(profile, uid) {
            sweep_dir_fd_children(temp.dir_fd.as_raw_fd(), Some(TEMP_LOCK_NAME), 0);
            // SAFETY: called strictly single-threaded before any worker thread, `NSApplication`, or CEF.
            unsafe {
                set_env_if_diff("TMPDIR", &temp.path);
                set_env_if_diff("TMP", &temp.path);
                set_env_if_diff("TEMP", &temp.path);
            }
            return Ok(Some(temp));
        }
        // Only permit continuing without an engine-owned temp dir when the inherited `TMPDIR` is
        // already a short, comma-free, existing mode-`0700` directory owned by `uid`.
        if let Some(inherited) = std::env::var_os("TMPDIR").filter(|v| !v.is_empty()) {
            let path = PathBuf::from(inherited);
            if is_valid_unix_tmpdir(&path) && open_private_unix_dir(&path, uid, false).is_some() {
                // SAFETY: called strictly single-threaded before any worker thread, `NSApplication`, or CEF.
                unsafe {
                    set_env_if_diff("TMP", &path);
                    set_env_if_diff("TEMP", &path);
                }
                return Ok(None);
            }
        }
        Err(format!(
            "failed to prepare a short (<= {MAX_UNIX_TMPDIR_BYTES} B), comma-free, mode-0700 Unix TMPDIR for {}",
            profile.root.display()
        ))
    }
    #[cfg(not(unix))]
    {
        let path = profile.root.join("Temp");
        if let Err(err) = std::fs::create_dir_all(&path) {
            return Err(format!("failed to create profile temp dir {}: {err}", path.display()));
        }
        sweep_dir_children_win(&path);
        // SAFETY: called strictly single-threaded before any worker or CEF thread is spawned.
        unsafe {
            set_env_if_diff("TMP", &path);
            set_env_if_diff("TEMP", &path);
        }
        Ok(Some(ProfileTemp { path, remove_dir_on_drop: profile.temporary }))
    }
}

/// Sets environment variable `key` to `value` only when it does not already equal `value`.
///
/// # Safety
/// Caller must invoke this strictly before spawning any worker thread, `NSApplication`, or CEF.
#[allow(unsafe_code)]
unsafe fn set_env_if_diff(key: &str, value: &Path) {
    if std::env::var_os(key).as_deref() != Some(value.as_os_str()) {
        // SAFETY: upheld by caller during single-threaded startup.
        unsafe {
            std::env::set_var(key, value);
        }
    }
}

#[cfg(not(unix))]
fn sweep_dir_children_win(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() && !ft.is_symlink() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(unix)]
fn is_valid_unix_tmpdir(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_UNIX_TMPDIR_BYTES && !path.to_string_lossy().contains(',')
}

#[cfg(unix)]
fn canonical_profile_path(profile_root: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(profile_root) {
        return c;
    }
    if let (Some(parent), Some(name)) = (profile_root.parent(), profile_root.file_name())
        && let Ok(c_parent) = std::fs::canonicalize(parent)
    {
        return c_parent.join(name);
    }
    profile_root.to_path_buf()
}

/// Collision-resistant 64-bit (16 lowercase hex chars) hash of the canonical profile path.
#[cfg(unix)]
fn profile_tag(profile_root: &Path) -> String {
    use sha2::{Digest as _, Sha256};
    use std::os::unix::ffi::OsStrExt as _;
    let canonical = canonical_profile_path(profile_root);
    let digest = Sha256::digest(canonical.as_os_str().as_bytes());
    format!(
        "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
    )
}

#[cfg(unix)]
fn resolve_unix_temp_dir(profile: &crate::profile::Profile, uid: u32) -> Option<ProfileTemp> {
    let in_profile = profile.root.join("Temp");
    if let Some(temp) = adopt_locked_unix_dir(in_profile, uid, profile.temporary) {
        return Some(temp);
    }
    let pid = std::process::id();
    let (candidate, remove_on_drop) = if profile.temporary {
        (PathBuf::from(format!("/tmp/{UNIX_TEMP_PREFIX}{uid}-p{pid}")), true)
    } else {
        (PathBuf::from(format!("/tmp/{UNIX_TEMP_PREFIX}{uid}-{}", profile_tag(&profile.root))), false)
    };
    if let Some(temp) = adopt_locked_unix_dir(candidate, uid, remove_on_drop) {
        return Some(temp);
    }
    if let Some(unique) = mkdtemp_private_dir(uid, pid) {
        if let Some(temp) = adopt_locked_unix_dir(unique.clone(), uid, true) {
            return Some(temp);
        }
        let _ = std::fs::remove_dir(&unique);
    }
    // Fail closed: never bypass `MAX_UNIX_TMPDIR_BYTES` or the comma check.
    None
}

#[cfg(unix)]
fn adopt_locked_unix_dir(path: PathBuf, uid: u32, remove_dir_on_drop: bool) -> Option<ProfileTemp> {
    if !is_valid_unix_tmpdir(&path) {
        return None;
    }
    let (dir_fd, dev_ino) = open_private_unix_dir(&path, uid, true)?;
    let lock_fd = acquire_temp_dir_lock(&dir_fd, uid, true)?;
    Some(ProfileTemp {
        path,
        dir_fd,
        _lock_fd: lock_fd,
        dev_ino,
        uid,
        remove_dir_on_drop,
    })
}

/// Opens `path` atomically with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, verifying
/// ownership by `uid` and mode `0700`. When `create` is `true`, creates `path` (mode `0700`) if
/// absent and tightens permissions via `fchmod`; when `false`, never creates or mutates `path`.
#[cfg(unix)]
#[allow(unsafe_code)]
fn open_private_unix_dir(
    path: &Path,
    uid: u32,
    create: bool,
) -> Option<(OwnedFd, (libc::dev_t, libc::ino_t))> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::DirBuilderExt as _;

    if create {
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
    }
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c_path` is a valid NUL-terminated path; `O_NOFOLLOW | O_DIRECTORY` refuses
    // symlinks and non-directories atomically in the kernel.
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return None;
    }
    // SAFETY: `raw_fd` is a newly opened directory descriptor owned exclusively by `fd`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is a valid open directory descriptor and `st` is writable memory for `fstat`.
    if unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `fstat` succeeded and initialized `st`.
    let st = unsafe { st.assume_init() };
    if st.st_uid != uid || (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return None;
    }
    if (st.st_mode & 0o7777) != 0o700 {
        if !create {
            return None;
        }
        // SAFETY: `fd` is an open directory owned by `uid`; `fchmod` avoids path-based TOCTOU.
        let rc = unsafe { libc::fchmod(fd.as_raw_fd(), 0o700) };
        if rc != 0 {
            return None;
        }
    }
    Some((fd, (st.st_dev, st.st_ino)))
}

/// Opens `.opencode-temp.lock` strictly inside `dir_fd` via `openat(O_NOFOLLOW | O_CLOEXEC)`
/// and acquires a non-blocking exclusive `flock`. When `create` is `false`, omits `O_CREAT` so
/// dead-PID sweeping never creates a lockfile to justify deleting an unowned directory.
#[cfg(unix)]
#[allow(unsafe_code)]
fn acquire_temp_dir_lock(dir_fd: &OwnedFd, uid: u32, create: bool) -> Option<OwnedFd> {
    let raw = if create {
        // SAFETY: `dir_fd` is a verified `0700` directory owned by `uid`; `.opencode-temp.lock`
        // is a NUL-terminated single-component name; `O_CREAT` mode is promoted to `c_uint`.
        unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                c".opencode-temp.lock".as_ptr(),
                libc::O_CREAT | libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                libc::c_uint::from(0o600u16),
            )
        }
    } else {
        // SAFETY: `dir_fd` is an existing verified `0700` directory owned by `uid`; without
        // `O_CREAT`, `openat` fails if `.opencode-temp.lock` does not already exist.
        unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                c".opencode-temp.lock".as_ptr(),
                libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        }
    };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw` is a newly opened descriptor owned exclusively by `lock_fd`.
    let lock_fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `lock_fd` is a valid open descriptor and `st` is writable memory for `fstat`.
    if unsafe { libc::fstat(lock_fd.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `fstat` returned 0 and initialized `st`.
    let st = unsafe { st.assume_init() };
    if st.st_uid != uid || (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return None;
    }
    // SAFETY: `lock_fd` is a valid open descriptor; exclusive non-blocking `flock` ensures sole ownership.
    if unsafe { libc::flock(lock_fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return None;
    }
    Some(lock_fd)
}

/// Recursively sweeps children of `dir_fd` via a fresh independent directory description
/// (`openat(dir_fd, ".")`), `fdopendir`, `openat(O_NOFOLLOW | O_DIRECTORY)`, and `unlinkat` —
/// never sharing `dir_fd`'s stream offset and never resolving pathnames from `/tmp`.
#[cfg(unix)]
#[allow(unsafe_code)]
fn sweep_dir_fd_children(dir_fd: libc::c_int, skip_name: Option<&[u8]>, depth: u8) {
    use std::ffi::CStr;

    if depth > 32 {
        return;
    }
    // Open an independent file description for `dir_fd`'s exact directory inode so each sweep
    // (startup and shutdown) starts cleanly at directory offset 0 instead of sharing a dup'd EOF.
    // SAFETY: `dir_fd` is a valid open directory descriptor and `"."` is a NUL-terminated literal.
    let iter_fd = unsafe {
        libc::openat(
            dir_fd,
            c".".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if iter_fd < 0 {
        return;
    }
    // SAFETY: `iter_fd` is a newly opened independent directory descriptor; closed on failure.
    let dir_ptr = unsafe { libc::fdopendir(iter_fd) };
    if dir_ptr.is_null() {
        // SAFETY: `fdopendir` failed, so `iter_fd` remains owned by us.
        unsafe { libc::close(iter_fd) };
        return;
    }
    struct DirGuard(*mut libc::DIR);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` came from `fdopendir` and is closed exactly once here.
            unsafe { libc::closedir(self.0) };
        }
    }
    let dir_guard = DirGuard(dir_ptr);
    let mut names: Vec<Vec<u8>> = Vec::new();
    loop {
        // SAFETY: `dir_ptr` is an open `DIR*` exclusively owned by this frame.
        let ent = unsafe { libc::readdir(dir_ptr) };
        if ent.is_null() {
            break;
        }
        // SAFETY: `ent` is non-null and `d_name` is a NUL-terminated entry name.
        let bytes = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) }.to_bytes();
        if bytes == b"." || bytes == b".." || skip_name.is_some_and(|s| s == bytes) {
            continue;
        }
        let mut nul_name = Vec::with_capacity(bytes.len() + 1);
        nul_name.extend_from_slice(bytes);
        nul_name.push(0);
        names.push(nul_name);
    }
    drop(dir_guard);

    for name in names {
        let ptr = name.as_ptr().cast::<libc::c_char>();
        // SAFETY: `dir_fd` is a verified directory FD and `ptr` is a NUL-terminated child name.
        if unsafe { libc::unlinkat(dir_fd, ptr, 0) } == 0 {
            continue;
        }
        // SAFETY: `dir_fd` is a verified directory FD and `ptr` is a NUL-terminated child name;
        // `O_NOFOLLOW | O_DIRECTORY` descends only into real subdirectories.
        let sub_raw = unsafe {
            libc::openat(
                dir_fd,
                ptr,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if sub_raw >= 0 {
            // SAFETY: `sub_raw` is a newly opened directory descriptor owned by `sub_fd`.
            let sub_fd = unsafe { OwnedFd::from_raw_fd(sub_raw) };
            sweep_dir_fd_children(sub_fd.as_raw_fd(), None, depth + 1);
            drop(sub_fd);
            // SAFETY: `dir_fd` is a verified directory FD and `ptr` is a child directory name.
            unsafe { libc::unlinkat(dir_fd, ptr, libc::AT_REMOVEDIR) };
        }
    }
}

/// Removes `path` only after verifying it still resolves to the exact `(st_dev, st_ino)` owned by `uid`.
#[cfg(unix)]
fn remove_verified_empty_dir(path: &Path, expected_dev_ino: (libc::dev_t, libc::ino_t), uid: u32) {
    if let Some((fd, dev_ino)) = open_private_unix_dir(path, uid, false)
        && dev_ino == expected_dev_ino
    {
        drop(fd);
        let _ = std::fs::remove_dir(path);
    }
}

/// Atomic fallback when the deterministic `/tmp/oc-<uid>-...` path cannot be adopted or locked.
#[cfg(unix)]
#[allow(unsafe_code)]
fn mkdtemp_private_dir(uid: u32, pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;

    let mut buf = format!("/tmp/{UNIX_TEMP_PREFIX}{uid}-p{pid}-XXXXXX\0").into_bytes();
    if buf.len().saturating_sub(1) > MAX_UNIX_TMPDIR_BYTES {
        return None;
    }
    // SAFETY: `buf` is a mutable NUL-terminated template ending in `XXXXXX`; `mkdtemp` creates
    // a mode `0700` directory atomically and rewrites only those 6 trailing characters in place.
    let ptr = unsafe { libc::mkdtemp(buf.as_mut_ptr().cast::<libc::c_char>()) };
    if ptr.is_null() {
        return None;
    }
    buf.pop();
    Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

/// Matches ONLY exact engine-generated throwaway temp directory names:
/// - `oc-<uid>-p<pid>` (deterministic throwaway dir)
/// - `oc-<uid>-p<pid>-<6 ASCII alnum>` (`mkdtemp` atomic fallback dir)
#[cfg(unix)]
fn parse_throwaway_temp_pid(name: &str, prefix: &str) -> Option<i32> {
    let rest = name.strip_prefix(prefix)?;
    let (pid_str, suffix) = match rest.split_once('-') {
        Some((p, s)) => (p, Some(s)),
        None => (rest, None),
    };
    if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(s) = suffix
        && (s.len() != 6 || !s.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return None;
    }
    let pid = pid_str.parse::<i32>().ok()?;
    (pid > 0).then_some(pid)
}

/// Sweeps leftover engine-generated throwaway temp directories (`oc-<uid>-p<pid>` or
/// `oc-<uid>-p<pid>-<6 alnum>`) owned by `uid` whose process is dead, requiring the existing
/// mode-`0700` directory and pre-existing `.opencode-temp.lock` (without `O_CREAT`) before
/// acquiring an exclusive lock and performing FD-anchored cleanup.
#[cfg(unix)]
fn sweep_dead_throwaway_temps(uid: u32) {
    let my_pid = i32::try_from(std::process::id()).unwrap_or(-1);
    let prefix = format!("{UNIX_TEMP_PREFIX}{uid}-p");
    let Ok(entries) = std::fs::read_dir("/tmp") else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(pid) = parse_throwaway_temp_pid(name, &prefix) else { continue };
        if pid == my_pid {
            continue;
        }
        let path = entry.path();
        if !crate::profile::is_pid_dead(&path, pid) {
            continue;
        }
        if let Some((dir_fd, dev_ino)) = open_private_unix_dir(&path, uid, false)
            && let Some(_lock_fd) = acquire_temp_dir_lock(&dir_fd, uid, false)
        {
            sweep_dir_fd_children(dir_fd.as_raw_fd(), None, 0);
            remove_verified_empty_dir(&path, dev_ino, uid);
        }
    }
}
